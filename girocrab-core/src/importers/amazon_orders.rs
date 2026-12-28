//! Amazon customer account ("Meine Bestellungen"): every order becomes one
//! booking on a synthetic account, refunds become credit bookings.
//!
//! Amazon has no API and guards its login with WAF / captcha / 2FA, so the app
//! signs in inside an embedded WKWebView (same keyless approach as the card
//! portals). A script running in that logged-in page walks the order history,
//! reads every order-details page and hands compact JSON ([`Capture`]) to
//! [`Vault::import_amazon_orders`]. All interpretation (dates, amounts, refund
//! detection) happens here so it is unit-testable without a browser.
//!
//! Ported from the MoneyMoney extension `amazon-bestellungen.lua`; Business /
//! analytics-report handling is intentionally not included.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use rusqlite::OptionalExtension;
use serde::Deserialize;

use crate::connectors::{FetchResult, RemoteAccount, RemoteTransaction, SyncSummary};
use crate::dates::{find_de_date, iso, month_from_name};
use crate::error::CoreError;
use crate::i18n::tr;
use crate::models::{AccountKind, ConnectorKind};
use crate::money::parse_cents;
use crate::vault::Vault;

/// JSON produced by the in-page scraper.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Capture {
    #[serde(default)]
    pub orders: Vec<Order>,
    /// Amazon's payment history: which charge pays which order.
    #[serde(default)]
    pub payments: Vec<Payment>,
}

/// One entry of the payment history as displayed.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Payment {
    #[serde(default)]
    pub date: String,
    /// "-22,99 €" = charged, "+22,99 €" = refunded.
    #[serde(default)]
    pub amount: String,
    #[serde(default)]
    pub orders: Vec<String>,
    #[serde(default)]
    pub method: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Order {
    /// e.g. `028-1234567-1234567` (or `D01-…` for digital orders)
    pub code: String,
    /// Order date as displayed, e.g. `12. März 2025`.
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub items: Vec<Item>,
    /// Order summary rows (label / value text), e.g. "Gesamtsumme" / "45,98 €".
    #[serde(default)]
    pub rows: Vec<Row>,
    /// Details page said the order was cancelled before it was billed.
    #[serde(default)]
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Item {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub qty: Option<u32>,
    /// Product id from the item's `/dp/<ASIN>` link (#354); "" = no link.
    #[serde(default)]
    pub asin: String,
    /// Price of one piece as displayed, e.g. "16,99 €"; "" = not shown.
    #[serde(default)]
    pub price: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Row {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub bold: bool,
}

/// One normalised booking derived from an order.
#[derive(Debug, Clone, PartialEq)]
pub struct Booking {
    pub id: String,
    pub date: String,
    pub cents: i64,
    pub purpose: String,
    pub text: &'static str,
    /// ASINs of the purpose's items, comma separated, same order ("" = unknown).
    pub item_refs: String,
}

/// "12. März 2025", "March 12, 2025", "12.03.2025" -> "2025-03-12".
pub fn parse_date(s: &str) -> Option<String> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
    if let Some(d) = find_de_date(s) {
        return Some(iso(d));
    }
    // the longest month word wins: "May be delayed, ordered March 12" is March
    let month = s
        .split(|c: char| !c.is_alphabetic())
        .filter_map(|w| Some((w.chars().count(), month_from_name(w)?)))
        .max_by_key(|&(len, _)| len)
        .map(|(_, m)| m)?;
    let nums: Vec<u32> = NUMBER
        .find_iter(s)
        .filter_map(|m| m.as_str().parse().ok())
        .collect();
    let year = *nums.iter().find(|n| **n >= 1990)?;
    let day = *nums.iter().find(|n| (1..=31).contains(*n))?;
    crate::dates::ymd(i32::try_from(year).ok()?, month, day).map(iso)
}

/// First price found in free text ("EUR 12,99", "12,99 €", "Gesamt: 1.234,56 €").
/// Also accepts the English format amazon.de shows when the site language is
/// English ("€1,329.00", "€45.98"); a German-only pattern read "€1,329.00" as
/// 1,32 € and missed every amount below 1.000 €.
pub fn price_cents(s: &str) -> Option<i64> {
    static PRICE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"-?\s*(?:€\s*)?(?:\d{1,3}(?:[.,]\d{3})+|\d+)[.,]\d{2}\b").unwrap()
    });
    let m = PRICE.find(s)?;
    parse_cents(m.as_str()).ok()
}

fn has(label: &str, needles: &[&str]) -> bool {
    let l = label.to_lowercase();
    needles.iter().any(|n| l.contains(n))
}

/// Order grand total in cents: the "Gesamtsumme"/"Grand Total" row, else the
/// last bold row (refund rows are never the total).
fn total_cents(o: &Order) -> Option<i64> {
    let rows = || {
        o.rows
            .iter()
            .filter(|r| !has(&r.label, &["erstattung", "refund"]))
    };
    rows()
        .filter(|r| {
            has(
                &r.label,
                &[
                    "gesamtsumme",
                    "gesamtbetrag für",
                    "grand total",
                    "order total",
                ],
            )
        })
        .filter(|r| {
            !has(
                &r.label,
                &["zwischensumme", "subtotal", "ohne mwst", "vor "],
            )
        })
        .filter_map(|r| price_cents(&r.value))
        .next_back()
        .or_else(|| {
            rows()
                .filter(|r| r.bold)
                .filter_map(|r| price_cents(&r.value))
                .next_back()
        })
}

/// What the order cost: the grand total plus the gift card balance Amazon took
/// off it. That balance (gift cards, refunds of earlier returns) is money;
/// promotions and discounts are not and stay deducted. Amazon's own "Summe"
/// row has to confirm the result. Without one, only "Gesamtsumme" / "Grand
/// Total" are known to come after the deduction. Otherwise the total stands.
fn order_cents(o: &Order) -> Option<i64> {
    let total = total_cents(o)?;
    let last = |labels: &[&str]| {
        o.rows.iter().rev().find(|r| {
            let label = r.label.trim().trim_end_matches(':').trim_end();
            labels.contains(&label.to_lowercase().as_str())
        })
    };
    let balance = last(&[
        "geschenkgutschein",
        "geschenkgutscheine",
        "geschenkgutschein(e)",
        "gift card amount",
    ])
    // only a deduction: a positive amount is a gift card that was bought
    .filter(|r| r.value.contains(['-', '\u{2212}']))
    .and_then(|r| price_cents(&r.value));
    let Some(balance) = balance else {
        return Some(total);
    };
    let value = total + balance.abs();
    let confirmed = match last(&["summe"]).and_then(|r| price_cents(&r.value)) {
        Some(sum) => sum == value,
        None => last(&["gesamtsumme", "grand total"]).is_some(),
    };
    Some(if confirmed { value } else { total })
}

/// ASINs of the items that appear in the purpose (same filter, same order),
/// comma separated; "" if none is known. Only plain ASINs are kept.
fn item_refs(o: &Order) -> String {
    let refs: Vec<&str> = o
        .items
        .iter()
        .filter(|i| !i.title.trim().is_empty())
        .map(|i| {
            let a = i.asin.trim();
            if is_asin(a) { a } else { "" }
        })
        .collect();
    if refs.iter().all(|a| a.is_empty()) {
        String::new()
    } else {
        refs.join(",")
    }
}

/// An ASIN is 10 upper-case letters / digits (ISBN-10 products included).
pub fn is_asin(s: &str) -> bool {
    s.len() == 10
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn purpose(o: &Order) -> String {
    let items: Vec<String> = o
        .items
        .iter()
        .filter(|i| !i.title.trim().is_empty())
        .map(|i| {
            let t = i.title.split_whitespace().collect::<Vec<_>>().join(" ");
            match i.qty {
                Some(q) if q > 1 => format!("{q}× {t}"),
                _ => t,
            }
        })
        .collect();
    if items.is_empty() {
        format!("Bestellung {}", o.code)
    } else {
        format!("{} – Bestellung {}", items.join("; "), o.code)
    }
}

/// Orders -> bookings. Cancelled / unbilled / undated orders are skipped.
pub fn bookings(orders: &[Order]) -> Vec<Booking> {
    let mut out = Vec::new();
    for o in orders {
        let code = o.code.trim();
        let Some(date) = parse_date(&o.date) else {
            continue;
        };
        if code.is_empty() || o.cancelled {
            continue;
        }
        let purpose = purpose(o);
        // 0,00 € orders (Audible credits, fully promo-covered) stay visible as 0 € bookings
        if let Some(total) = order_cents(o).filter(|t| *t >= 0) {
            out.push(Booking {
                id: format!("amazon:{code}"),
                date: date.clone(),
                cents: -total,
                purpose: purpose.clone(),
                text: "Amazon-Bestellung",
                item_refs: item_refs(o),
            });
        }
        for (i, r) in o
            .rows
            .iter()
            .filter(|r| has(&r.label, &["erstattung", "refund"]))
            .enumerate()
        {
            if let Some(c) = price_cents(&r.value).filter(|c| *c > 0) {
                out.push(Booking {
                    id: format!("amazon-refund:{code}:{i}:{c}"),
                    date: date.clone(),
                    cents: c,
                    purpose: format!("Erstattung für Bestellung {code}"),
                    text: "Amazon-Erstattung",
                    item_refs: String::new(),
                });
            }
        }
    }
    out
}

/// Purpose of the entry that offsets an order, as the imported accounts have it.
pub(super) const CONTRA: &str = "Amazon contra ";

/// The same bookings the way an imported order account has them: one per item
/// and one that offsets the order, so the account stays at zero (the payment is
/// on the bank account or card). The first item keeps the order's id: documents
/// and the list of known orders go by it. Without a price for every item the
/// order stays one booking.
fn itemised(orders: &[Order], parsed: Vec<Booking>) -> Vec<Booking> {
    let mut out = Vec::new();
    for b in parsed {
        let code = code_of(&b.id).to_string();
        let contra = |id: String| Booking {
            id,
            cents: -b.cents,
            purpose: format!("{CONTRA}{code}"),
            text: "",
            item_refs: String::new(),
            ..b.clone()
        };
        if b.id.starts_with("amazon-refund:") {
            let n = b.id.split(':').nth(2).unwrap_or_default();
            let entry = contra(format!("amazon-refund-contra:{code}:{n}"));
            out.extend([b, entry]);
            continue;
        }
        let entry = (b.cents != 0).then(|| contra(format!("amazon-contra:{code}")));
        let items: Vec<&Item> = orders
            .iter()
            .find(|o| o.code.trim() == code)
            .map(|o| {
                o.items
                    .iter()
                    .filter(|i| !i.title.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let prices: Option<Vec<i64>> = items
            .iter()
            .map(|i| Some(price_cents(&i.price)?.abs() * i64::from(i.qty.unwrap_or(1).max(1))))
            .collect();
        match prices {
            Some(prices) if items.len() > 1 => {
                // shipping, discounts: what the items do not add up to
                let rest = b.cents + prices.iter().sum::<i64>();
                for (n, (item, cents)) in items.iter().zip(prices).enumerate() {
                    let one = Order {
                        code: code.clone(),
                        items: vec![(*item).clone()],
                        ..Default::default()
                    };
                    out.push(Booking {
                        id: match n {
                            0 => b.id.clone(),
                            _ => format!("amazon-item:{code}:{n}"),
                        },
                        cents: -cents,
                        purpose: purpose(&one),
                        item_refs: item_refs(&one),
                        ..b.clone()
                    });
                }
                if rest != 0 {
                    out.push(Booking {
                        id: format!("amazon-item:{code}:rest"),
                        cents: rest,
                        purpose: format!("Versand und Rabatte – Bestellung {code}"),
                        item_refs: String::new(),
                        ..b.clone()
                    });
                }
            }
            _ => out.push(b),
        }
        out.extend(entry);
    }
    out
}

fn to_fetch(connection_id: i64, name: &str, bookings: Vec<Booking>) -> FetchResult {
    let account_ref = format!("amazon-orders-{connection_id}");
    let transactions = bookings
        .into_iter()
        .map(|b| RemoteTransaction {
            account_ref: account_ref.clone(),
            external_id: b.id,
            booking_date: b.date.clone(),
            value_date: b.date,
            amount_cents: b.cents,
            currency: "EUR".into(),
            counterparty: "Amazon".into(),
            counterparty_iban: String::new(),
            purpose: b.purpose,
            booking_text: b.text.into(),
            item_refs: b.item_refs,
            ..Default::default()
        })
        .collect();
    FetchResult {
        accounts: vec![RemoteAccount {
            external_ref: account_ref,
            name: name.to_string(),
            owner: String::new(),
            iban: String::new(),
            account_number: String::new(),
            currency: "EUR".into(),
            kind: AccountKind::Order,
            balance_cents: 0,
            balance_date: crate::connectors::today(),
        }],
        transactions,
        state: None,
        // orders are not a real balance: accumulate the imported bookings
        adjust_balances: true,
        ..Default::default()
    }
}

/// Amazon has no API: a sync request always asks the app for the in-app
/// browser login, which then calls [`Vault::import_amazon_orders`].
pub struct WebOnlyConnector;

#[async_trait::async_trait]
impl crate::connectors::BankConnector for WebOnlyConnector {
    async fn begin(
        &mut self,
        _ctx: &crate::connectors::ConnectContext,
    ) -> crate::error::CoreResult<crate::connectors::Phase> {
        Err(CoreError::BrowserLoginRequired {
            message: tr("Bitte im Browser-Fenster bei Amazon anmelden.").into(),
        })
    }
    async fn respond(
        &mut self,
        _ctx: &crate::connectors::ConnectContext,
        _response: crate::connectors::ChallengeResponse,
    ) -> crate::error::CoreResult<crate::connectors::Phase> {
        Err(CoreError::BrowserLoginRequired {
            message: tr("Bitte im Browser-Fenster bei Amazon anmelden.").into(),
        })
    }
    async fn fetch(
        &mut self,
        _ctx: &crate::connectors::ConnectContext,
    ) -> crate::error::CoreResult<FetchResult> {
        Err(CoreError::BrowserLoginRequired {
            message: tr("Bitte im Browser-Fenster bei Amazon anmelden.").into(),
        })
    }
}

#[uniffi::export]
impl Vault {
    /// Imports the JSON captured from the Amazon order history (see module docs).
    pub fn import_amazon_orders(
        self: Arc<Self>,
        connection_id: i64,
        orders_json: String,
    ) -> Result<SyncSummary, CoreError> {
        self.logged_import(connection_id, |run| {
            let (kind, name) = self.portal_connection(connection_id)?;
            if kind != ConnectorKind::AmazonOrders {
                return Err(CoreError::InvalidInput {
                    message: "not an Amazon connection".into(),
                });
            }
            let capture = serde_json::from_str::<Capture>(&orders_json).ok();
            let orders = capture.as_ref().map_or(&[][..], |c| &c.orders);
            let mut parsed = bookings(orders);
            // every order found was already known and skipped (#1035): nothing new
            // or read again only for its items, a cancelled one is no booking
            let nothing = !orders.iter().any(|o| o.cancelled && !o.items.is_empty());
            if parsed.is_empty()
                && nothing
                && !capture.as_ref().is_some_and(|c| c.orders.is_empty())
            {
                return Err(CoreError::InvalidInput {
                    message: tr("Keine Bestellungen erkannt.").into(),
                });
            }
            self.free_imported_items(connection_id)?;
            let per_item = self.adopt_imported_orders(connection_id, &mut parsed)?;
            if per_item {
                parsed = itemised(orders, parsed);
            }
            self.heal_amazon_amounts(connection_id, &mut parsed)?;
            if let Some(c) = &capture {
                let kept = if per_item { &[][..] } else { orders };
                super::amazon_links::remember(&*self.db()?, kept, orders, &c.payments)?;
            }
            let before: i64 =
                self.db()?
                    .query_row("SELECT IFNULL(MAX(id), 0) FROM transactions", [], |r| {
                        r.get(0)
                    })?;
            let summary = run.store(kind, to_fetch(connection_id, &name, parsed))?;
            if per_item {
                self.categorise_contra(connection_id, before)?;
            }
            Ok(summary)
        })
    }
}

#[uniffi::export]
impl Vault {
    /// Codes of this login's orders whose booking is older than `reread_days`
    /// (#1035): the fetch skips their detail pages. Younger ones are read again,
    /// refunds and cancellations appear there later. `0` skips nothing ("Immer").
    /// An imported order that lacks items is read once more, whatever its age.
    pub fn amazon_orders_to_skip(
        self: Arc<Self>,
        connection_id: i64,
        reread_days: u32,
    ) -> Result<Vec<String>, CoreError> {
        if reread_days == 0 {
            return Ok(Vec::new());
        }
        let Some(cutoff) = crate::dates::add_days(crate::dates::today(), -i64::from(reread_days))
        else {
            return Ok(Vec::new());
        };
        let db = self.db()?;
        let cutoff = iso(cutoff);
        let mut codes = known_orders_before(&db, connection_id, &cutoff)?;
        if let Some(account) = order_account(&db, connection_id)? {
            let mut incomplete = super::amazon_links::incomplete_orders(&db)?;
            let sql = format!(
                "SELECT substr(external_id, instr(external_id, ':') + 1) FROM transactions
                  WHERE {TAKEN_OVER}"
            );
            let mut st = db.prepare(&sql)?;
            let taken = st.query_map(rusqlite::params![account, CONTRA], |r| {
                r.get::<_, String>(0)
            })?;
            for id in taken {
                // `{code}` or `{code}:{refund}`
                incomplete.extend(id?.split(':').next().map(str::to_string));
            }
            codes.extend(
                imported_orders(&db, account)?
                    .into_iter()
                    .filter(|(code, o)| o.last_date < cutoff && !incomplete.contains(code))
                    .map(|(code, _)| code),
            );
        }
        Ok(codes)
    }
}

/// Order codes (from `amazon:{code}` ids, deleted ones too) booked on the
/// login's order account before `cutoff` (`YYYY-MM-DD`).
fn known_orders_before(
    db: &rusqlite::Connection,
    connection_id: i64,
    cutoff: &str,
) -> Result<Vec<String>, CoreError> {
    let mut st = db.prepare(
        "SELECT substr(t.external_id, 8) FROM transactions t JOIN accounts a ON a.id = t.account_id
          WHERE a.connection_id = ?1 AND a.external_ref = ?2
            AND t.external_id LIKE 'amazon:%' AND t.booking_date < ?3
          ORDER BY t.booking_date, t.external_id",
    )?;
    let codes = st
        .query_map(
            rusqlite::params![
                connection_id,
                format!("amazon-orders-{connection_id}"),
                cutoff
            ],
            |r| r.get(0),
        )?
        .collect::<Result<_, _>>()?;
    Ok(codes)
}

/// Imported items of account `?1` that an older version took for a new offset (`?2`) of the
/// same day and amount: they got its id, and the offset was not booked.
const TAKEN_OVER: &str = "account_id = ?1 AND import_fp != '' AND deleted_ms IS NULL
    AND external_id LIKE 'amazon-%contra:%' AND purpose NOT LIKE ?2 || '%'";

/// The live order account of an Amazon login.
fn order_account(db: &rusqlite::Connection, connection_id: i64) -> Result<Option<i64>, CoreError> {
    Ok(db
        .query_row(
            "SELECT id FROM accounts WHERE connection_id = ?1 AND external_ref = ?2 AND deleted_ms IS NULL",
            rusqlite::params![connection_id, format!("amazon-orders-{connection_id}")],
            |r| r.get(0),
        )
        .optional()?)
}

/// What an account imported from another app holds of one order.
#[derive(Default)]
struct ImportedOrder {
    last_date: String,
    /// Amounts of its credit bookings (refunds, but also offsetting entries).
    credits: Vec<i64>,
    /// What came back in all: Amazon's page can show the sum of several refunds.
    refunded: i64,
}

/// Order code -> its bookings that did not come from this connector (deleted
/// ones too: they stay deleted). Imports book an order per item, so only the
/// order code tells that it is the same order.
fn imported_orders(
    db: &rusqlite::Connection,
    account_id: i64,
) -> Result<HashMap<String, ImportedOrder>, CoreError> {
    static CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(?:\d{3}|D\d{2})-\d{7}-\d{7}\b").expect("order code"));
    let mut st = db.prepare(
        "SELECT IFNULL(counterparty, '') || ' ' || IFNULL(purpose, ''), booking_date, amount_cents
           FROM transactions
          WHERE account_id = ?1 AND external_id NOT LIKE 'amazon:%'
            AND external_id NOT LIKE 'amazon-%'",
    )?;
    let mut rows = st.query([account_id])?;
    let mut out: HashMap<String, ImportedOrder> = HashMap::new();
    while let Some(r) = rows.next()? {
        let (text, date, cents): (String, String, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let Some(code) = CODE.find(&text) else {
            continue;
        };
        let order = out.entry(code.as_str().to_string()).or_default();
        order.last_date = order.last_date.clone().max(date);
        if cents > 0 {
            order.credits.push(cents);
            if text.contains("Refund for order") {
                order.refunded += cents;
            }
        }
    }
    Ok(out)
}

/// The order code in a booking id (`amazon:{code}`, `amazon-refund:{code}:…`).
fn code_of(id: &str) -> &str {
    id.split(':').nth(1).unwrap_or_default()
}

impl Vault {
    /// The first fetch of a login continues the order account imported from
    /// another app instead of adding a second one, and orders that account
    /// already holds are not booked again. The account is recognised by its
    /// orders: it shares one with this fetch and has an order code on most of
    /// its bookings (a bank account only mentions some). Several: no guess.
    /// Returns whether the login's account holds imported orders.
    fn adopt_imported_orders(
        &self,
        connection_id: i64,
        parsed: &mut Vec<Booking>,
    ) -> Result<bool, CoreError> {
        let account_ref = format!("amazon-orders-{connection_id}");
        let db = self.db()?;
        let known: bool = db.query_row(
            // includes soft-deleted rows
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE connection_id = ?1 AND external_ref = ?2)",
            rusqlite::params![connection_id, account_ref],
            |r| r.get(0),
        )?;
        if !known {
            let candidates: Vec<i64> = db
                .prepare(
                    "SELECT id FROM accounts a
                      WHERE (connection_id IS NULL OR external_ref LIKE 'moneymoney-db:%')
                        AND deleted_ms IS NULL AND archived_unix IS NULL AND IFNULL(iban, '') = ''
                        AND upper(IFNULL(currency, '')) IN ('', 'EUR')
                        AND (SELECT COUNT(*) FROM transactions t WHERE t.account_id = a.id)
                            <= 2 * (SELECT COUNT(*) FROM transactions t WHERE t.account_id = a.id
                                      AND IFNULL(t.counterparty, '') || ' ' || IFNULL(t.purpose, '')
                                          GLOB '*[0-9][0-9]-[0-9][0-9][0-9][0-9][0-9][0-9][0-9]-[0-9][0-9][0-9][0-9][0-9][0-9][0-9]*')",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let mut hits = Vec::new();
            for id in candidates {
                let orders = imported_orders(&db, id)?;
                if parsed.iter().any(|b| orders.contains_key(code_of(&b.id))) {
                    hits.push(id);
                }
            }
            if let [only] = hits.as_slice() {
                db.execute(
                    "UPDATE accounts SET connection_id = ?1, external_ref = ?2 WHERE id = ?3",
                    rusqlite::params![connection_id, account_ref, only],
                )?;
            }
        }
        let Some(account) = order_account(&db, connection_id)? else {
            return Ok(false);
        };
        let orders = imported_orders(&db, account)?;
        parsed.retain(|b| match orders.get(code_of(&b.id)) {
            // a refund the import does not have yet is new
            Some(o) => {
                b.id.starts_with("amazon-refund:")
                    && !o.credits.contains(&b.cents)
                    && o.refunded < b.cents
            }
            None => true,
        });
        Ok(!orders.is_empty())
    }

    /// Gives imported items an id of their own again: the fetch then books the offset.
    fn free_imported_items(&self, connection_id: i64) -> Result<(), CoreError> {
        let db = self.db()?;
        if let Some(account) = order_account(&db, connection_id)? {
            db.execute(
                &format!(
                    "UPDATE transactions SET external_id = 'mm-' || import_fp || '-r' || id
                      WHERE {TAKEN_OVER}"
                ),
                rusqlite::params![account, CONTRA],
            )?;
        }
        Ok(())
    }

    /// New offsetting entries (ids above `after`) no rule has categorised take
    /// the category of the account's latest imported one: the user files those
    /// as a transfer, else each would count as income.
    fn categorise_contra(&self, connection_id: i64, after: i64) -> Result<(), CoreError> {
        let db = self.db()?;
        let Some(account) = order_account(&db, connection_id)? else {
            return Ok(());
        };
        db.execute(
            "UPDATE transactions SET category_source = 'manual', category_id =
                    (SELECT category_id FROM transactions
                      WHERE account_id = ?1 AND id <= ?2 AND purpose LIKE ?3 || '%'
                        AND category_id IS NOT NULL AND deleted_ms IS NULL
                      ORDER BY booking_date DESC, id DESC LIMIT 1)
              WHERE account_id = ?1 AND id > ?2 AND category_source = 'none'
                AND external_id LIKE 'amazon-%contra:%'
                AND EXISTS (SELECT 1 FROM transactions
                             WHERE account_id = ?1 AND id <= ?2 AND purpose LIKE ?3 || '%'
                               AND category_id IS NOT NULL AND deleted_ms IS NULL)",
            rusqlite::params![account, after, CONTRA],
        )?;
        Ok(())
    }

    /// Order bookings already stored with a different total (e.g. the wrong
    /// 1,32 € read from "€1,329.00" by an older parser) are corrected in place;
    /// `store_fetch` only inserts new ids. The synthetic balance follows.
    fn heal_amazon_amounts(
        &self,
        connection_id: i64,
        parsed: &mut [Booking],
    ) -> Result<(), CoreError> {
        let account_ref = format!("amazon-orders-{connection_id}");
        let db = self.db()?;
        // one transaction for every correction: amount and balance commit
        // together, so a retry after a failure applies both again
        let tx = db.unchecked_transaction()?;
        let Ok(acc_id) = tx.query_row(
            "SELECT id FROM accounts WHERE connection_id = ?1 AND external_ref = ?2 AND archived_unix IS NULL AND deleted_ms IS NULL",
            rusqlite::params![connection_id, account_ref],
            |r| r.get::<_, i64>(0),
        ) else {
            return Ok(());
        };
        for b in parsed {
            // Refund ids historically include the amount. A rising cumulative
            // refund is the same captured row, not an additional credit.
            let prefix =
                b.id.starts_with("amazon-refund:")
                    .then(|| format!("{}:", b.id.rsplit_once(':').expect("refund id").0));
            let read =
                |r: &rusqlite::Row<'_>| -> rusqlite::Result<(i64, String, i64, i64, Option<i64>)> {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                };
            let mut old = tx
                .query_row(
                    "SELECT id, external_id, amount_cents, amount_ms, deleted_ms FROM transactions
                 WHERE account_id=?1 AND external_id=?2",
                    rusqlite::params![acc_id, b.id],
                    read,
                )
                .optional()?;
            if old.is_none()
                && let Some(prefix) = prefix
            {
                // Indexed range lookup, not one full account scan per order.
                let upper = format!("{prefix}\u{10ffff}");
                old = tx.query_row(
                    "SELECT id, external_id, amount_cents, amount_ms, deleted_ms FROM transactions
                     WHERE account_id=?1 AND external_id>=?2 AND external_id<?3
                     ORDER BY id DESC LIMIT 1",
                    rusqlite::params![acc_id, prefix, upper], read,
                ).optional()?;
            }
            if let Some((id, external_id, old, amount_ms, deleted)) = old {
                if deleted.is_some() {
                    b.id = external_id;
                    continue;
                }
                if old != b.cents {
                    let stamp = crate::dates::now_ms().max(amount_ms + 1);
                    tx.execute(
                        "UPDATE transactions SET amount_cents=?1, amount_ms=?3 WHERE id=?2",
                        rusqlite::params![b.cents, id, stamp],
                    )?;
                    tx.execute(
                        "UPDATE accounts SET balance_cents=balance_cents+?1 WHERE id=?2",
                        rusqlite::params![b.cents - old, acc_id],
                    )?;
                    // splits summed to the old amount (#1471): the correction
                    // invalidates the allocation — dropped and STAMPED newer in
                    // the same transaction, so the empty state survives the
                    // next field merge against a peer's stale allocation
                    tx.execute(
                        "UPDATE transactions SET splits_ms = MAX(?2, splits_ms + 1)
                          WHERE id = ?1
                            AND EXISTS(SELECT 1 FROM transaction_splits WHERE transaction_id = ?1)",
                        rusqlite::params![id, stamp],
                    )?;
                    tx.execute(
                        "DELETE FROM transaction_splits WHERE transaction_id = ?1",
                        rusqlite::params![id],
                    )?;
                    // the booking keeps the tags of its parts (#2773)
                    crate::tags::normalize_part_tags(&tx, Some(id))?;
                    crate::planning::enforce_split_rules_for(&tx, id)?;
                }
                // Keep the original stable booking key (also used by sync and
                // attachments); store_fetch must recognise this as the same row.
                b.id = external_id;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::store_fetch;

    fn order(json: &str) -> Order {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn dates() {
        assert_eq!(parse_date("12. März 2025").as_deref(), Some("2025-03-12"));
        assert_eq!(parse_date("3. Januar 2024").as_deref(), Some("2024-01-03"));
        assert_eq!(parse_date("March 12, 2025").as_deref(), Some("2025-03-12"));
        assert_eq!(
            parse_date("Order placed\nMay 3, 2025").as_deref(),
            Some("2025-05-03")
        );
        assert_eq!(
            parse_date("May be delayed, ordered March 12, 2025").as_deref(),
            Some("2025-03-12")
        );
        assert_eq!(parse_date("05.11.2025").as_deref(), Some("2025-11-05"));
        assert_eq!(parse_date("bald"), None);
        assert_eq!(parse_date("31.02.2025"), None);
        assert_eq!(parse_date("Bestellung 112.03.2025"), None);
        assert_eq!(parse_date("am 29.02.2024.").as_deref(), Some("2024-02-29"));
    }

    #[test]
    fn prices() {
        assert_eq!(price_cents("169,98€"), Some(16998));
        assert_eq!(price_cents("EUR 1.234,56"), Some(123456));
        assert_eq!(price_cents("-5,00 €"), Some(-500));
        assert_eq!(price_cents("gratis"), None);
        // English site language on amazon.de
        assert_eq!(price_cents("€1,329.00"), Some(132900));
        assert_eq!(price_cents("€45.98"), Some(4598));
        assert_eq!(price_cents("-€5.00"), Some(-500));
        assert_eq!(price_cents("€0.00"), Some(0));
    }

    #[test]
    fn english_site_language_order_totals() {
        // amazon.de with English UI: "€1,329.00" used to become -1,32 €, and
        // every order below 1.000 € ("€45.98") produced no booking at all.
        let iphone = order(
            r#"{"code":"302-1","date":"February 14, 2026","items":[{"title":"Apple iPhone 17 Pro Max 256 GB"}],
                "rows":[{"label":"Item(s) Subtotal:","value":"€1,329.00"},
                        {"label":"Postage & Packing:","value":"€0.00"},
                        {"label":"Total before VAT:","value":"€1,116.81"},
                        {"label":"Grand Total:","value":"€1,329.00","bold":true}]}"#,
        );
        let small = order(
            r#"{"code":"302-2","date":"March 1, 2026",
                "rows":[{"label":"Item(s) Subtotal:","value":"€45.98"},
                        {"label":"Grand Total:","value":"€45.98","bold":true},
                        {"label":"Refund Total","value":"€10.00"}]}"#,
        );
        let b = bookings(&[iphone, small]);
        assert_eq!(b.len(), 3);
        assert_eq!((b[0].cents, b[0].date.as_str()), (-132900, "2026-02-14"));
        assert_eq!(b[1].cents, -4598);
        assert_eq!(b[2].cents, 1000);
    }

    #[test]
    fn order_becomes_debit_and_refund_credit() {
        let o = order(
            r#"{"code":"028-1234567-1234567","date":"12. März 2025",
                "items":[{"title":"USB-Kabel","qty":2},{"title":"Buch"}],
                "rows":[{"label":"Zwischensumme:","value":"40,00 €"},
                        {"label":"Gesamtsumme:","value":"45,98 €","bold":true},
                        {"label":"Erstattung gesamt","value":"10,00 €"}]}"#,
        );
        let b = bookings(&[o]);
        assert_eq!(b.len(), 2);
        assert_eq!((b[0].cents, b[0].date.as_str()), (-4598, "2025-03-12"));
        assert_eq!(b[0].id, "amazon:028-1234567-1234567");
        assert!(b[0].purpose.contains("2× USB-Kabel; Buch"));
        assert_eq!(b[1].cents, 1000);
    }

    #[test]
    fn cancelled_or_undated_orders_are_skipped() {
        let c = order(
            r#"{"code":"1","date":"1. Mai 2025","cancelled":true,"rows":[{"label":"Gesamtsumme","value":"9,99 €"}]}"#,
        );
        let u =
            order(r#"{"code":"2","date":"","rows":[{"label":"Gesamtsumme","value":"9,99 €"}]}"#);
        assert!(bookings(&[c, u]).is_empty());
    }

    #[test]
    fn digital_order_total_ignores_pre_tax_row() {
        let o = order(
            r#"{"code":"D01-1","date":"9. November 2026","rows":[{"label":"Artikel-Zwischensumme:","value":"9,30 €"},{"label":"Gesamtbetrag vor Steuern:","value":"8,40 €"},{"label":"MwSt:","value":"1,59 €"},{"label":"Gesamtbetrag für diese Bestellung:","value":"9,99 €"}]}"#,
        );
        assert_eq!(bookings(&[o])[0].cents, -999);
    }

    #[test]
    fn zero_euro_order_is_kept_as_zero_booking() {
        let o = order(
            r#"{"code":"D01-2","date":"3. November 2026","items":[{"title":"Hörbuch"}],"rows":[{"label":"Artikel-Zwischensumme:","value":"0,00 €"},{"label":"Gesamtbetrag für diese Bestellung:","value":"0,00 €"}]}"#,
        );
        let b = bookings(&[o]);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].cents, 0);
        assert!(b[0].purpose.contains("Hörbuch"));
    }

    /// Order summary of amazon.de with a gift card row, as `bookings` cents.
    fn summary_cents(rows: &[(&str, &str)]) -> Vec<i64> {
        let rows = rows
            .iter()
            .map(|&(label, value)| Row {
                label: label.into(),
                value: value.into(),
                bold: false,
            })
            .collect();
        let o = Order {
            code: "302-1".into(),
            date: "1. Mai 2025".into(),
            rows,
            ..Default::default()
        };
        bookings(&[o]).iter().map(|b| b.cents).collect()
    }

    #[test]
    fn order_paid_with_gift_card_balance_keeps_its_value() {
        let full = [
            ("Zwischensumme:", "40,00 €"),
            ("Verpackung & Versand:", "0,00 €"),
            ("Gesamt vor USt.:", "40,00 €"),
            ("Geschätzte USt.:", "7,60 €"),
            ("Summe:", "47,60 €"),
            ("Geschenkgutschein(e):", "-47,60 €"),
            ("Gesamtsumme:", "0,00 €"),
        ];
        assert_eq!(summary_cents(&full), [-4760]);
        // the rest was paid by card; the page may use a real minus sign
        let part = [
            ("Summe:", "47,60 €"),
            ("Geschenkgutschein(e):", "\u{2212}20,00 €"),
            ("Gesamtsumme:", "27,60 €"),
        ];
        assert_eq!(summary_cents(&part), [-4760]);
        let english = [("Gift Card Amount:", "-€20.00"), ("Grand Total:", "€27.60")];
        assert_eq!(summary_cents(&english), [-4760]);
    }

    #[test]
    fn return_of_an_order_paid_with_gift_card_balance_nets_out() {
        let order = |refund| {
            summary_cents(&[
                ("Summe:", "47,60 €"),
                ("Geschenkgutschein(e):", "-47,60 €"),
                ("Gesamtsumme:", "0,00 €"),
                ("Summe der Erstattung", refund),
            ])
        };
        assert_eq!(order("47,60 €"), [-4760, 4760]);
        assert_eq!(order("10,00 €"), [-4760, 1000]);
    }

    #[test]
    fn discounts_and_unclear_rows_do_not_raise_the_total() {
        for label in [
            "Aktionsgutschein:",
            "Gutschein eingelöst:",
            "Rabatt:",
            "Geschenkverpackung:",
            "Gift Wrap:",
            "Promotion Applied:",
        ] {
            let rows = [(label, "-5,00 €"), ("Gesamtsumme:", "0,00 €")];
            assert_eq!(summary_cents(&rows), [0], "{label}");
        }
        // a gift card that was bought, not redeemed
        let bought = [
            ("Geschenkgutschein:", "25,00 €"),
            ("Gesamtsumme:", "25,00 €"),
        ];
        assert_eq!(summary_cents(&bought), [-2500]);
        // "Summe" contradicts the sum: the total stays as Amazon shows it
        let odd = [
            ("Summe:", "30,00 €"),
            ("Geschenkgutschein(e):", "-20,00 €"),
            ("Gesamtsumme:", "5,00 €"),
        ];
        assert_eq!(summary_cents(&odd), [-500]);
        // digital orders: unknown whether this total is before the deduction
        let digital = [
            ("Geschenkgutschein:", "-9,99 €"),
            ("Gesamtbetrag für diese Bestellung:", "9,99 €"),
        ];
        assert_eq!(summary_cents(&digital), [-999]);
    }

    #[test]
    fn reimport_corrects_a_stored_zero_total_paid_with_gift_card_balance() {
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-gift");
        // stored by a version that only saw the grand total
        let old = r#"{"orders":[{"code":"302-1","date":"1. Mai 2025","rows":[
            {"label":"Gesamtsumme:","value":"0,00 €"}]}]}"#;
        Arc::clone(&v)
            .import_amazon_orders(conn, old.into())
            .unwrap();
        let amount_and_balance = || -> (i64, i64) {
            v.db()
                .unwrap()
                .query_row(
                    "SELECT t.amount_cents, a.balance_cents FROM transactions t
                       JOIN accounts a ON a.id = t.account_id",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap()
        };
        assert_eq!(amount_and_balance(), (0, 0));
        let json = r#"{"orders":[{"code":"302-1","date":"1. Mai 2025","rows":[
            {"label":"Summe:","value":"47,60 €"},
            {"label":"Geschenkgutschein(e):","value":"-47,60 €"},
            {"label":"Gesamtsumme:","value":"0,00 €"}]}]}"#;
        for _ in 0..2 {
            Arc::clone(&v)
                .import_amazon_orders(conn, json.into())
                .unwrap();
            assert_eq!(amount_and_balance(), (-4760, -4760));
        }
    }

    #[test]
    fn falls_back_to_last_bold_row() {
        let o = order(
            r#"{"code":"3","date":"1. Mai 2025","rows":[{"label":"Summe","value":"7,00 €"},{"label":"Endbetrag","value":"8,50 €","bold":true}]}"#,
        );
        assert_eq!(bookings(&[o])[0].cents, -850);
    }

    #[test]
    fn item_refs_follow_the_purpose_items() {
        let o = order(
            r#"{"code":"302-1","date":"1. Mai 2025","items":[
                {"title":"USB-Kabel","qty":2,"asin":"B08XYZ1234"},
                {"title":"  "},
                {"title":"Buch"},
                {"title":"Stuhl","asin":"nicht gültig"},
                {"title":"Lampe","asin":"3453146883"}],
              "rows":[{"label":"Gesamtsumme","value":"9,00 €","bold":true}]}"#,
        );
        let b = &bookings(&[o])[0];
        // one entry per purpose item (the blank title is skipped), "" = unknown
        assert_eq!(
            b.purpose,
            "2× USB-Kabel; Buch; Stuhl; Lampe – Bestellung 302-1"
        );
        assert_eq!(b.item_refs, "B08XYZ1234,,,3453146883");
        // the purpose stays free of product ids
        assert!(!b.purpose.contains("B08XYZ1234"));
        // no ASIN at all: nothing stored
        let none = order(
            r#"{"code":"302-2","date":"1. Mai 2025","items":[{"title":"Buch"}],
                "rows":[{"label":"Gesamtsumme","value":"9,00 €","bold":true}]}"#,
        );
        assert_eq!(bookings(&[none])[0].item_refs, "");
        assert!(is_asin("B0ABCDEFGH") && !is_asin("b0abcdefgh") && !is_asin("B0ABC"));
    }

    #[test]
    fn reimport_stores_item_refs_on_the_booking() {
        let p_dir = crate::test_support::TempDir::new("girocrab-amazon-asin");
        let p = p_dir.join("v.db");
        let v = Vault::open(p.to_string_lossy().to_string(), vec![8u8; 32]).unwrap();
        let conn = v
            .add_bank_connection(
                ConnectorKind::AmazonOrders,
                "Amazon Bestellungen".into(),
                String::new(),
            )
            .unwrap();
        let rows = r#""rows":[{"label":"Grand Total:","value":"€12.00","bold":true}]"#;
        let refs = |v: &Arc<Vault>| -> Vec<String> {
            v.list_transactions(Default::default())
                .unwrap()
                .transactions
                .into_iter()
                .map(|t| t.item_refs)
                .collect()
        };
        // imported before product ids were captured
        let old = format!(
            r#"{{"orders":[{{"code":"302-1","date":"February 14, 2026","items":[{{"title":"Kabel"}}],{rows}}}]}}"#
        );
        Arc::clone(&v).import_amazon_orders(conn, old).unwrap();
        assert_eq!(refs(&v), vec![String::new()]);
        let new = format!(
            r#"{{"orders":[{{"code":"302-1","date":"February 14, 2026","items":[{{"title":"Kabel","asin":"B08XYZ1234"}}],{rows}}}]}}"#
        );
        Arc::clone(&v)
            .import_amazon_orders(conn, new.clone())
            .unwrap();
        assert_eq!(refs(&v), vec!["B08XYZ1234".to_string()]);
        // a later import never replaces a stored value
        let other = new.replace("B08XYZ1234", "B0OTHER123");
        Arc::clone(&v).import_amazon_orders(conn, other).unwrap();
        assert_eq!(refs(&v), vec!["B08XYZ1234".to_string()]);
        // every import is in the Abrufprotokoll, a failed one too (#3740)
        assert!(
            Arc::clone(&v)
                .import_amazon_orders(conn, "no JSON".into())
                .is_err()
        );
        let log = v.list_sync_log(Default::default()).unwrap();
        assert_eq!(log.len(), 4);
        assert_eq!(log[0].outcome, crate::sync_log::SyncLogOutcome::Error);
        assert_eq!((log[3].connection_id, log[3].imported), (Some(conn), 1));
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn reimport_corrects_wrong_stored_total() {
        let p_dir = crate::test_support::TempDir::new("girocrab-amazon");
        let p = p_dir.join("v.db");
        let v = Vault::open(p.to_string_lossy().to_string(), vec![7u8; 32]).unwrap();
        let conn = v
            .add_bank_connection(
                ConnectorKind::AmazonOrders,
                "Amazon Bestellungen".into(),
                String::new(),
            )
            .unwrap();
        let acc = format!("amazon-orders-{conn}");
        let wrong = vec![Booking {
            id: "amazon:302-1".into(),
            date: "2026-02-14".into(),
            cents: -132,
            purpose: "iPhone".into(),
            text: "Amazon-Bestellung",
            item_refs: String::new(),
        }];
        store_fetch(
            &v,
            ConnectorKind::AmazonOrders,
            conn,
            to_fetch(conn, "Amazon", wrong),
        )
        .unwrap();
        let json = r#"{"orders":[{"code":"302-1","date":"February 14, 2026","items":[{"title":"iPhone"}],
            "rows":[{"label":"Grand Total:","value":"€1,329.00","bold":true}]}]}"#;
        Arc::clone(&v)
            .import_amazon_orders(conn, json.into())
            .unwrap();
        let db = v.db().unwrap();
        let (amount, balance): (i64, i64) = db
            .query_row(
                "SELECT t.amount_cents, a.balance_cents FROM transactions t JOIN accounts a ON a.id = t.account_id
                 WHERE a.external_ref = ?1",
                [acc],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((amount, balance), (-132900, -132900));
        drop(db);
        let _ = std::fs::remove_file(p);
    }

    fn amazon_vault(tag: &str) -> (crate::test_support::TempDir, Arc<Vault>, i64) {
        let dir = crate::test_support::TempDir::new(tag);
        let v = Vault::open(
            dir.join("v.db").to_string_lossy().to_string(),
            vec![6u8; 32],
        )
        .unwrap();
        let conn = v
            .add_bank_connection(ConnectorKind::AmazonOrders, "Amazon".into(), String::new())
            .unwrap();
        (dir, v, conn)
    }

    fn stored(v: &Vault, conn: i64, bookings: &[(&str, &str)]) {
        let b = bookings
            .iter()
            .map(|(id, date)| Booking {
                id: (*id).into(),
                date: (*date).into(),
                cents: -100,
                purpose: "x".into(),
                text: "Amazon-Bestellung",
                item_refs: String::new(),
            })
            .collect();
        store_fetch(
            v,
            ConnectorKind::AmazonOrders,
            conn,
            to_fetch(conn, "Amazon", b),
        )
        .unwrap();
    }

    /// #1035: known orders before the cutoff are not read again; younger ones
    /// are, because refunds and cancellations show up later.
    #[test]
    fn known_orders_before_the_cutoff_are_skipped() {
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-known");
        stored(
            &v,
            conn,
            &[
                ("amazon:302-old", "2026-05-01"),
                ("amazon:302-new", "2026-11-01"),
                ("amazon-refund:302-old:0:500", "2026-05-01"),
            ],
        );
        let (_dir2, other, other_conn) = amazon_vault("girocrab-amazon-known-other");
        stored(
            &other,
            other_conn,
            &[("amazon:302-elsewhere", "2026-01-01")],
        );
        let db = v.db().unwrap();
        assert_eq!(
            known_orders_before(&db, conn, "2026-08-23").unwrap(),
            vec!["302-old".to_string()]
        );
        assert!(
            known_orders_before(&db, conn + 1, "2026-08-23")
                .unwrap()
                .is_empty()
        );
    }

    /// "Immer": every order is read again, as before.
    #[test]
    fn reread_always_skips_nothing() {
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-always");
        stored(&v, conn, &[("amazon:302-old", "2015-05-01")]);
        assert!(
            Arc::clone(&v)
                .amazon_orders_to_skip(conn, 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            Arc::clone(&v).amazon_orders_to_skip(conn, 90).unwrap(),
            vec!["302-old".to_string()]
        );
    }

    /// Every order found was skipped: the fetch ends normally with 0 new bookings.
    #[test]
    fn import_without_orders_is_a_normal_result() {
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-none");
        let s = Arc::clone(&v)
            .import_amazon_orders(conn, r#"{"orders":[]}"#.into())
            .unwrap();
        assert_eq!(s.transactions_imported, 0);
        // a capture whose orders cannot be read is still an error
        assert!(
            Arc::clone(&v)
                .import_amazon_orders(conn, r#"{"orders":[{"code":"","date":"bald"}]}"#.into())
                .is_err()
        );
    }

    /// An account as another app's import leaves it: one booking per item plus
    /// an offsetting one, the order code as the counterparty.
    fn imported_account(v: &Vault, name: &str, rows: &[(&str, &str, i64)]) -> i64 {
        let db = v.db().unwrap();
        let (group, symbol, order) = crate::connectors::group_for(AccountKind::Order);
        let group = Vault::ensure_group(&db, group, symbol, order).unwrap();
        db.execute(
            "INSERT INTO accounts(group_id, external_ref, name, bank_name, iban, currency, kind, sf_symbol, balance_date)
             VALUES (?2, 'moneymoney-db:' || ?1, ?1, 'Amazon', '', 'EUR', 'order', 'shippingbox', '')",
            rusqlite::params![name, group],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        for (i, (counterparty, date, cents)) in rows.iter().enumerate() {
            db.execute(
                "INSERT INTO transactions(account_id, external_id, booking_date, value_date, amount_cents, currency, counterparty, purpose)
                 VALUES (?1, 'mm:' || ?2, ?3, ?3, ?4, 'EUR', ?5, 'Artikel')",
                rusqlite::params![id, i as i64, date, cents, counterparty],
            )
            .unwrap();
        }
        id
    }

    fn capture(orders: &[(&str, &str, &str)]) -> String {
        let orders: Vec<String> = orders
            .iter()
            .map(|(code, total, refund)| {
                let refund = if refund.is_empty() {
                    String::new()
                } else {
                    format!(r#",{{"label":"Erstattung","value":"{refund}"}}"#)
                };
                format!(
                    r#"{{"code":"{code}","date":"12. März 2026","items":[{{"title":"Kabel"}}],
                        "rows":[{{"label":"Gesamtsumme","value":"{total}","bold":true}}{refund}]}}"#
                )
            })
            .collect();
        format!(r#"{{"orders":[{}]}}"#, orders.join(","))
    }

    fn rows_per_account(v: &Vault) -> Vec<(i64, i64)> {
        let db = v.db().unwrap();
        db.prepare(
            "SELECT a.id, COUNT(t.id) FROM accounts a LEFT JOIN transactions t ON t.account_id = a.id
              GROUP BY a.id ORDER BY a.id",
        )
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    const OLD: &str = "302-1111111-1111111";
    const NEW: &str = "302-2222222-2222222";

    #[test]
    fn first_fetch_continues_the_imported_order_account() {
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-adopt");
        let imported = imported_account(
            &v,
            "Meine Bestellungen",
            &[
                (OLD, "2026-03-12", -1000),
                (OLD, "2026-03-12", -500),
                (OLD, "2026-03-12", 1500),
            ],
        );
        // a bank account that only mentions the order stays as it is
        let bank = imported_account(
            &v,
            "Girokonto",
            &[
                (OLD, "2026-03-13", -1500),
                ("Miete", "2026-03-01", -100),
                ("Strom", "2026-03-02", -100),
            ],
        );
        let json = capture(&[(OLD, "15,00 €", ""), (NEW, "20,00 €", "")]);
        // the new order and its offsetting entry
        for new in [2, 0] {
            let s = Arc::clone(&v)
                .import_amazon_orders(conn, json.clone())
                .unwrap();
            assert_eq!(s.transactions_imported, new);
            assert_eq!(rows_per_account(&v), vec![(imported, 5), (bank, 3)]);
        }
        let name: String = v
            .db()
            .unwrap()
            .query_row("SELECT name FROM accounts WHERE id = ?1", [imported], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(name, "Meine Bestellungen");
        // its old orders are not read again either
        let skip = Arc::clone(&v).amazon_orders_to_skip(conn, 1).unwrap();
        assert!(skip.contains(&OLD.to_string()) && skip.contains(&NEW.to_string()));
    }

    #[test]
    fn new_refund_of_an_imported_order_is_booked_once() {
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-adopt-refund");
        let imported = imported_account(
            &v,
            "Amazon",
            &[(OLD, "2026-03-12", -1500), (OLD, "2026-03-12", 1500)],
        );
        for _ in 0..2 {
            Arc::clone(&v)
                .import_amazon_orders(conn, capture(&[(OLD, "15,00 €", "5,00 €")]))
                .unwrap();
            assert_eq!(rows_per_account(&v), vec![(imported, 4)]);
        }
    }

    #[test]
    fn imported_account_is_not_taken_over_without_a_clear_match() {
        // orders of another Amazon login
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-adopt-other");
        let other = imported_account(&v, "Partner", &[(OLD, "2026-03-12", -1500)]);
        Arc::clone(&v)
            .import_amazon_orders(conn, capture(&[(NEW, "20,00 €", "")]))
            .unwrap();
        assert_eq!(rows_per_account(&v)[0], (other, 1));
        assert_eq!(rows_per_account(&v).len(), 2);
        // two accounts with the same order
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-adopt-two");
        imported_account(&v, "A", &[(OLD, "2026-03-12", -1500)]);
        imported_account(&v, "B", &[(OLD, "2026-03-12", -1500)]);
        Arc::clone(&v)
            .import_amazon_orders(conn, capture(&[(OLD, "15,00 €", "")]))
            .unwrap();
        assert_eq!(rows_per_account(&v).len(), 3);
    }

    /// New orders keep the imported account's form: a booking per item, the
    /// rest (shipping, discounts) and an offsetting entry filed like the others.
    #[test]
    fn continued_account_gets_one_booking_per_item() {
        let (_dir, v, conn) = amazon_vault("girocrab-amazon-items");
        let account = imported_account(
            &v,
            "Amazon",
            &[(OLD, "2026-03-12", -1500), (OLD, "2026-03-12", 1500)],
        );
        let category: i64 = {
            let db = v.db().unwrap();
            db.execute("INSERT INTO categories(name) VALUES ('Amazon')", [])
                .unwrap();
            let category = db.last_insert_rowid();
            db.execute(
                "UPDATE transactions SET purpose = 'Amazon contra ' || counterparty, category_id = ?1,
                        category_source = 'manual' WHERE amount_cents > 0",
                [category],
            )
            .unwrap();
            category
        };
        let order = |price: &str| {
            format!(
                r#"{{"orders":[{{"code":"{OLD}","date":"12. März 2026","rows":[{{"label":"Gesamtsumme","value":"15,00 €"}}]}},
                {{"code":"{NEW}","date":"14. März 2026",
                "items":[{{"title":"Kabel","price":"5,00 €","qty":2,"asin":"B08XYZ1234"}},{{"title":"Lampe","price":"{price}"}}],
                "rows":[{{"label":"Gesamtsumme","value":"22,99 €","bold":true}}]}}]}}"#
            )
        };
        let new_rows = || -> Vec<(i64, String, Option<i64>)> {
            let db = v.db().unwrap();
            db.prepare(
                "SELECT amount_cents, purpose, category_id FROM transactions
                  WHERE account_id = ?1 AND booking_date = '2026-03-14' ORDER BY id",
            )
            .unwrap()
            .query_map([account], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        for _ in 0..2 {
            Arc::clone(&v)
                .import_amazon_orders(conn, order("9,00 €"))
                .unwrap();
            let rows = new_rows();
            let amounts: Vec<i64> = rows.iter().map(|r| r.0).collect();
            assert_eq!(amounts, vec![-1000, -900, -399, 2299]);
            assert_eq!(rows[0].1, format!("2× Kabel – Bestellung {NEW}"));
            assert_eq!(rows[1].1, format!("Lampe – Bestellung {NEW}"));
            assert_eq!(rows[3].1, format!("Amazon contra {NEW}"));
            assert_eq!(rows[3].2, Some(category));
        }
        let balance: i64 = v
            .db()
            .unwrap()
            .query_row(
                "SELECT balance_cents FROM accounts WHERE id = ?1",
                [account],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(balance, 0);
    }

    /// A price the page does not show: the order stays one booking, still offset.
    #[test]
    fn order_without_every_price_stays_one_booking() {
        let order = |price: &str| Order {
            code: NEW.into(),
            date: "14. März 2026".into(),
            items: vec![
                Item {
                    title: "Kabel".into(),
                    price: "5,00 €".into(),
                    ..Default::default()
                },
                Item {
                    title: "Lampe".into(),
                    price: price.into(),
                    ..Default::default()
                },
            ],
            rows: vec![Row {
                label: "Gesamtsumme".into(),
                value: "14,00 €".into(),
                bold: true,
            }],
            cancelled: false,
        };
        let cents = |price: &str| -> Vec<i64> {
            let orders = [order(price)];
            itemised(&orders, bookings(&orders))
                .iter()
                .map(|b| b.cents)
                .collect()
        };
        assert_eq!(cents(""), vec![-1400, 1400]);
        assert_eq!(cents("9,00 €"), vec![-500, -900, 1400]);
    }
}
