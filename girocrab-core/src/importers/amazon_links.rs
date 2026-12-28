//! Links the orders of an Amazon account to the charges on the bank account or card.
//!
//! The charge is the money: it takes the items of its order as split parts, each with its
//! category, and names them in its note. The order's own bookings become neutral in return, so
//! nothing counts twice and no sum changes. What Amazon's payment history says (day, amount,
//! orders of each charge) decides; without it the order total does. Only a match that is
//! unique both ways is made, everything else stays open for the user.
//!
//! The state is a JSON document in `settings` (not merged between devices): the splits, notes
//! and categories it leads to sync like any other edit, and a charge that already has them is
//! never changed again.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::amazon_orders::{CONTRA, Order, Payment, parse_date, price_cents};
use crate::error::{CoreError, CoreResult};
use crate::i18n::tr;
use crate::models::{CategoryRole, TransactionSplitInput};
use crate::vault::Vault;

const STATE_KEY: &str = "amazon.links";

/// Days a charge may lie before / after its payment or order, narrowest first: the nearest
/// unique booking wins over a later one of the same amount. A bank can show the day of the
/// authorisation, Amazon the day it collected the money: several days later.
const WINDOWS: [(i64, i64); 3] = [(-2, 3), (-7, 10), (-7, 35)];
/// A refund without a payment entry only has the day of its order.
const REFUND_WINDOW: (i64, i64) = (-3, 120);

static CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:\d{3}|D\d{2})-\d{7}-\d{7}\b").expect("order code"));

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct State {
    /// The user has accepted the matches once: later fetches link on their own.
    #[serde(default)]
    auto: bool,
    #[serde(default)]
    payments: BTreeMap<String, Paid>,
    /// Item titles and amounts of orders stored as one booking.
    #[serde(default)]
    items: BTreeMap<String, Vec<(String, i64)>>,
    /// Charge -> what linking it changed.
    #[serde(default)]
    links: BTreeMap<i64, Link>,
    /// Charges the user took the link from: never linked again on their own.
    #[serde(default)]
    unlinked: BTreeSet<i64>,
    /// Order booking -> the category it had before it became neutral.
    #[serde(default)]
    categories: BTreeMap<i64, Option<i64>>,
}

/// One charge (or refund, positive) of Amazon's payment history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Paid {
    date: String,
    cents: i64,
    orders: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Link {
    orders: Vec<String>,
    /// Order bookings that became neutral.
    rows: Vec<i64>,
    /// The charge's category before; `changed` = it was replaced.
    category: Option<i64>,
    changed: bool,
    /// The note that was written, to take only that one back.
    note: String,
}

/// One item of an order, or its shipping / discount.
#[derive(Debug, Clone, PartialEq)]
struct Part {
    row: i64,
    title: String,
    cents: i64,
    category: Option<i64>,
}

#[derive(Debug, Default)]
struct OrderRows {
    date: String,
    parts: Vec<Part>,
    refunds: Vec<Part>,
    /// The offsets. An import can have the category on these instead of on the refund.
    contras: Vec<Part>,
}

struct Charge {
    id: i64,
    account: String,
    date: String,
    cents: i64,
    category: Option<i64>,
    manual: bool,
    split: bool,
    note: String,
    codes: Vec<String>,
}

/// A charge that has to be on some account.
#[derive(Debug, Clone)]
struct Expected {
    date: String,
    cents: i64,
    orders: Vec<String>,
    /// Known from the payment history, not derived from the order.
    paid: bool,
}

struct Book {
    orders: HashMap<String, OrderRows>,
    charges: Vec<Charge>,
    roles: HashMap<i64, CategoryRole>,
}

/// One item a charge gets.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AmazonLinkPart {
    pub title: String,
    pub category_id: Option<i64>,
    pub amount_cents: i64,
}

/// A charge and the orders it pays (or refunds, positive amount).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AmazonLinkMatch {
    /// The charge; 0 for a choice of an open one.
    pub booking_id: i64,
    pub booking_date: String,
    pub account_name: String,
    pub amount_cents: i64,
    pub orders: Vec<String>,
    pub parts: Vec<AmazonLinkPart>,
}

/// A charge without a unique order, with the orders that are possible.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AmazonOpenCharge {
    pub booking_id: i64,
    pub booking_date: String,
    pub account_name: String,
    pub amount_cents: i64,
    pub choices: Vec<AmazonLinkMatch>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AmazonLinkPlan {
    pub matches: Vec<AmazonLinkMatch>,
    pub open: Vec<AmazonOpenCharge>,
    /// Charges linked already; the title of their one part is the charge's note.
    pub linked: Vec<AmazonLinkMatch>,
    /// Whether Amazon's payment history has been read.
    pub has_payments: bool,
}

fn load(db: &Connection) -> CoreResult<State> {
    match Vault::setting_inner(db, STATE_KEY)? {
        Some(json) => serde_json::from_str(&json)
            .map_err(|_| CoreError::invalid(tr("Die Amazon-Zuordnung ist nicht lesbar."))),
        None => Ok(State::default()),
    }
}

fn store(db: &Connection, state: &State) -> CoreResult<()> {
    let json = serde_json::to_string(state)
        .map_err(|_| CoreError::invalid(tr("Die Amazon-Zuordnung ist nicht lesbar.")))?;
    Vault::set_setting_inner(db, STATE_KEY, &json)
}

/// Splits `total` in proportion to `weights`; the parts always add up to it.
fn allocate(total: i64, weights: &[i64]) -> Vec<i64> {
    let sum: i128 = weights.iter().map(|w| i128::from(w.abs())).sum();
    let (mut seen, mut given) = (0i128, 0i64);
    weights
        .iter()
        .map(|w| {
            seen += i128::from(w.abs());
            let upto = if sum == 0 {
                total
            } else {
                (i128::from(total) * seen / sum) as i64
            };
            let part = upto - given;
            given = upto;
            part
        })
        .collect()
}

/// Keeps what a fetch says about payments and item prices.
pub(super) fn remember(db: &Connection, orders: &[Order], payments: &[Payment]) -> CoreResult<()> {
    let mut state = load(db)?;
    let mut seen: HashMap<String, u32> = HashMap::new();
    for p in payments {
        // paid with a balance: no bank account or card has it
        let method = p.method.to_lowercase();
        if ["gutschein", "gift", "guthaben"]
            .iter()
            .any(|w| method.contains(w))
        {
            continue;
        }
        let (Some(date), Some(cents)) = (parse_date(&p.date), price_cents(&p.amount)) else {
            continue;
        };
        let charge = p.amount.contains(['-', '\u{2212}']);
        let mut codes: Vec<String> = p
            .orders
            .iter()
            .filter_map(|o| CODE.find(o).map(|m| m.as_str().to_string()))
            .collect();
        codes.sort();
        codes.dedup();
        if codes.is_empty() || cents == 0 {
            continue;
        }
        let paid = Paid {
            date,
            cents: if charge { -cents.abs() } else { cents.abs() },
            orders: codes,
        };
        // two equal charges on one day are two entries, in every fetch the same ones
        let key = format!("{}|{}|{}", paid.date, paid.cents, paid.orders.join(","));
        let n = seen.entry(key.clone()).or_default();
        *n += 1;
        state.payments.insert(format!("{key}|{n}"), paid);
    }
    for o in orders {
        let items: Option<Vec<(String, i64)>> = o
            .items
            .iter()
            .filter(|i| !i.title.trim().is_empty())
            .map(|i| {
                let cents = price_cents(&i.price)?.abs() * i64::from(i.qty.unwrap_or(1).max(1));
                Some((clean(&i.title), cents))
            })
            .collect();
        if let Some(items) = items.filter(|i| i.len() > 1) {
            state.items.insert(o.code.trim().to_string(), items);
        }
    }
    store(db, &state)
}

/// An item title in one line, short enough for a note.
fn clean(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = title
        .split_once(" – Bestellung ")
        .map_or(title.as_str(), |(t, _)| t);
    // an import appends the reference fields: name and address of the recipient
    let title = [" EREF:", " FREF:", " KREF:", " MREF:"]
        .iter()
        .fold(title, |t, tag| t.split_once(tag).map_or(t, |(t, _)| t))
        .trim_end();
    if title.chars().count() > 90 {
        format!("{}…", title.chars().take(89).collect::<String>().trim_end())
    } else {
        title.to_string()
    }
}

fn in_window(from: &str, to: &str, window: (i64, i64)) -> bool {
    match (crate::dates::parse_iso(from), crate::dates::parse_iso(to)) {
        (Some(a), Some(b)) => (window.0..=window.1).contains(&crate::dates::days_between(a, b)),
        _ => false,
    }
}

impl Book {
    fn load(db: &Connection, state: &State) -> CoreResult<Self> {
        let roles: HashMap<i64, CategoryRole> = Vault::category_roles(db)?
            .into_iter()
            .map(|(id, (role, _))| (id, role))
            .collect();
        let mut orders: HashMap<String, OrderRows> = HashMap::new();
        let mut st = db.prepare(
            "SELECT t.id, t.external_id, t.booking_date, t.amount_cents, t.counterparty,
                    t.purpose, t.category_id
               FROM transactions t
               JOIN accounts a ON a.id = t.account_id
               JOIN bank_connections c ON c.id = a.connection_id
              WHERE c.connector = 'amazon-orders' AND a.external_ref = 'amazon-orders-' || c.id
                AND t.deleted_ms IS NULL AND a.deleted_ms IS NULL
              ORDER BY t.booking_date, t.id",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let (id, ext, date, cents): (i64, String, String, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let (name, purpose): (String, String) = (r.get(4)?, r.get(5)?);
            let category = match state.categories.get(&id) {
                Some(before) => *before,
                None => r.get(6)?,
            };
            let Some(code) = CODE
                .find(&ext)
                .or_else(|| CODE.find(&name))
                .or_else(|| CODE.find(&purpose))
                .map(|m| m.as_str().to_string())
            else {
                continue;
            };
            let order = orders.entry(code.clone()).or_default();
            let part = Part {
                row: id,
                title: clean(&purpose),
                cents,
                category: category.filter(|c| roles.get(c) != Some(&CategoryRole::Neutral)),
            };
            if ext.contains("-contra:") || purpose.starts_with(CONTRA) {
                order.contras.push(part);
                continue;
            }
            if order.date.is_empty() {
                order.date = date;
            }
            // a discount is part of the order, any other credit is money that came back
            let discount = ext.starts_with("amazon-item:") || purpose.starts_with("Difference");
            if cents > 0 && !discount {
                order.refunds.push(part);
                continue;
            }
            match state.items.get(&code) {
                Some(items) if ext == format!("amazon:{code}") && cents != 0 => {
                    let weights: Vec<i64> = items.iter().map(|i| i.1).collect();
                    for ((title, _), cents) in items.iter().zip(allocate(cents, &weights)) {
                        order.parts.push(Part {
                            title: title.clone(),
                            cents,
                            ..part.clone()
                        });
                    }
                }
                _ => order.parts.push(part),
            }
        }
        // itemised orders keep one booking per item: the stored prices are not needed there
        for (code, order) in &mut orders {
            let rows: HashSet<i64> = order.parts.iter().map(|p| p.row).collect();
            if rows.len() > 1 && rows.len() < order.parts.len() {
                order.collapse(state.items.get(code).map_or(0, Vec::len));
            }
            // an import can lack an item: the offset still has what the order cost
            let offset: i64 = order.contras.iter().map(|c| c.cents.max(0)).sum();
            let missing = offset + order.parts.iter().map(|p| p.cents).sum::<i64>();
            if missing > 0 && !order.parts.is_empty() {
                order.parts.push(Part {
                    row: 0,
                    title: tr("Rest der Bestellung").into(),
                    cents: -missing,
                    category: None,
                });
            }
        }
        let mut st = db.prepare(&format!(
            "SELECT t.id, a.name, t.booking_date, t.amount_cents, t.category_id,
                    t.category_source = 'manual',
                    EXISTS(SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id),
                    t.note, t.counterparty || ' ' || t.purpose
               FROM transactions t JOIN accounts a ON a.id = t.account_id
              WHERE {} AND NOT {} AND a.kind <> 'order' AND t.amount_cents <> 0
                AND upper(t.currency) IN ('', 'EUR')
                AND NOT EXISTS (SELECT 1 FROM bank_connections c
                                 WHERE c.id = a.connection_id AND c.connector = 'amazon-orders')
                AND (t.counterparty || ' ' || t.purpose LIKE '%amazon%'
                     OR t.counterparty || ' ' || t.purpose LIKE '%amzn%')
                AND t.counterparty || ' ' || t.purpose NOT LIKE '%amazon visa%'
                AND t.purpose NOT LIKE '{CONTRA}%'
                AND t.booking_text NOT IN ('Amazon-Bestellung', 'Amazon-Erstattung')
              ORDER BY t.booking_date, t.id",
            crate::vault::LIVE_BOOKINGS_SQL,
            crate::vault::PENDING_SQL
        ))?;
        let charges = st
            .query_map([], |r| {
                let text: String = r.get(8)?;
                Ok(Charge {
                    id: r.get(0)?,
                    account: r.get(1)?,
                    date: r.get(2)?,
                    cents: r.get(3)?,
                    category: r.get(4)?,
                    manual: r.get(5)?,
                    split: r.get(6)?,
                    note: r.get(7)?,
                    codes: CODE
                        .find_iter(&text)
                        .map(|m| m.as_str().to_string())
                        .collect(),
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(Self {
            orders,
            charges,
            roles,
        })
    }

    fn neutral(&self, category: Option<i64>) -> bool {
        category.is_some_and(|c| self.roles.get(&c) == Some(&CategoryRole::Neutral))
    }

    /// The charge has no category the user chose for the money spent.
    fn takes_items(&self, c: &Charge) -> bool {
        !c.split && (!c.manual || c.category.is_none() || self.neutral(c.category))
    }

    /// The charges there must be: those of the payment history, else the order totals.
    fn expected(&self, state: &State) -> Vec<Expected> {
        let mut out: Vec<Expected> = state
            .payments
            .values()
            .filter(|p| p.orders.iter().any(|o| self.orders.contains_key(o)))
            .map(|p| Expected {
                date: p.date.clone(),
                cents: p.cents,
                orders: p.orders.clone(),
                paid: true,
            })
            .collect();
        let known = |refund: bool| -> HashSet<&String> {
            state
                .payments
                .values()
                .filter(|p| (p.cents > 0) == refund)
                .flat_map(|p| &p.orders)
                .collect()
        };
        let (charged, refunded) = (known(false), known(true));
        let mut codes: Vec<&String> = self.orders.keys().collect();
        codes.sort();
        for code in codes {
            let order = &self.orders[code];
            let total: i64 = order.parts.iter().map(|p| p.cents).sum();
            if total < 0 && !charged.contains(code) {
                out.push(Expected {
                    date: order.date.clone(),
                    cents: total,
                    orders: vec![code.clone()],
                    paid: false,
                });
            }
            if !refunded.contains(code) {
                out.extend(order.refunds.iter().map(|r| Expected {
                    date: order.date.clone(),
                    cents: r.cents,
                    orders: vec![code.clone()],
                    paid: false,
                }));
            }
        }
        out
    }

    /// Pairs of charge and expected entry that are unique both ways, and the entries left.
    fn pair(&self, state: &State) -> (Vec<(usize, Expected)>, Vec<Expected>) {
        let mut open = self.expected(state);
        let mut free: Vec<usize> = Vec::new();
        for (i, c) in self.charges.iter().enumerate() {
            match state.links.get(&c.id) {
                // a linked charge has used up its entry
                Some(link) => {
                    if let Some(n) = open
                        .iter()
                        .position(|e| e.cents == c.cents && e.orders == link.orders)
                    {
                        open.remove(n);
                    }
                }
                None => free.push(i),
            }
        }
        let mut pairs = Vec::new();
        let windows = WINDOWS
            .iter()
            .map(|w| (*w, false))
            .chain([(REFUND_WINDOW, true)]);
        for (window, refunds_only) in windows {
            loop {
                let mut by_amount: HashMap<i64, Vec<usize>> = HashMap::new();
                for &i in &free {
                    by_amount.entry(self.charges[i].cents).or_default().push(i);
                }
                let hits: Vec<Vec<usize>> = open
                    .iter()
                    .map(|e| {
                        if refunds_only && (e.cents < 0 || e.paid) {
                            return Vec::new();
                        }
                        let same = by_amount.get(&e.cents).into_iter().flatten().copied();
                        same.filter(|&i| {
                            let c = &self.charges[i];
                            // an order code in the bank's text settles it
                            (c.codes.is_empty() || c.codes.iter().any(|o| e.orders.contains(o)))
                                && in_window(&e.date, &c.date, window)
                        })
                        .collect()
                    })
                    .collect();
                let mut claims: HashMap<usize, u32> = HashMap::new();
                for &i in hits.iter().flatten() {
                    *claims.entry(i).or_default() += 1;
                }
                // unique both ways, so no two of these share a charge
                let before = pairs.len();
                let mut left = Vec::with_capacity(open.len());
                for (e, h) in open.into_iter().zip(&hits) {
                    match h.as_slice() {
                        [only] if claims[only] == 1 => pairs.push((*only, e)),
                        _ => left.push(e),
                    }
                }
                open = left;
                if pairs.len() == before {
                    break;
                }
                let taken: HashSet<usize> = pairs[before..].iter().map(|p| p.0).collect();
                free.retain(|i| !taken.contains(i));
            }
        }
        (pairs, open)
    }

    /// The items a charge (or refund) over `cents` of these orders covers.
    fn parts_for(&self, orders: &[String], cents: i64) -> Vec<Part> {
        let known: Vec<&OrderRows> = orders.iter().filter_map(|o| self.orders.get(o)).collect();
        let all: Vec<Part> = known.iter().flat_map(|o| o.parts.clone()).collect();
        if cents > 0 {
            return vec![self.refund(&known, &all, orders, cents)];
        }
        let discounted = all.iter().any(|p| p.cents > 0);
        if !discounted && all.iter().map(|p| p.cents).sum::<i64>() == cents {
            return all;
        }
        // one shipment of several: the items that make up exactly this amount
        if let Some(some) = only_subset(&all, cents).filter(|s| s.iter().all(|p| p.cents < 0)) {
            return some;
        }
        // a discount makes every item cheaper, it is no income of its own; the same for an
        // order partly paid with a balance, or prices that do not add up
        let paid: Vec<Part> = all.into_iter().filter(|p| p.cents < 0).collect();
        let weights: Vec<i64> = paid.iter().map(|p| p.cents).collect();
        paid.into_iter()
            .zip(allocate(cents, &weights))
            .map(|(p, cents)| Part { cents, ..p })
            .collect()
    }

    fn refund(&self, known: &[&OrderRows], all: &[Part], orders: &[String], cents: i64) -> Part {
        let row = known
            .iter()
            .flat_map(|o| &o.refunds)
            .find(|r| r.cents == cents);
        let same: Vec<&Part> = all.iter().filter(|p| p.cents == -cents).collect();
        let item = match same.as_slice() {
            [one] => Some(*one),
            _ if all.len() == 1 => all.first(),
            _ => None,
        };
        let contra = known
            .iter()
            .flat_map(|o| &o.contras)
            .find(|c| c.cents == -cents);
        let first = all.iter().find_map(|p| p.category);
        let common = first.filter(|_| all.iter().all(|p| p.category == first));
        Part {
            row: row.map_or(0, |r| r.row),
            title: format!(
                "Erstattung: {}",
                item.map_or_else(|| orders.join(", "), |i| i.title.clone())
            ),
            cents,
            category: row
                .and_then(|r| r.category)
                .or(contra.and_then(|c| c.category))
                .or(item.and_then(|i| i.category))
                .or(common),
        }
    }

    fn describe(&self, charge: Option<&Charge>, e: &Expected) -> AmazonLinkMatch {
        let cents = charge.map_or(e.cents, |c| c.cents);
        // what linking leads to: a category the user gave the charge stays or fills the gaps
        let own = charge.and_then(|c| c.category.filter(|_| !self.neutral(c.category)));
        let keeps = charge.is_some_and(|c| !self.takes_items(c));
        AmazonLinkMatch {
            booking_id: charge.map_or(0, |c| c.id),
            booking_date: charge.map_or(&e.date, |c| &c.date).clone(),
            account_name: charge.map_or(String::new(), |c| c.account.clone()),
            amount_cents: cents,
            orders: e.orders.clone(),
            parts: self
                .parts_for(&e.orders, cents)
                .into_iter()
                .map(|p| AmazonLinkPart {
                    title: p.title,
                    category_id: if keeps { own } else { p.category.or(own) },
                    amount_cents: p.cents,
                })
                .collect(),
        }
    }

    /// Orders the user can choose for an open charge: the same amount first, else a bigger
    /// order of these days (a part of it, or partly paid with a balance).
    fn choices(&self, c: &Charge, left: &[Expected]) -> Vec<AmazonLinkMatch> {
        let near = |e: &&Expected| in_window(&e.date, &c.date, (-10, 45));
        let mut found: Vec<&Expected> = left
            .iter()
            .filter(|e| e.cents == c.cents)
            .filter(near)
            .collect();
        if found.is_empty() {
            found = left
                .iter()
                .filter(|e| (e.cents < 0) == (c.cents < 0) && e.cents.abs() > c.cents.abs())
                .filter(near)
                .collect();
        }
        let day = |s: &str| crate::dates::parse_iso(s).map_or(0, crate::dates::day_number);
        found.sort_by_key(|e| (day(&e.date) - day(&c.date)).abs());
        found.truncate(6);
        found
            .into_iter()
            .map(|e| AmazonLinkMatch {
                booking_date: e.date.clone(),
                booking_id: 0,
                ..self.describe(Some(c), e)
            })
            .collect()
    }

    /// Makes `charge` the booking of these orders.
    fn link(
        &self,
        db: &Connection,
        state: &mut State,
        charge: &Charge,
        orders: &[String],
    ) -> CoreResult<()> {
        let parts = self.parts_for(orders, charge.cents);
        let order_rows = || orders.iter().filter_map(|o| self.orders.get(o));
        // the neutral category the order's bookings take: the charge's own, else the offset's
        let mut neutral = charge.category.filter(|_| self.neutral(charge.category));
        for contra in order_rows().flat_map(|o| &o.contras) {
            if neutral.is_none() {
                let c: Option<i64> = db.query_row(
                    "SELECT category_id FROM transactions WHERE id = ?1",
                    [contra.row],
                    |r| r.get(0),
                )?;
                neutral = c.filter(|_| self.neutral(c));
            }
        }
        if neutral.is_none() {
            neutral = self
                .roles
                .iter()
                .filter(|(_, r)| **r == CategoryRole::Neutral)
                .map(|(id, _)| *id)
                .min();
        }
        let mut link = Link {
            orders: orders.to_vec(),
            category: charge.category,
            ..Default::default()
        };
        // money back without a known category stays what it is: it would count as income
        let unknown = charge.cents > 0 && parts.iter().all(|p| p.category.is_none());
        if self.takes_items(charge) && !unknown {
            let own = charge.category.filter(|_| !self.neutral(charge.category));
            let lines: Vec<TransactionSplitInput> = parts
                .iter()
                .filter(|p| p.cents != 0)
                .map(|p| TransactionSplitInput {
                    uuid: None,
                    category_id: p.category.or(own),
                    amount_cents: p.cents,
                    note: p.title.clone(),
                })
                .collect();
            if lines.len() > 1 {
                crate::planning::validate_splits(charge.cents, &lines)?;
                crate::planning::check_splittable(db, charge.id)?;
                crate::planning::store_splits(db, charge.id, &lines)?;
                crate::planning::enforce_split_rules_for(db, charge.id)?;
            } else {
                let category = lines.first().and_then(|l| l.category_id);
                crate::vault::bookings::write_manual_category(db, charge.id, category)?;
            }
            link.changed = true;
        }
        if charge.note.trim().is_empty() {
            let titles: Vec<&str> = parts.iter().map(|p| p.title.as_str()).collect();
            link.note = format!("{} – Bestellung {}", titles.join("; "), orders.join(", "));
            write_note(db, charge.id, &link.note)?;
        }
        if let Some(neutral) = neutral {
            let mut rows: BTreeSet<i64> = parts.iter().map(|p| p.row).collect();
            rows.remove(&0);
            if charge.cents < 0 {
                let discounts = order_rows().flat_map(|o| &o.parts).filter(|p| p.cents > 0);
                rows.extend(discounts.map(|p| p.row));
            }
            // an offset with a category would count next to the charge
            let offsets = order_rows()
                .flat_map(|o| &o.contras)
                .filter(|c| c.category.is_some())
                .filter(|c| match charge.cents > 0 {
                    true => c.cents == -charge.cents,
                    false => c.cents > 0,
                });
            rows.extend(offsets.map(|c| c.row));
            for row in rows {
                if crate::planning::is_split(db, row)? || state.categories.contains_key(&row) {
                    continue;
                }
                let before: Option<i64> = db.query_row(
                    "SELECT category_id FROM transactions WHERE id = ?1",
                    [row],
                    |r| r.get(0),
                )?;
                state.categories.insert(row, before);
                link.rows.push(row);
                crate::vault::bookings::write_manual_category(db, row, Some(neutral))?;
            }
        }
        state.unlinked.remove(&charge.id);
        state.links.insert(charge.id, link);
        Ok(())
    }
}

impl OrderRows {
    /// Turns the `n` parts made from one booking back into that booking.
    fn collapse(&mut self, n: usize) {
        let mut out: Vec<Part> = Vec::new();
        for p in std::mem::take(&mut self.parts) {
            match out.last_mut() {
                Some(last) if n > 1 && last.row == p.row => last.cents += p.cents,
                _ => out.push(p),
            }
        }
        self.parts = out;
    }
}

/// The one set of parts that adds up to `cents`; `None` = none, or several.
fn only_subset(parts: &[Part], cents: i64) -> Option<Vec<Part>> {
    if parts.len() < 2 || parts.len() > 16 {
        return None;
    }
    let mut found = None;
    for mask in 1u32..(1 << parts.len()) {
        let sum: i64 = parts
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, p)| p.cents)
            .sum();
        if sum == cents {
            if found.is_some() {
                return None;
            }
            found = Some(mask);
        }
    }
    let mask = found?;
    let chosen = parts.iter().enumerate();
    Some(
        chosen
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, p)| p.clone())
            .collect(),
    )
}

fn write_note(db: &Connection, id: i64, note: &str) -> CoreResult<()> {
    db.execute(
        "UPDATE transactions SET note = ?1, note_ms = MAX(note_ms + 1, ?3) WHERE id = ?2",
        params![note, id, crate::dates::now_ms()],
    )?;
    Ok(())
}

/// Links the unique matches after a fetch, once the user has accepted matches before.
pub(crate) fn after_fetch(db: &Connection) -> CoreResult<()> {
    // an unreadable state is reported by the plan, not by every bank's fetch
    if let Ok(mut state) = load(db)
        && state.auto
    {
        link_matches(db, &mut state, None)?;
    }
    Ok(())
}

/// `only`: these charges; `None` = every one the user did not unlink.
fn link_matches(db: &Connection, state: &mut State, only: Option<&[i64]>) -> CoreResult<u32> {
    let book = Book::load(db, state)?;
    let mut linked = 0;
    for (i, e) in book.pair(state).0 {
        let charge = &book.charges[i];
        let wanted = match only {
            Some(ids) => ids.contains(&charge.id),
            None => !state.unlinked.contains(&charge.id),
        };
        // one that cannot be split (a loan has it) must not fail the fetch
        if wanted && crate::planning::check_splittable(db, charge.id).is_ok() {
            book.link(db, state, charge, &e.orders)?;
            linked += 1;
        }
    }
    if linked > 0 {
        store(db, state)?;
    }
    Ok(linked)
}

#[uniffi::export]
impl Vault {
    /// Which charge belongs to which Amazon order. Changes nothing.
    pub fn amazon_link_plan(&self) -> Result<AmazonLinkPlan, CoreError> {
        let db = self.db()?;
        let state = load(&db)?;
        let book = Book::load(&db, &state)?;
        let (pairs, left) = book.pair(&state);
        let paired: HashSet<usize> = pairs.iter().map(|(i, _)| *i).collect();
        let open = book
            .charges
            .iter()
            .enumerate()
            .filter(|(i, c)| {
                !paired.contains(i) && !state.links.contains_key(&c.id) && book.takes_items(c)
            })
            .map(|(_, c)| AmazonOpenCharge {
                booking_id: c.id,
                booking_date: c.date.clone(),
                account_name: c.account.clone(),
                amount_cents: c.cents,
                choices: book.choices(c, &left),
            })
            .rev()
            .collect();
        let mut matches: Vec<AmazonLinkMatch> = pairs
            .iter()
            .map(|(i, e)| book.describe(Some(&book.charges[*i]), e))
            .collect();
        matches.sort_by(|a, b| b.booking_date.cmp(&a.booking_date));
        let linked = book
            .charges
            .iter()
            .rev()
            .filter_map(|c| {
                let link = state.links.get(&c.id)?;
                Some(AmazonLinkMatch {
                    booking_id: c.id,
                    booking_date: c.date.clone(),
                    account_name: c.account.clone(),
                    amount_cents: c.cents,
                    orders: link.orders.clone(),
                    parts: vec![AmazonLinkPart {
                        title: c.note.clone(),
                        category_id: c.category,
                        amount_cents: c.cents,
                    }],
                })
            })
            .collect();
        Ok(AmazonLinkPlan {
            matches,
            open,
            linked,
            has_payments: !state.payments.is_empty(),
        })
    }

    /// Links these charges as `amazon_link_plan` lists them; from now on every fetch links
    /// new unique matches itself. Returns how many were linked.
    pub fn apply_amazon_links(&self, booking_ids: Vec<i64>) -> Result<u32, CoreError> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        let mut state = load(&tx)?;
        state.auto = true;
        let linked = link_matches(&tx, &mut state, Some(&booking_ids))?;
        store(&tx, &state)?;
        tx.commit()?;
        Ok(linked)
    }

    /// Links an open charge to the orders the user chose.
    pub fn link_amazon_charge(
        &self,
        booking_id: i64,
        orders: Vec<String>,
    ) -> Result<(), CoreError> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        let mut state = load(&tx)?;
        let book = Book::load(&tx, &state)?;
        let charge = book.charges.iter().find(|c| c.id == booking_id);
        let known = !orders.is_empty() && orders.iter().all(|o| book.orders.contains_key(o));
        let Some(charge) = charge.filter(|c| known && !state.links.contains_key(&c.id)) else {
            return Err(CoreError::invalid(tr(
                "Diese Abbuchung lässt sich der Bestellung nicht zuordnen.",
            )));
        };
        book.link(&tx, &mut state, charge, &orders)?;
        store(&tx, &state)?;
        tx.commit()?;
        Ok(())
    }

    /// Takes a link back: the charge and the order's bookings get what they had before.
    pub fn unlink_amazon_charge(&self, booking_id: i64) -> Result<(), CoreError> {
        let db = self.db()?;
        let tx = db.unchecked_transaction()?;
        let mut state = load(&tx)?;
        let Some(link) = state.links.remove(&booking_id) else {
            return Ok(());
        };
        let live = |category: Option<i64>| -> CoreResult<Option<i64>> {
            Ok(match category {
                Some(c) => tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM categories WHERE id = ?1 AND deleted_ms IS NULL)",
                        [c],
                        |r| r.get::<_, bool>(0),
                    )?
                    .then_some(c),
                None => None,
            })
        };
        if link.changed {
            if crate::planning::is_split(&tx, booking_id)? {
                crate::planning::store_splits(&tx, booking_id, &[])?;
            }
            let before = live(link.category)?;
            crate::vault::bookings::write_manual_category(&tx, booking_id, before)?;
        }
        let note: String = tx.query_row(
            "SELECT note FROM transactions WHERE id = ?1",
            [booking_id],
            |r| r.get(0),
        )?;
        if !link.note.is_empty() && note == link.note {
            write_note(&tx, booking_id, "")?;
        }
        for row in link.rows {
            if let Some(before) = state.categories.remove(&row) {
                crate::vault::bookings::write_manual_category(&tx, row, live(before)?)?;
            }
        }
        state.unlinked.insert(booking_id);
        store(&tx, &state)?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "amazon_links_tests.rs"]
mod tests;
