//! Links the orders of an Amazon account to the charges on the bank account or card.
//!
//! An order account that offsets its orders books them in full: its items are the spending, each
//! with its category, and the charge and the offset are the two sides of a transfer. Without an
//! offset (or with an item missing) the charge has to count instead: it takes the items as split
//! parts and the order's own bookings become neutral. Either way nothing counts twice, and the
//! charge names the items in its note. What Amazon's payment history says (day, amount, orders of
//! each charge) decides; without it the order total does. Only a match that is unique both ways
//! is made, everything else stays open for the user.
//!
//! The state is a JSON document in `settings` (not merged between devices): the splits, notes
//! and categories it leads to sync like any other edit.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::amazon_orders::{CONTRA, Item, Order, Payment, parse_date, price_cents};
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
    /// Items (title, price) Amazon shows for orders whose import lacks some. Read once; empty =
    /// Amazon does not show them either.
    #[serde(default)]
    details: BTreeMap<String, Vec<(String, Option<i64>)>>,
    /// Charge -> what linking it changed.
    #[serde(default)]
    links: BTreeMap<i64, Link>,
    /// Charges the user took the link from: never linked again on their own.
    #[serde(default)]
    unlinked: BTreeSet<i64>,
    /// Order booking -> the category it had before linking changed it.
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
    /// Order bookings that linking changed.
    rows: Vec<i64>,
    /// The order's bookings count and the charge is a transfer, not the other way round.
    #[serde(default)]
    by_order: bool,
    /// The bookings that count for this charge -> the category linking gave them.
    #[serde(default)]
    carried: BTreeMap<i64, Option<i64>>,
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
    /// The import does not say what (all of) the order was.
    gap: bool,
    /// What Amazon says it was, for an order without a single item.
    named: Vec<(String, Option<i64>)>,
}

struct Charge {
    id: i64,
    account_id: i64,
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
    /// The order account, if the totals count it.
    account: Option<i64>,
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
    let Some(json) = Vault::setting_inner(db, STATE_KEY)? else {
        return Ok(State::default());
    };
    let mut state: State = serde_json::from_str(&json)
        .map_err(|_| CoreError::invalid(tr("Die Amazon-Zuordnung ist nicht lesbar.")))?;
    // a category deleted since then must not come back
    let mut st = db.prepare("SELECT id FROM categories WHERE deleted_ms IS NULL")?;
    let live: HashSet<i64> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    let links = state.links.values_mut().map(|l| &mut l.category);
    for category in links.chain(state.categories.values_mut()) {
        *category = category.filter(|c| live.contains(c));
    }
    Ok(state)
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

/// Imported orders that lack items nobody has asked Amazon for yet: a fetch reads them again.
pub(super) fn incomplete_orders(db: &Connection) -> CoreResult<HashSet<String>> {
    let state = load(db)?;
    let orders = Book::load(db, &state)?.orders.into_iter();
    Ok(orders
        .filter(|(code, o)| o.gap && !state.details.contains_key(code))
        .map(|(code, _)| code)
        .collect())
}

/// Keeps what a fetch says about payments, item prices (`orders`) and the items an import
/// lacks (`read`: every order of the fetch), and brings the links up to date.
pub(super) fn remember(
    db: &Connection,
    orders: &[Order],
    read: &[Order],
    payments: &[Payment],
) -> CoreResult<()> {
    let tx = db.unchecked_transaction()?;
    let db = &*tx;
    let mut state = load(db)?;
    let book = Book::load(db, &state)?;
    for o in read {
        let code = o.code.trim();
        // without a date the page was not an order: ask again next time
        if o.date.is_empty() || !book.orders.get(code).is_some_and(|b| b.gap) {
            continue;
        }
        let items: Vec<(String, Option<i64>)> = o
            .items
            .iter()
            .filter(|i| !i.title.trim().is_empty())
            .map(|i| (clean(&i.title), item_cents(i)))
            .collect();
        if !items.is_empty() || !state.details.contains_key(code) {
            state.details.insert(code.to_string(), items);
        }
    }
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
            .map(|i| Some((clean(&i.title), item_cents(i)?)))
            .collect();
        if let Some(items) = items.filter(|i| i.len() > 1) {
            state.items.insert(o.code.trim().to_string(), items);
        }
    }
    refresh(db, &mut state)?;
    store(db, &state)?;
    tx.commit()?;
    Ok(())
}

/// The price of all pieces of an item; `None` = not shown.
fn item_cents(i: &Item) -> Option<i64> {
    Some(price_cents(&i.price)?.abs() * i64::from(i.qty.unwrap_or(1).max(1)))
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
        let carried: HashSet<i64> = state
            .links
            .values()
            .flat_map(|l| l.carried.keys().copied())
            .collect();
        let mut account = None;
        let mut orders: HashMap<String, OrderRows> = HashMap::new();
        let mut st = db.prepare(&format!(
            "SELECT t.id, t.external_id, t.booking_date, t.amount_cents, t.counterparty,
                    t.purpose, t.category_id, a.id, {}
               FROM transactions t
               JOIN accounts a ON a.id = t.account_id
               LEFT JOIN user_groups g ON g.uuid = a.user_group_uuid AND g.deleted_ms IS NULL
               JOIN bank_connections c ON c.id = a.connection_id
              WHERE c.connector = 'amazon-orders' AND a.external_ref = 'amazon-orders-' || c.id
                AND t.deleted_ms IS NULL AND a.deleted_ms IS NULL
              ORDER BY t.booking_date, t.id",
            crate::vault::accounts::IN_TOTAL_SQL
        ))?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let (id, ext, date, cents): (i64, String, String, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let (name, purpose): (String, String) = (r.get(4)?, r.get(5)?);
            if r.get(8)? {
                account = Some(r.get(7)?);
            }
            let category = match state.categories.get(&id) {
                Some(before) if !carried.contains(&id) => *before,
                _ => r.get(6)?,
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
                    // paid back since: both sides count in the same category
                    category: order.refund_category(missing),
                });
            }
            order.gap = order.parts.is_empty() || order.parts.iter().any(Part::is_gap);
            if let Some(details) = state.details.get(code).filter(|_| order.gap) {
                order.fill(details);
            }
        }
        let mut st = db.prepare(&format!(
            "SELECT t.id, a.name, t.booking_date, t.amount_cents, t.category_id,
                    t.category_source = 'manual',
                    EXISTS(SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id),
                    t.note, t.counterparty || ' ' || t.purpose, a.id
               FROM transactions t JOIN accounts a ON a.id = t.account_id
              WHERE {} AND NOT {} AND a.kind <> 'order' AND t.amount_cents <> 0
                AND upper(t.currency) IN ('', 'EUR')
                AND NOT EXISTS (SELECT 1 FROM bank_connections c
                                 WHERE c.id = a.connection_id AND c.connector = 'amazon-orders')
                AND (t.counterparty || ' ' || t.purpose LIKE '%amazon%'
                     OR t.counterparty || ' ' || t.purpose LIKE '%amzn%'
                     OR t.counterparty LIKE 'AMZ*%')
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
                    account_id: r.get(9)?,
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
            account,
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
                // an import can have a refund twice: the same orders are one claim
                let mut claims: HashMap<usize, HashSet<Vec<String>>> = HashMap::new();
                for (e, h) in open.iter().zip(&hits) {
                    for &i in h {
                        claims.entry(i).or_default().insert(e.orders.clone());
                    }
                }
                let mut taken: HashSet<usize> = HashSet::new();
                // unique both ways, so no two of these share a charge
                let before = pairs.len();
                let mut left = Vec::with_capacity(open.len());
                for (e, h) in open.into_iter().zip(&hits) {
                    match h.as_slice() {
                        [only] if claims[only].len() == 1 && taken.insert(*only) => {
                            pairs.push((*only, e));
                        }
                        _ => left.push(e),
                    }
                }
                open = left;
                if pairs.len() == before {
                    break;
                }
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
        if all.is_empty() {
            return named_parts(&known, cents);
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
        let title = match (item, known) {
            (Some(i), _) => i.title.clone(),
            (None, [only]) if only.named.len() == 1 => only.named[0].0.clone(),
            _ => orders.join(", "),
        };
        let first = all.iter().find_map(|p| p.category);
        let common = first.filter(|_| all.iter().all(|p| p.category == first));
        Part {
            row: row.map_or(0, |r| r.row),
            title: format!("Erstattung: {title}"),
            cents,
            category: known
                .iter()
                .find_map(|o| o.refund_category(cents))
                .or(item.and_then(|i| i.category))
                .or(common),
        }
    }

    /// For a purchase (or its refund) that came back in full and whose items have no category:
    /// the one its refund has. `Some(None)` = neither has one, both are neutral.
    fn returned(&self, orders: &[String], cents: i64) -> Option<Option<i64>> {
        let known: Vec<&OrderRows> = orders.iter().filter_map(|o| self.orders.get(o)).collect();
        let all: Vec<Part> = known.iter().flat_map(|o| o.parts.clone()).collect();
        let back = cents.abs();
        let whole = all.is_empty() || all.iter().map(|p| p.cents).sum::<i64>() == -back;
        let refunded = known
            .iter()
            .any(|o| o.refunds.iter().any(|r| r.cents == back));
        (whole && refunded && all.iter().all(|p| p.category.is_none()))
            .then(|| self.refund(&known, &all, orders, back).category)
    }

    /// What linking makes of the charge, one line per item; `None` = it stays as it is.
    /// `before`: the category it had, `neutral`: the one the order's bookings take.
    fn lines(
        &self,
        charge: &Charge,
        orders: &[String],
        before: Option<i64>,
        neutral: Option<i64>,
    ) -> Option<Vec<TransactionSplitInput>> {
        let parts = self.parts_for(orders, charge.cents);
        let own = before.filter(|_| !self.neutral(before));
        let returned = self.returned(orders, charge.cents);
        let rest = returned.and_then(|c| c.or(neutral));
        // money back without a known category stays what it is: it would count as income
        let unknown = charge.cents > 0 && parts.iter().all(|p| p.category.is_none());
        if unknown && (before.is_some() || rest.is_none()) {
            return None;
        }
        let parts = parts.into_iter().filter(|p| p.cents != 0);
        Some(
            parts
                .map(|p| TransactionSplitInput {
                    uuid: None,
                    category_id: p.category.or(own).or(rest),
                    amount_cents: p.cents,
                    note: p.title,
                })
                .collect(),
        )
    }

    /// The neutral category the order's bookings take: the charge's own, else the offset's.
    fn neutral_for(
        &self,
        db: &Connection,
        own: Option<i64>,
        orders: &[String],
    ) -> CoreResult<Option<i64>> {
        if self.neutral(own) {
            return Ok(own);
        }
        let rows = orders.iter().filter_map(|o| self.orders.get(o));
        for contra in rows.flat_map(|o| &o.contras) {
            let c: Option<i64> = db.query_row(
                "SELECT category_id FROM transactions WHERE id = ?1",
                [contra.row],
                |r| r.get(0),
            )?;
            if self.neutral(c) {
                return Ok(c);
            }
        }
        let neutral = self.roles.iter();
        Ok(neutral
            .filter(|(_, r)| **r == CategoryRole::Neutral)
            .map(|(id, _)| *id)
            .min())
    }

    fn describe(&self, charge: Option<&Charge>, e: &Expected) -> AmazonLinkMatch {
        let cents = charge.map_or(e.cents, |c| c.cents);
        // what linking leads to: a category the user gave the charge stays or fills the gaps
        let own = charge.and_then(|c| c.category.filter(|_| !self.neutral(c.category)));
        let keeps = charge.is_some_and(|c| !self.takes_items(c));
        let returned = self.returned(&e.orders, cents).flatten();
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
                    category_id: if keeps {
                        own
                    } else {
                        p.category.or(own).or(returned)
                    },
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

    /// Links `charge` to these orders.
    fn link(
        &self,
        db: &Connection,
        state: &mut State,
        charge: &Charge,
        orders: &[String],
    ) -> CoreResult<()> {
        let parts = self.parts_for(orders, charge.cents);
        let mut link = Link {
            orders: orders.to_vec(),
            category: charge.category,
            ..Default::default()
        };
        if charge.note.trim().is_empty() {
            link.note = note_for(&parts, orders);
            write_note(db, charge.id, &link.note)?;
        }
        state.unlinked.remove(&charge.id);
        state.links.insert(charge.id, link.clone());
        if self.carry(db, state, charge)? {
            return Ok(());
        }
        let neutral = self.neutral_for(db, charge.category, orders)?;
        if self.takes_items(charge)
            && let Some(lines) = self.lines(charge, orders, charge.category, neutral)
        {
            write_lines(db, &charge.target(), &lines)?;
            link.changed = true;
        }
        self.neutralise(db, state, charge, &mut link)?;
        state.links.insert(charge.id, link);
        Ok(())
    }

    /// The order bookings that count instead of the charge, each with its lines; `None` = the
    /// order account does not have all of it, or the user split the charge in another way.
    fn carriers(
        &self,
        db: &Connection,
        state: &State,
        charge: &Charge,
        neutral: i64,
    ) -> CoreResult<Option<BTreeMap<i64, Vec<TransactionSplitInput>>>> {
        let link = &state.links[&charge.id];
        let known: Option<Vec<&OrderRows>> =
            link.orders.iter().map(|o| self.orders.get(o)).collect();
        let Some(known) = known.filter(|_| self.account.is_some()) else {
            return Ok(None);
        };
        let mut parts = self.parts_for(&link.orders, charge.cents);
        parts.retain(|p| p.cents != 0);
        let others = || state.links.iter().filter(|(id, _)| **id != charge.id);
        if charge.cents > 0 {
            let same = |p: &&Part| p.cents == charge.cents;
            let used: HashSet<i64> = others()
                .flat_map(|(_, l)| l.carried.keys().copied())
                .collect();
            let row = known
                .iter()
                .flat_map(|o| &o.refunds)
                .filter(same)
                .find(|r| !used.contains(&r.row));
            let offset = known.iter().flat_map(|o| &o.contras);
            let (Some(row), true) = (row, offset.into_iter().any(|c| c.cents == -charge.cents))
            else {
                return Ok(None);
            };
            parts[0].row = row.row;
        } else {
            let whole = known.iter().all(|o| {
                o.parts.iter().all(|p| p.row != 0) && o.contras.iter().any(|c| c.cents > 0)
            });
            let total: i64 = known.iter().flat_map(|o| &o.parts).map(|p| p.cents).sum();
            if !whole || parts.is_empty() || total > charge.cents {
                return Ok(None);
            }
        }
        // bookings another charge counts for already
        let held: HashSet<i64> = others()
            .filter(|(_, l)| !l.by_order)
            .flat_map(|(_, l)| l.rows.iter().copied())
            .collect();
        if parts.iter().any(|p| held.contains(&p.row)) {
            return Ok(None);
        }
        let now = current_lines(db, &charge.target())?;
        let own = charge.category.filter(|_| !self.neutral(charge.category));
        let categories: Vec<Option<i64>> = if charge.split {
            // the parts linking made, with the categories they have by now
            let mut left = now;
            let mut found = Vec::new();
            for p in &parts {
                let same = |l: &TransactionSplitInput| l.amount_cents == p.cents;
                let at = left
                    .iter()
                    .position(|l| same(l) && l.note == p.title)
                    .or_else(|| left.iter().position(same));
                let Some(at) = at else { return Ok(None) };
                found.push(left.remove(at).category_id.or(p.category));
            }
            if !left.is_empty() {
                return Ok(None);
            }
            found
        } else if own.is_some() && (link.changed || link.by_order || charge.manual) {
            // what the user says about the charge is about its items
            vec![own; parts.len()]
        } else if link.changed && charge.category.is_some() {
            // made neutral by the user, or bought and returned
            vec![charge.category; parts.len()]
        } else {
            let lines = self.lines(charge, &link.orders, charge.category, Some(neutral));
            match lines {
                Some(lines) => lines.into_iter().map(|l| l.category_id).collect(),
                // money back nobody knows the category of: as neutral as the charge was
                None => vec![charge.category; parts.len()],
            }
        };
        let mut chosen: HashMap<(i64, &str), Option<i64>> = HashMap::new();
        for (p, c) in parts.iter().zip(categories) {
            chosen.entry((p.row, p.title.as_str())).or_insert(c);
        }
        let mut out: BTreeMap<i64, Vec<TransactionSplitInput>> = BTreeMap::new();
        if charge.cents > 0 {
            let category = chosen.into_values().next().flatten();
            out.insert(parts[0].row, vec![line(category, &parts[0])]);
            return Ok(Some(out));
        }
        // the bookings keep their own amounts: a charge can be less (paid with a balance)
        let all = || known.iter().flat_map(|o| &o.parts);
        for p in all().filter(|p| p.cents < 0 && parts.iter().any(|c| c.row == p.row)) {
            let category = chosen.get(&(p.row, p.title.as_str())).copied();
            let category = category.unwrap_or(p.category);
            out.entry(p.row).or_default().push(line(category, p));
        }
        // a discount lowers the price of what was bought, it is no income of its own
        let main = out.values().flatten().min_by_key(|l| l.amount_cents);
        let main = main.and_then(|l| l.category_id);
        for p in all().filter(|p| p.cents > 0 && !held.contains(&p.row)) {
            out.insert(p.row, vec![line(main.or(p.category), p)]);
        }
        Ok(Some(out))
    }

    /// Makes the order's bookings count and the charge a transfer. Returns whether the order
    /// account can do that; if not, nothing has changed.
    fn carry(&self, db: &Connection, state: &mut State, charge: &Charge) -> CoreResult<bool> {
        let link = &state.links[&charge.id];
        let own = link.category.filter(|_| self.neutral(link.category));
        let Some(neutral) = self.neutral_for(db, own, &link.orders)? else {
            return Ok(false);
        };
        let Some(rows) = self.carriers(db, state, charge, neutral)? else {
            return Ok(false);
        };
        // the user cleared the charge: nothing to say about the items
        let cleared = link.by_order && !charge.split && charge.category.is_none();
        let rows = if cleared { BTreeMap::new() } else { rows };
        let first = !self.charges.iter().any(|c| {
            c.account_id == charge.account_id && state.links.get(&c.id).is_some_and(|l| l.by_order)
        });
        let taken: HashSet<i64> = state
            .links
            .iter()
            .filter(|(id, _)| **id != charge.id)
            .flat_map(|(_, l)| l.carried.keys().copied())
            .collect();
        let mut link = state.links[&charge.id].clone();
        for (row, lines) in rows {
            // the order's other charge has seen to it
            if taken.contains(&row) {
                continue;
            }
            let target = Target::load(db, row)?;
            let known = state.categories.contains_key(&row);
            // a split of the user's own stays
            if target.split && !known {
                continue;
            }
            if !known {
                state.categories.insert(row, target.category);
                link.rows.push(row);
            }
            let category = lines[0].category_id;
            if lines.len() > 1 || target.split || target.category != category {
                write_lines(db, &target, &lines)?;
            }
            if let [only] = lines.as_slice() {
                name_row(db, row, &only.note)?;
            }
            link.carried.insert(row, category);
        }
        if charge.split {
            crate::planning::store_splits(db, charge.id, &[])?;
        }
        if charge.split || charge.category != Some(neutral) {
            crate::vault::bookings::write_manual_category(db, charge.id, Some(neutral))?;
        }
        link.changed = true;
        link.by_order = true;
        self.neutralise(db, state, charge, &mut link)?;
        state.links.insert(charge.id, link);
        if first && let Some(account) = self.account {
            // the budget has to see the items where it saw the charge
            crate::envelopes::count_with(db, charge.account_id, account)?;
        }
        Ok(true)
    }

    /// Makes the bookings of the order that must not count neutral, each one once: the offset,
    /// and the items when the charge counts.
    /// Returns whether there were any.
    fn neutralise(
        &self,
        db: &Connection,
        state: &mut State,
        charge: &Charge,
        link: &mut Link,
    ) -> CoreResult<bool> {
        let others = state.links.iter().filter(|(id, _)| **id != charge.id);
        let mut counting: HashSet<i64> = others
            .flat_map(|(_, l)| l.carried.keys().copied())
            .collect();
        counting.extend(link.carried.keys());
        let categories = &mut state.categories;
        let known = link.rows.len();
        if let Some(neutral) = self.neutral_for(db, link.category, &link.orders)? {
            let order_rows = || link.orders.iter().filter_map(|o| self.orders.get(o));
            let parts = self.parts_for(&link.orders, charge.cents);
            let mut rows: BTreeSet<i64> = BTreeSet::new();
            if !link.by_order {
                rows.extend(parts.iter().map(|p| p.row));
                rows.remove(&0);
            }
            if charge.cents < 0 && !link.by_order {
                let discounts = order_rows().flat_map(|o| &o.parts).filter(|p| p.cents > 0);
                rows.extend(discounts.map(|p| p.row));
            } else if charge.cents > 0 {
                let same = order_rows()
                    .flat_map(|o| &o.refunds)
                    .filter(|r| r.cents == charge.cents);
                // the import has it twice: only one of them counts
                rows.extend(same.map(|r| r.row).filter(|r| !counting.contains(r)));
            }
            // an offset with a category would count next to the charge
            let offsets = order_rows()
                .flat_map(|o| &o.contras)
                .filter(|c| c.category.is_some() || link.by_order)
                .filter(|c| match charge.cents > 0 {
                    true => c.cents == -charge.cents,
                    false => c.cents > 0 || c.cents == charge.cents,
                });
            rows.extend(offsets.map(|c| c.row));
            for row in rows {
                if crate::planning::is_split(db, row)? || categories.contains_key(&row) {
                    continue;
                }
                let before: Option<i64> = db.query_row(
                    "SELECT category_id FROM transactions WHERE id = ?1",
                    [row],
                    |r| r.get(0),
                )?;
                if self.neutral(before) && link.by_order {
                    continue;
                }
                categories.insert(row, before);
                link.rows.push(row);
                crate::vault::bookings::write_manual_category(db, row, Some(neutral))?;
            }
        }
        Ok(link.rows.len() > known)
    }
}

impl Part {
    /// An amount the import has no item for.
    fn is_gap(&self) -> bool {
        self.cents < 0 && (self.row == 0 || self.title.starts_with("Difference"))
    }
}

impl OrderRows {
    /// The category of a refund over `cents`: an import has it on the refund or its offset.
    fn refund_category(&self, cents: i64) -> Option<i64> {
        let of = |parts: &[Part], cents: i64| parts.iter().find(|p| p.cents == cents)?.category;
        of(&self.refunds, cents).or_else(|| of(&self.contras, -cents))
    }

    /// Puts the items Amazon shows where the import only has an amount. The sum stays.
    fn fill(&mut self, details: &[(String, Option<i64>)]) {
        if self.parts.is_empty() {
            self.named = details.to_vec();
            return;
        }
        let gaps: Vec<usize> = (0..self.parts.len())
            .filter(|&i| self.parts[i].is_gap())
            .collect();
        let [at] = gaps[..] else { return };
        let mut left = details.to_vec();
        for p in self.parts.iter().filter(|p| p.cents < 0 && !p.is_gap()) {
            let same = left
                .iter()
                .position(|(title, cents)| *title == p.title || *cents == Some(-p.cents));
            // an item Amazon shows differently: what is missing would be a guess
            let Some(i) = same else { return };
            left.remove(i);
        }
        let gap = self.parts[at].clone();
        let prices: Option<Vec<i64>> = left.iter().map(|i| i.1).collect();
        let sum = prices.iter().flatten().sum::<i64>();
        let amounts = match prices {
            // what the items do not add up to is the shipping
            Some(p) if sum <= -gap.cents => p.iter().map(|c| -c).collect(),
            _ if left.len() == 1 => vec![gap.cents],
            Some(p) => allocate(gap.cents, &p),
            None => return,
        };
        let rest = gap.cents - amounts.iter().sum::<i64>();
        let mut parts: Vec<Part> = left
            .into_iter()
            .zip(amounts)
            .map(|((title, _), cents)| Part {
                title,
                cents,
                ..gap.clone()
            })
            .collect();
        if rest != 0 {
            parts.push(Part { cents: rest, ..gap });
        }
        self.parts.splice(at..=at, parts);
    }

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

/// A charge of orders without a single imported item: what Amazon says they were.
fn named_parts(orders: &[&OrderRows], cents: i64) -> Vec<Part> {
    let part = |title: String, cents: i64| Part {
        row: 0,
        title,
        cents,
        category: None,
    };
    let items: Vec<&(String, Option<i64>)> = orders.iter().flat_map(|o| &o.named).collect();
    let prices: Option<Vec<i64>> = items.iter().map(|i| i.1.filter(|c| *c > 0)).collect();
    match prices {
        Some(prices) if items.len() > 1 => items
            .iter()
            .zip(allocate(cents, &prices))
            .map(|(i, cents)| part(i.0.clone(), cents))
            .collect(),
        _ => {
            let titles: Vec<&str> = items.iter().map(|i| i.0.as_str()).collect();
            vec![part(titles.join("; "), cents)]
        }
    }
}

fn note_for(parts: &[Part], orders: &[String]) -> String {
    let titles: Vec<&str> = parts
        .iter()
        .map(|p| p.title.as_str())
        .filter(|t| !t.is_empty())
        .collect();
    let order = format!("Bestellung {}", orders.join(", "));
    if titles.is_empty() {
        order
    } else {
        format!("{} – {order}", titles.join("; "))
    }
}

/// A booking that takes lines: the charge or one of the order.
struct Target {
    id: i64,
    cents: i64,
    category: Option<i64>,
    split: bool,
}

impl Target {
    fn load(db: &Connection, id: i64) -> CoreResult<Self> {
        let (cents, category) = db.query_row(
            "SELECT amount_cents, category_id FROM transactions WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let split = crate::planning::is_split(db, id)?;
        Ok(Self {
            id,
            cents,
            category,
            split,
        })
    }
}

impl Charge {
    fn target(&self) -> Target {
        Target {
            id: self.id,
            cents: self.cents,
            category: self.category,
            split: self.split,
        }
    }
}

fn line(category_id: Option<i64>, p: &Part) -> TransactionSplitInput {
    TransactionSplitInput {
        uuid: None,
        category_id,
        amount_cents: p.cents,
        note: p.title.clone(),
    }
}

/// Notes what an order booking without a name of its own turned out to be.
fn name_row(db: &Connection, row: i64, title: &str) -> CoreResult<()> {
    let (purpose, note): (String, String) = db.query_row(
        "SELECT purpose, note FROM transactions WHERE id = ?1",
        [row],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if note.is_empty() && purpose.starts_with("Difference") && clean(&purpose) != title {
        write_note(db, row, title)?;
    }
    Ok(())
}

/// Several lines split the booking, a single one is its category.
fn write_lines(db: &Connection, to: &Target, lines: &[TransactionSplitInput]) -> CoreResult<()> {
    if lines.len() > 1 {
        crate::planning::validate_splits(to.cents, lines)?;
        crate::planning::check_splittable(db, to.id)?;
        crate::planning::store_splits(db, to.id, lines)?;
        crate::planning::enforce_split_rules_for(db, to.id)?;
    } else {
        if to.split {
            crate::planning::store_splits(db, to.id, &[])?;
        }
        let category = lines.first().and_then(|l| l.category_id);
        crate::vault::bookings::write_manual_category(db, to.id, category)?;
    }
    Ok(())
}

/// Brings linked charges up to date with what a fetch found out later: items an import lacks,
/// a refund. Only fills gaps, a category the charge or a line has stays.
fn refresh(db: &Connection, state: &mut State) -> CoreResult<()> {
    let book = Book::load(db, state)?;
    for charge in &book.charges {
        let Some(link) = state.links.get_mut(&charge.id) else {
            continue;
        };
        if !link.orders.iter().any(|o| book.orders.contains_key(o)) {
            continue;
        }
        let uncategorised = charge.category.is_none() && !charge.split;
        let neutral = book.neutral_for(db, link.category, &link.orders)?;
        if !link.by_order
            && (link.changed || uncategorised)
            && crate::planning::check_splittable(db, charge.id).is_ok()
            && let Some(new) = book.lines(charge, &link.orders, link.category, neutral)
        {
            link.changed |= update_lines(db, &charge.target(), new)?;
        }
        // an amount without a name in the order account turns out to be several items
        let parts = link.orders.iter().filter_map(|o| book.orders.get(o));
        let parts: Vec<&Part> = parts.flat_map(|o| &o.parts).collect();
        for row in link.carried.keys() {
            let lines = parts.iter().filter(|p| p.row == *row);
            let lines: Vec<_> = lines.map(|p| line(p.category, p)).collect();
            match lines.as_slice() {
                [] => {}
                [only] => name_row(db, *row, &only.note)?,
                _ => {
                    update_lines(db, &Target::load(db, *row)?, lines)?;
                }
            }
        }
        let note = note_for(&book.parts_for(&link.orders, charge.cents), &link.orders);
        if !link.note.is_empty() && charge.note == link.note && note != link.note {
            write_note(db, charge.id, &note)?;
            link.note = note;
        }
    }
    Ok(())
}

/// Gives a booking its new lines, unless the user has changed it. Returns whether it changed.
fn update_lines(db: &Connection, to: &Target, new: Vec<TransactionSplitInput>) -> CoreResult<bool> {
    let now = current_lines(db, to)?;
    let same = |l: &Vec<TransactionSplitInput>| {
        l.len() == now.len()
            && l.iter().zip(&now).all(|(a, b)| {
                (a.category_id, a.amount_cents, &a.note) == (b.category_id, b.amount_cents, &b.note)
            })
    };
    let Some(lines) = merge_lines(&now, new).filter(|l| !same(l)) else {
        return Ok(false);
    };
    write_lines(db, to, &lines)?;
    Ok(true)
}

fn current_lines(db: &Connection, charge: &Target) -> CoreResult<Vec<TransactionSplitInput>> {
    if !charge.split {
        return Ok(vec![TransactionSplitInput {
            uuid: None,
            category_id: charge.category,
            amount_cents: charge.cents,
            note: String::new(),
        }]);
    }
    let mut st = db.prepare_cached(
        "SELECT uuid, category_id, amount_cents, note FROM transaction_splits
          WHERE transaction_id = ?1 ORDER BY id",
    )?;
    let lines = st.query_map([charge.id], |r| {
        Ok(TransactionSplitInput {
            uuid: Some(r.get(0)?),
            category_id: r.get(1)?,
            amount_cents: r.get(2)?,
            note: r.get(3)?,
        })
    })?;
    Ok(lines.collect::<Result<_, _>>()?)
}

/// The new lines with the categories the current ones have. `None` = a current line with a
/// category of its own would be lost: the user has changed the charge.
fn merge_lines(
    now: &[TransactionSplitInput],
    new: Vec<TransactionSplitInput>,
) -> Option<Vec<TransactionSplitInput>> {
    let single = new.len() == 1;
    let mut left = now.to_vec();
    let mut added: Vec<Option<i64>> = Vec::new();
    let mut out = Vec::with_capacity(new.len());
    for mut line in new {
        let same = |l: &TransactionSplitInput| l.amount_cents == line.amount_cents;
        let at = left
            .iter()
            .position(|l| same(l) && l.note == line.note)
            .or_else(|| left.iter().position(same));
        match at.map(|i| left.remove(i)) {
            Some(old) => {
                line.category_id = old.category_id.or(line.category_id);
                line.uuid = old.uuid;
            }
            None => added.push(line.category_id),
        }
        if single {
            line.note = String::new();
        }
        out.push(line);
    }
    let kept = |c: Option<i64>| c.is_none() || (!added.is_empty() && added.iter().all(|a| *a == c));
    left.iter().all(|l| kept(l.category_id)).then_some(out)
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

/// Charges that are a transfer because their linked order counts: no habit of the user's.
pub(crate) fn payments_of_orders(db: &Connection) -> HashSet<i64> {
    // an unreadable state is reported by the plan, not by every suggestion
    let links = load(db).unwrap_or_default().links.into_iter();
    links
        .filter(|(_, l)| l.by_order)
        .map(|(id, _)| id)
        .collect()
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
    let mut changed = false;
    if only.is_none() {
        // a refund can be booked in the order account after its charge was linked
        for charge in &book.charges {
            let Some(link) = state.links.get(&charge.id) else {
                continue;
            };
            // linked by an older version, or before the order account had all of it; or the
            // user has filed the charge since
            let settled = link.by_order && book.neutral(charge.category);
            if !settled && book.carry(db, state, charge)? {
                changed = true;
                continue;
            }
            let mut link = state.links[&charge.id].clone();
            if book.neutralise(db, state, charge, &mut link)? {
                state.links.insert(charge.id, link);
                changed = true;
            }
        }
    }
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
    if linked > 0 || changed {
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
        if link.changed {
            if crate::planning::is_split(&tx, booking_id)? {
                crate::planning::store_splits(&tx, booking_id, &[])?;
            }
            crate::vault::bookings::write_manual_category(&tx, booking_id, link.category)?;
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
            // the refund of another charge by now
            if state.links.values().any(|l| l.carried.contains_key(&row)) {
                continue;
            }
            if let Some(before) = state.categories.remove(&row) {
                let now = Target::load(&tx, row)?;
                if let Some(given) = link.carried.get(&row) {
                    // filed by the user since: stays
                    if !now.split && now.category != *given {
                        continue;
                    }
                    if now.split {
                        crate::planning::store_splits(&tx, row, &[])?;
                    }
                }
                crate::vault::bookings::write_manual_category(&tx, row, before)?;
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
