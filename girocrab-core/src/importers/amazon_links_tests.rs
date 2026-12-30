use std::sync::Arc;

use rusqlite::params;

use super::*;
use crate::models::AccountKind;
use crate::test_support::TempDir;

const A: &str = "302-1111111-1111111";
const B: &str = "302-2222222-2222222";

struct Fx {
    _d: TempDir,
    v: Arc<Vault>,
    conn: i64,
    giro: i64,
    orders: i64,
    transfer: i64,
    sport: i64,
    home: i64,
}

/// A bank account and an order account imported from another app: one booking per item, an
/// offset per order, the charges filed as a transfer.
fn fx() -> Fx {
    let d = TempDir::new("amazon-links");
    let v = Vault::open(d.join("v.db").to_string_lossy().into(), vec![7u8; 32]).unwrap();
    let (conn, giro, orders, transfer, sport, home);
    {
        let db = v.db().unwrap();
        db.execute(
            "INSERT INTO bank_connections(connector, display_name) VALUES ('amazon-orders', 'Amazon')",
            [],
        )
        .unwrap();
        conn = db.last_insert_rowid();
        let account = |name: &str, kind: AccountKind, external: &str, connection: Option<i64>| {
            let (group, symbol, order) = crate::connectors::group_for(kind);
            let group = Vault::ensure_group(&db, group, symbol, order).unwrap();
            db.execute(
                "INSERT INTO accounts(connection_id, group_id, external_ref, name, kind, currency)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'EUR')",
                params![connection, group, external, name, kind.as_str()],
            )
            .unwrap();
            db.last_insert_rowid()
        };
        giro = account("Giro", AccountKind::Checking, "giro", None);
        orders = account(
            "Meine Bestellungen",
            AccountKind::Order,
            &format!("amazon-orders-{conn}"),
            Some(conn),
        );
        let category = |name: &str, role: &str| {
            db.execute(
                "INSERT INTO categories(name, role, uuid) VALUES (?1, ?2, 'uuid-' || ?1)",
                params![name, role],
            )
            .unwrap();
            db.last_insert_rowid()
        };
        transfer = category("Umbuchung", "neutral");
        sport = category("Sport", "consumption");
        home = category("Haushalt", "consumption");
    }
    Fx {
        _d: d,
        v,
        conn,
        giro,
        orders,
        transfer,
        sport,
        home,
    }
}

impl Fx {
    fn add(
        &self,
        account: i64,
        date: &str,
        cents: i64,
        name: &str,
        purpose: &str,
        cat: Option<i64>,
    ) -> i64 {
        let db = self.v.db().unwrap();
        db.execute(
            "INSERT INTO transactions(account_id, external_id, booking_date, value_date, amount_cents,
                                      counterparty, purpose, category_id, category_source)
             VALUES (?1, 'x' || (SELECT COUNT(*) FROM transactions), ?2, ?2, ?3, ?4, ?5, ?6,
                     CASE WHEN ?6 IS NULL THEN 'none' ELSE 'manual' END)",
            params![account, date, cents, name, purpose, cat],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    fn charge(&self, date: &str, cents: i64) -> i64 {
        self.add(self.giro, date, cents, "Amazon", "", Some(self.transfer))
    }

    /// An imported order: its items and the offset.
    fn order(&self, code: &str, date: &str, items: &[(&str, i64, i64)]) -> Vec<i64> {
        let ids = items
            .iter()
            .map(|(title, cents, cat)| self.add(self.orders, date, *cents, code, title, Some(*cat)))
            .collect();
        let total: i64 = items.iter().map(|i| i.1).sum();
        let contra = format!("Amazon contra {code}");
        self.add(
            self.orders,
            date,
            -total,
            code,
            &contra,
            Some(self.transfer),
        );
        ids
    }

    fn paid(&self, date: &str, amount: &str, orders: &[&str]) {
        let payment = Payment {
            date: date.into(),
            amount: amount.into(),
            orders: orders.iter().map(|o| o.to_string()).collect(),
            method: "Visa".into(),
        };
        remember(&self.v.db().unwrap(), &[], &[], &[payment]).unwrap();
    }

    fn cat(&self, id: i64) -> Option<i64> {
        let db = self.v.db().unwrap();
        db.query_row(
            "SELECT category_id FROM transactions WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn note(&self, id: i64) -> String {
        let db = self.v.db().unwrap();
        db.query_row("SELECT note FROM transactions WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
    }

    fn parts(&self, id: i64) -> Vec<(Option<i64>, i64, String)> {
        let parts = self.v.list_transaction_splits(id).unwrap();
        parts
            .into_iter()
            .map(|p| (p.category_id, p.amount_cents, p.note))
            .collect()
    }

    /// The totals leave the order account out: the charge has to count.
    fn by_charge(&self) {
        self.count_orders(false);
    }

    fn count_orders(&self, on: bool) {
        let db = self.v.db().unwrap();
        db.execute(
            "UPDATE accounts SET include_in_total = ?1 WHERE id = ?2",
            params![on, self.orders],
        )
        .unwrap();
    }

    /// What the fetch does with links made while the charge counted. No sum changes.
    fn turn(&self) {
        let before = self.sums();
        self.count_orders(true);
        self.fetch();
        assert_eq!(self.sums(), before);
        self.fetch();
        assert_eq!(self.sums(), before);
    }

    fn fetch(&self) {
        let db = self.v.db().unwrap();
        let mut state = load(&db).unwrap();
        state.auto = true;
        store(&db, &state).unwrap();
        after_fetch(&db).unwrap();
    }

    /// Everything per category, the way the category list adds it up.
    fn sums(&self) -> Vec<i64> {
        let list = self.v.list_categories(None, None).unwrap();
        list.iter().map(|c| c.total_cents).collect()
    }
}

#[test]
fn a_charge_takes_the_items_of_its_order_and_no_sum_changes() {
    let f = fx();
    f.by_charge();
    let items = f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1788, f.sport), ("Lampe", -1565, f.home)],
    );
    let charge = f.charge("2026-06-08", -3353);
    let before = f.sums();
    let plan = f.v.amazon_link_plan().unwrap();
    assert_eq!((plan.matches.len(), plan.open.len()), (1, 0));
    // the plan alone changes nothing
    assert_eq!(f.cat(charge), Some(f.transfer));
    assert_eq!(f.v.apply_amazon_links(vec![charge]).unwrap(), 1);
    assert_eq!(
        f.parts(charge),
        vec![
            (Some(f.sport), -1788, "Kabel".to_string()),
            (Some(f.home), -1565, "Lampe".to_string())
        ]
    );
    assert_eq!(f.note(charge), format!("Kabel; Lampe – Bestellung {A}"));
    for &item in &items {
        assert_eq!(f.cat(item), Some(f.transfer));
    }
    assert_eq!(f.sums(), before);
    // once only
    assert_eq!(f.v.apply_amazon_links(vec![charge]).unwrap(), 0);
    assert_eq!(
        f.v.amazon_link_plan().unwrap().linked[0].orders,
        vec![A.to_string()]
    );
    f.turn();
    assert!(f.parts(charge).is_empty());
    assert_eq!(f.cat(charge), Some(f.transfer));
    assert_eq!(
        [f.cat(items[0]), f.cat(items[1])],
        [Some(f.sport), Some(f.home)]
    );
}

#[test]
fn unlinking_gives_back_what_was_there() {
    let f = fx();
    let items = f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), ("Lampe", -500, f.home)],
    );
    let charge = f.charge("2026-06-09", -1500);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    f.v.unlink_amazon_charge(charge).unwrap();
    assert_eq!(f.cat(charge), Some(f.transfer));
    assert!(f.parts(charge).is_empty() && f.note(charge).is_empty());
    assert_eq!(
        [f.cat(items[0]), f.cat(items[1])],
        [Some(f.sport), Some(f.home)]
    );
    // a fetch does not link it again
    after_fetch(&f.v.db().unwrap()).unwrap();
    assert_eq!(f.cat(charge), Some(f.transfer));
}

#[test]
fn equal_amounts_stay_open_until_the_payment_history_settles_them() {
    let f = fx();
    f.by_charge();
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    f.order(B, "2026-06-09", &[("Lampe", -1000, f.home)]);
    let (one, two) = (f.charge("2026-06-09", -1000), f.charge("2026-06-20", -1000));
    let plan = f.v.amazon_link_plan().unwrap();
    assert_eq!((plan.matches.len(), plan.open.len()), (0, 2));
    assert_eq!(plan.open[0].choices.len(), 2);
    f.paid("20. Juni 2026", "-10,00 €", &[A]);
    f.paid("9. Juni 2026", "-10,00 €", &[B]);
    assert_eq!(f.v.apply_amazon_links(vec![one, two]).unwrap(), 2);
    assert_eq!([f.cat(one), f.cat(two)], [Some(f.home), Some(f.sport)]);
    f.turn();
}

#[test]
fn an_order_in_two_shipments_is_two_charges() {
    let f = fx();
    f.by_charge();
    f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), ("Lampe", -700, f.home)],
    );
    let (one, two) = (f.charge("2026-06-09", -1000), f.charge("2026-06-15", -700));
    // the total matches neither charge
    assert!(f.v.amazon_link_plan().unwrap().matches.is_empty());
    f.paid("09.06.2026", "-10,00 €", &[A]);
    f.paid("15.06.2026", "\u{2212}7,00 €", &[A]);
    assert_eq!(f.v.apply_amazon_links(vec![one, two]).unwrap(), 2);
    assert_eq!([f.cat(one), f.cat(two)], [Some(f.sport), Some(f.home)]);
    f.turn();
}

/// The items' own categories are kept for the second charge of an order whose first charge
/// covers a share of every item.
#[test]
fn a_share_of_an_order_keeps_every_category() {
    let f = fx();
    f.by_charge();
    f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), ("Lampe", -3000, f.home)],
    );
    let (one, two) = (f.charge("2026-06-09", -2000), f.charge("2026-06-15", -1999));
    f.paid("09.06.2026", "-20,00 €", &[A]);
    f.paid("15.06.2026", "-19,99 €", &[A]);
    assert_eq!(f.v.apply_amazon_links(vec![one]).unwrap(), 1);
    assert_eq!(f.v.apply_amazon_links(vec![two]).unwrap(), 1);
    let amounts = |id| f.parts(id).iter().map(|p| (p.0, p.1)).collect::<Vec<_>>();
    assert_eq!(
        amounts(one),
        vec![(Some(f.sport), -500), (Some(f.home), -1500)]
    );
    assert_eq!(
        amounts(two),
        vec![(Some(f.sport), -499), (Some(f.home), -1500)]
    );
}

#[test]
fn a_refund_gets_the_category_of_its_item() {
    let f = fx();
    f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), ("Lampe", -700, f.home)],
    );
    let refund = f.add(f.giro, "2026-07-20", 700, "Amazon", "", None);
    f.paid("20.07.2026", "+7,00 €", &[A]);
    assert_eq!(f.v.apply_amazon_links(vec![refund]).unwrap(), 1);
    assert_eq!(f.cat(refund), Some(f.home));
    assert!(f.note(refund).starts_with("Erstattung: Lampe"));
}

#[test]
fn a_category_or_split_the_user_chose_stays() {
    let f = fx();
    f.by_charge();
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    let charge = f.add(
        f.giro,
        "2026-06-08",
        -1000,
        "AMZN Mktp DE",
        "",
        Some(f.home),
    );
    let other = f.add(f.giro, "2026-06-08", -1000, "Kino", "", Some(f.home));
    assert_eq!(f.v.apply_amazon_links(vec![charge, other]).unwrap(), 1);
    assert_eq!(f.cat(charge), Some(f.home));
    assert!(f.note(other).is_empty());
    // the card's own settlement is no order
    let card = f.add(f.giro, "2026-06-25", -8400, "Zinia / Amazon Visa", "", None);
    // nor is the offset in an imported account no login continues
    let contra = f.add(
        f.giro,
        "2026-06-25",
        100,
        B,
        &format!("Amazon contra {B}"),
        None,
    );
    let plan = f.v.amazon_link_plan().unwrap();
    assert!(
        plan.open
            .iter()
            .all(|o| o.booking_id != card && o.booking_id != contra)
    );
}

#[test]
fn an_open_charge_takes_the_order_the_user_picks() {
    let f = fx();
    f.by_charge();
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    // 2 € came from a balance
    let charge = f.charge("2026-06-10", -800);
    let plan = f.v.amazon_link_plan().unwrap();
    assert_eq!(plan.open[0].choices[0].orders, vec![A.to_string()]);
    f.v.link_amazon_charge(charge, vec![A.into()]).unwrap();
    assert_eq!(f.cat(charge), Some(f.sport));
    assert!(f.v.link_amazon_charge(charge, vec![A.into()]).is_err());
    assert!(f.v.amazon_link_plan().unwrap().open.is_empty());
}

/// An order this app fetched is one booking; the prices of the page split its charge. After the
/// first confirmation a fetch links on its own.
#[test]
fn a_fetched_order_is_linked_by_the_fetch() {
    let f = fx();
    let fetch = |code: &str, day: &str, paid: &str| {
        format!(
            r#"{{"orders":[{{"code":"{code}","date":"{day}",
                "items":[{{"title":"Kabel","price":"5,00 €","qty":2}},{{"title":"Lampe","price":"12,00 €"}}],
                "rows":[{{"label":"Gesamtsumme","value":"20,00 €","bold":true}}]}}],
              "payments":[{{"date":"{paid}","amount":"-20,00 €","orders":["{code}"],"method":"Visa"}},
                          {{"date":"{paid}","amount":"-2,00 €","orders":["{code}"],"method":"Amazon-Geschenkgutschein"}}]}}"#
        )
    };
    let charge = f.charge("2026-06-10", -2000);
    let import = |json: String| Arc::clone(&f.v).import_amazon_orders(f.conn, json).unwrap();
    import(fetch(A, "8. Juni 2026", "9. Juni 2026"));
    assert!(f.parts(charge).is_empty());
    f.v.apply_amazon_links(vec![charge]).unwrap();
    let amounts: Vec<i64> = f.parts(charge).iter().map(|p| p.1).collect();
    // the discount is spread over the items
    assert_eq!(amounts, vec![-909, -1091]);
    let next = f.charge("2026-08-10", -2000);
    import(fetch(B, "8. August 2026", "9. August 2026"));
    assert_eq!(f.parts(next).len(), 2);
}

#[test]
fn shares_add_up() {
    assert_eq!(allocate(-100, &[-1, -1, -1]), vec![-33, -33, -34]);
    assert_eq!(allocate(-5, &[0, 0]).iter().sum::<i64>(), -5);
}

/// The bank shows the authorisation, Amazon the day it collected the money.
#[test]
fn a_charge_may_be_days_older_than_the_payment_entry() {
    let f = fx();
    f.by_charge();
    f.order(A, "2026-12-15", &[("Papier", -1399, f.home)]);
    let charge = f.charge("2026-12-16", -1399);
    f.paid("21. Dezember 2026", "-13,99 €", &[A]);
    assert_eq!(f.v.apply_amazon_links(vec![charge]).unwrap(), 1);
    assert_eq!(f.cat(charge), Some(f.home));
}

/// A discount an import booked as income of its own lowers the price of the items.
#[test]
fn a_discount_is_no_income() {
    let f = fx();
    f.by_charge();
    let title = "SSD EREF: Erika Muster Weg 1 Ort";
    let rows = f.order(
        A,
        "2023-08-04",
        &[
            ("Difference (shipping costs, coupon etc.)", 2798, f.sport),
            (title, -11399, f.home),
        ],
    );
    let charge = f.charge("2023-08-04", -8601);
    let plan = f.v.amazon_link_plan().unwrap();
    assert_eq!(plan.matches[0].parts.len(), 1);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert!(f.parts(charge).is_empty());
    assert_eq!(f.cat(charge), Some(f.home));
    assert_eq!(f.note(charge), format!("SSD – Bestellung {A}"));
    assert_eq!([f.cat(rows[0]), f.cat(rows[1])], [Some(f.transfer); 2]);
    f.turn();
}

#[test]
fn the_plan_shows_the_category_the_charge_ends_up_with() {
    let f = fx();
    f.by_charge();
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    let charge = f.add(f.giro, "2026-06-08", -1000, "Amazon", "", Some(f.home));
    let plan = f.v.amazon_link_plan().unwrap();
    assert_eq!(plan.matches[0].parts[0].category_id, Some(f.home));
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(f.cat(charge), Some(f.home));
    f.turn();
}

/// The iCloud copy (or another device) still has the import under its old key: it is the account
/// the fetch took over, not a second one, in both directions and also after the charges are linked.
#[test]
fn an_older_copy_of_the_import_does_not_come_back_as_a_second_account() {
    older_copy(false);
}

/// The import had put the orders on the login of the shop's card.
#[test]
fn an_older_copy_on_the_card_login_does_not_come_back_either() {
    older_copy(true);
}

fn older_copy(on_card_login: bool) {
    let f = fx();
    f.by_charge();
    let login: Option<i64> = on_card_login.then(|| {
        let db = f.v.db().unwrap();
        db.execute(
            "INSERT INTO bank_connections(connector, display_name, login_name)
             VALUES ('enablebanking:amazonvisa', 'Amazon', 'erika@example.org')",
            [],
        )
        .unwrap();
        db.last_insert_rowid()
    });
    f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), ("Lampe", -500, f.home)],
    );
    f.order(B, "2026-06-20", &[("Papier", -300, f.home)]);
    let charge = f.charge("2026-06-08", -1500);
    // before the first fetch: linked to no login, a kind from the import, a number
    f.v.db()
        .unwrap()
        .execute(
            "UPDATE accounts SET connection_id = ?2, external_ref = 'moneymoney-db:u1',
                    kind = 'payment_service', account_number = 'erika@example.org' WHERE id = ?1",
            params![f.orders, login],
        )
        .unwrap();
    let dir = TempDir::new("amazon-links-old");
    let old = dir.join("old.db").to_string_lossy().to_string();
    f.v.db().unwrap().execute("VACUUM INTO ?1", [&old]).unwrap();
    let live = |v: &Vault| -> (i64, i64) {
        let db = v.db().unwrap();
        let count = |sql: &str| db.query_row(sql, [], |r| r.get(0)).unwrap();
        (
            count("SELECT COUNT(*) FROM accounts WHERE deleted_ms IS NULL"),
            count(
                "SELECT COUNT(*) FROM transactions t JOIN accounts a ON a.id = t.account_id
                  WHERE t.deleted_ms IS NULL AND a.deleted_ms IS NULL",
            ),
        )
    };
    let fetch = format!(
        r#"{{"orders":[{{"code":"{A}","date":"8. Juni 2026","items":[{{"title":"Kabel"}}],
            "rows":[{{"label":"Gesamtsumme","value":"15,00 €"}}]}}]}}"#
    );
    let before = live(&f.v);
    Arc::clone(&f.v)
        .import_amazon_orders(f.conn, fetch)
        .unwrap();
    assert_eq!(live(&f.v), before);
    // what a version without this check left: both accounts, each with its bookings
    {
        let db = f.v.db().unwrap();
        db.execute_batch(&format!(
            "INSERT INTO accounts(connection_id, group_id, external_ref, name, kind, currency, account_number)
                 SELECT {}, group_id, 'moneymoney-db:u1', name, kind, currency, account_number
                   FROM accounts WHERE id = {};
             INSERT INTO transactions(account_id, external_id, booking_date, value_date, amount_cents,
                                      counterparty, purpose, category_id, category_source)
                 SELECT (SELECT MAX(id) FROM accounts), external_id, booking_date, value_date,
                        amount_cents, counterparty, purpose, category_id, category_source
                   FROM transactions WHERE account_id = {};",
            login.map_or("NULL".into(), |l| l.to_string()),
            f.orders,
            f.orders
        ))
        .unwrap();
    }
    assert_eq!(live(&f.v), (before.0 + 1, before.1 * 2 - 1));
    assert_eq!(
        crate::sync_merge::twins::fold_twins(&f.v.db().unwrap()).unwrap(),
        1
    );
    assert_eq!(live(&f.v), before);
    f.v.merge_other_vault(old.clone(), vec![7u8; 32]).unwrap();
    assert_eq!(live(&f.v), before);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    f.v.merge_other_vault(old.clone(), vec![7u8; 32]).unwrap();
    assert_eq!(live(&f.v), before);
    assert_eq!(f.parts(charge).len(), 2);
    let kabel = "SELECT category_id FROM transactions t JOIN accounts a ON a.id = t.account_id
                  WHERE t.purpose = 'Kabel' AND a.deleted_ms IS NULL";
    let neutral: i64 =
        f.v.db()
            .unwrap()
            .query_row(kabel, [], |r| r.get(0))
            .unwrap();
    assert_eq!(neutral, f.transfer);
    // the device that did not fetch
    let other = Vault::open(old, vec![7u8; 32]).unwrap();
    other
        .merge_other_vault(f.v.file_path(), vec![7u8; 32])
        .unwrap();
    assert_eq!(live(&other), before);
}

/// An import can lack an item and have the refund's category on its offset.
#[test]
fn a_refund_takes_the_category_of_its_offset_and_a_missing_item_is_the_rest() {
    let f = fx();
    f.by_charge();
    let import = |cents: i64, purpose: &str, cat: i64| {
        f.add(f.orders, "2025-08-29", cents, A, purpose, Some(cat))
    };
    import(-379, "Reiniger", f.sport);
    import(-3146, "Difference (shipping costs, coupon etc.)", f.home);
    import(4269, &format!("Amazon contra {A}"), f.transfer);
    let refund = import(744, &format!("Refund for order {A}"), f.transfer);
    let offset = import(
        -744,
        &format!("Amazon contra refund for order {A}"),
        f.sport,
    );
    let charge = f.charge("2025-08-29", -4269);
    let back = f.charge("2025-09-03", 744);
    assert_eq!(f.v.apply_amazon_links(vec![charge, back]).unwrap(), 2);
    let parts = f.parts(charge);
    assert_eq!(
        parts.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(),
        vec![
            (Some(f.sport), -379),
            (Some(f.home), -3146),
            (Some(f.sport), -744)
        ]
    );
    assert_eq!(f.cat(back), Some(f.sport));
    assert_eq!([f.cat(refund), f.cat(offset)], [Some(f.transfer); 2]);
    f.v.unlink_amazon_charge(back).unwrap();
    assert_eq!(
        [f.cat(back), f.cat(refund), f.cat(offset)],
        [Some(f.transfer), Some(f.transfer), Some(f.sport)]
    );
}

/// Money back whose category nobody knows stays neutral instead of turning into income.
#[test]
fn a_refund_without_a_known_category_keeps_its_own() {
    let f = fx();
    let row = f.add(
        f.orders,
        "2025-08-29",
        744,
        A,
        "Refund for order",
        Some(f.transfer),
    );
    let back = f.charge("2025-09-03", 744);
    assert_eq!(f.v.apply_amazon_links(vec![back]).unwrap(), 1);
    assert_eq!([f.cat(back), f.cat(row)], [Some(f.transfer); 2]);
    assert!(f.note(back).contains(A));
}

impl Fx {
    /// A fetch that reads the page of `code` and shows these items.
    fn read(&self, code: &str, items: &[(&str, &str)]) {
        let order = Order {
            code: code.into(),
            date: "8. Juni 2026".into(),
            items: items
                .iter()
                .map(|(title, price)| Item {
                    title: title.to_string(),
                    price: price.to_string(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        remember(&self.v.db().unwrap(), &[], &[order], &[]).unwrap();
    }

    /// An import that only has the refund of an order, twice as such imports do.
    fn refund_only(&self, cents: i64) {
        for date in ["2026-06-08", "2026-06-20"] {
            let add = |cents: i64, purpose: String| {
                self.add(self.orders, date, cents, A, &purpose, Some(self.transfer))
            };
            add(cents, format!("Refund for order {A}"));
            add(-cents, format!("Amazon contra refund for order {A}"));
        }
    }

    fn file(&self, id: i64, category: Option<i64>) {
        let db = self.v.db().unwrap();
        crate::vault::bookings::write_manual_category(&db, id, category).unwrap();
    }

    fn skipped(&self) -> Vec<String> {
        Arc::clone(&self.v)
            .amazon_orders_to_skip(self.conn, 1)
            .unwrap()
    }

    /// Both imported long ago: only their items decide whether they are read again.
    fn age(&self) {
        let db = self.v.db().unwrap();
        db.execute(
            "UPDATE transactions SET booking_date = '2020' || substr(booking_date, 5)",
            [],
        )
        .unwrap();
    }
}

#[test]
fn an_imported_order_without_its_items_is_read_once_more() {
    let f = fx();
    f.refund_only(1350);
    f.order(B, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    f.age();
    assert_eq!(f.skipped(), vec![B.to_string()]);
    // Amazon does not show it either: not asked for again
    f.read(A, &[]);
    assert_eq!(f.skipped().len(), 2);
}

/// Charged and paid back, and nobody knows the category: neither side is spending or income.
#[test]
fn a_purchase_that_came_back_in_full_is_neutral_and_gets_its_title_later() {
    let f = fx();
    f.refund_only(1350);
    f.paid("08.06.2026", "-13,50 €", &[A]);
    let charge = f.charge("2026-06-08", -1350);
    let before = f.sums();
    assert_eq!(f.v.apply_amazon_links(vec![charge]).unwrap(), 1);
    assert_eq!(f.cat(charge), Some(f.transfer));
    assert_eq!(f.sums(), before);
    assert_eq!(f.note(charge), format!("Bestellung {A}"));
    f.read(A, &[("Strampler", "13,50 €")]);
    assert_eq!(f.note(charge), format!("Strampler – Bestellung {A}"));
    assert_eq!(f.cat(charge), Some(f.transfer));
}

/// The state an earlier version left: linked, but without a category.
#[test]
fn a_linked_charge_without_a_category_is_filed_by_the_next_fetch() {
    let f = fx();
    f.refund_only(1350);
    f.paid("08.06.2026", "-13,50 €", &[A]);
    let charge = f.charge("2026-06-08", -1350);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    f.file(charge, None);
    f.read(A, &[]);
    assert_eq!(f.cat(charge), Some(f.transfer));
    // a category the user gives it stays
    f.file(charge, Some(f.sport));
    f.read(A, &[("Strampler", "13,50 €")]);
    assert_eq!(f.cat(charge), Some(f.sport));
}

#[test]
fn a_missing_item_replaces_the_amount_without_a_name() {
    let f = fx();
    f.by_charge();
    let rest = "Difference (shipping costs, coupon etc.)";
    f.order(
        A,
        "2026-06-08",
        &[("Halter", -1797, f.sport), (rest, -49650, f.home)],
    );
    let charge = f.charge("2026-06-08", -51447);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    let before = f.sums();
    f.read(A, &[("Halter", "17,97 €"), ("Ladestation", "490,00 €")]);
    let expected = |home: i64| {
        vec![
            (Some(f.sport), -1797, "Halter".to_string()),
            (Some(home), -49000, "Ladestation".to_string()),
            (Some(home), -650, rest.to_string()),
        ]
    };
    assert_eq!(f.parts(charge), expected(f.home));
    assert_eq!(f.sums(), before);
    assert!(f.note(charge).starts_with("Halter; Ladestation"));
    // reading it again changes nothing
    f.read(A, &[("Halter", "17,97 €"), ("Ladestation", "490,00 €")]);
    assert_eq!(f.parts(charge), expected(f.home));
    f.turn();
}

/// Only shipping is missing, or Amazon shows other prices: no item is made up.
#[test]
fn an_amount_that_is_no_item_keeps_its_name() {
    for items in [
        &[("Kabel", "10,00 €")][..],
        &[("Cable", "9,00 €"), ("Lamp", "3,99 €")][..],
    ] {
        let f = fx();
        f.by_charge();
        let rest = "Difference (shipping costs, coupon etc.)";
        f.order(
            A,
            "2026-06-08",
            &[("Kabel", -1000, f.sport), (rest, -399, f.home)],
        );
        let charge = f.charge("2026-06-08", -1399);
        f.v.apply_amazon_links(vec![charge]).unwrap();
        let before = f.parts(charge);
        f.read(A, items);
        assert_eq!(f.parts(charge), before);
    }
}

#[test]
fn a_split_the_user_changed_stays_when_items_arrive() {
    let f = fx();
    f.by_charge();
    let rest = "Difference (shipping costs, coupon etc.)";
    f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), (rest, -4000, f.home)],
    );
    let charge = f.charge("2026-06-08", -5000);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    f.v.set_transaction_splits(charge, vec![]).unwrap();
    f.file(charge, Some(f.sport));
    f.read(
        A,
        &[
            ("Kabel", "10,00 €"),
            ("Lampe", "20,00 €"),
            ("Uhr", "20,00 €"),
        ],
    );
    assert_eq!((f.parts(charge), f.cat(charge)), (vec![], Some(f.sport)));
}

/// Banks name a marketplace seller "AMZ*Seller".
#[test]
fn a_refund_by_a_marketplace_seller_is_found() {
    let f = fx();
    f.refund_only(1350);
    f.paid("20.06.2026", "+13,50 €", &[A]);
    let back = f.add(f.giro, "2026-06-21", 1350, "AMZ*Händler LU", "", None);
    assert_eq!(f.v.apply_amazon_links(vec![back]).unwrap(), 1);
    assert_eq!(f.cat(back), Some(f.transfer));
}

/// A cancelled order read only for its items is a normal fetch and books nothing.
#[test]
fn a_cancelled_order_only_adds_its_title() {
    let f = fx();
    f.refund_only(1350);
    f.paid("08.06.2026", "-13,50 €", &[A]);
    let charge = f.charge("2026-06-08", -1350);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    let json = format!(
        r#"{{"orders":[{{"code":"{A}","date":"8. Juni 2026","cancelled":true,"items":[{{"title":"Strampler"}}]}}]}}"#
    );
    let summary = Arc::clone(&f.v).import_amazon_orders(f.conn, json).unwrap();
    assert_eq!(summary.transactions_imported, 0);
    assert_eq!(f.note(charge), format!("Strampler – Bestellung {A}"));
}

/// A category deleted since the link was made must not stop the fetch, nor come back.
#[test]
fn a_category_deleted_after_linking_does_not_stop_the_fetch() {
    let f = fx();
    f.by_charge();
    let items = f.order(A, "2026-06-08", &[("Kabel", -1000, f.home)]);
    let charge = f.charge("2026-06-08", -1000);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(f.cat(charge), Some(f.home));
    f.v.delete_category(f.home).unwrap();
    f.paid("08.06.2026", "-10,00 €", &[A]);
    assert_eq!(f.cat(charge), None);
    // filed anew by the user: stays
    f.file(charge, Some(f.sport));
    f.paid("08.06.2026", "-10,00 €", &[A]);
    assert_eq!(f.cat(charge), Some(f.sport));
    f.v.unlink_amazon_charge(charge).unwrap();
    assert_eq!(f.cat(items[0]), None);
}

#[test]
fn a_split_charge_loses_only_the_deleted_category() {
    let f = fx();
    f.by_charge();
    f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.home), ("Lampe", -2000, f.sport)],
    );
    let charge = f.charge("2026-06-08", -3000);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    f.v.delete_category(f.home).unwrap();
    f.paid("08.06.2026", "-30,00 €", &[A]);
    let categories: Vec<_> = f.parts(charge).into_iter().map(|p| p.0).collect();
    assert_eq!(categories, [None, Some(f.sport)]);
    f.turn();
}

/// The import has the refund twice, the card once: still one refund, and nothing counts double.
#[test]
fn a_refund_imported_twice_is_linked() {
    let f = fx();
    f.by_charge();
    let add = |date: &str, cents: i64, text: &str, category: i64| {
        let purpose = format!("{text} {A}");
        f.add(f.orders, date, cents, A, &purpose, Some(category))
    };
    add("2026-06-02", 64999, "Refund for order", f.transfer);
    let contra = "Amazon contra refund for order";
    add("2026-06-02", -64999, contra, f.home);
    add("2026-06-27", 64999, "Refund for order", f.home);
    add("2026-06-27", -64999, contra, f.transfer);
    f.paid("08.06.2026", "-649,99 €", &[A]);
    let charge = f.charge("2026-06-08", -64999);
    let back = f.add(f.giro, "2026-06-27", 64999, "AMZ*Händler LU", "", None);
    assert_eq!(f.v.apply_amazon_links(vec![charge, back]).unwrap(), 2);
    assert_eq!((f.cat(charge), f.cat(back)), (Some(f.home), Some(f.home)));
    assert!(f.sums().iter().all(|s| *s == 0), "{:?}", f.sums());
    f.turn();
}

/// The offset of a new refund has the amount and day of the item that came back.
#[test]
fn a_new_refund_never_takes_over_an_imported_item() {
    let f = fx();
    let item = f.order(
        A,
        "2026-06-08",
        &[("Gürtel", -999, f.sport), ("Kabel", -1099, f.home)],
    )[0];
    let set = |sql: &str| f.v.db().unwrap().execute(sql, [item]).unwrap();
    set("UPDATE transactions SET external_id = 'mm-fp-0', import_fp = 'fp' WHERE id = ?1");
    f.paid("08.06.2026", "-20,98 €", &[A]);
    f.paid("12.06.2026", "+9,99 €", &[A]);
    let charge = f.charge("2026-06-08", -2098);
    let back = f.charge("2026-06-12", 999);
    f.v.apply_amazon_links(vec![charge, back]).unwrap();
    let before = f.sums();
    let json = format!(
        r#"{{"orders":[{{"code":"{A}","date":"8. Juni 2026","rows":[{{"label":"Gesamtsumme","value":"20,98 €"}},{{"label":"Summe der Erstattung","value":"9,99 €"}}],"items":[{{"title":"Gürtel","price":"9,99 €"}},{{"title":"Kabel","price":"10,99 €"}}]}}]}}"#
    );
    let fetch = || Arc::clone(&f.v).import_amazon_orders(f.conn, json.clone());
    assert_eq!(fetch().unwrap().transactions_imported, 2);
    assert_eq!(f.sums(), before);
    // an older version gave the item the id of the offset: the next fetch sorts it out
    set("DELETE FROM transactions WHERE external_id LIKE 'amazon-refund-contra:%' AND id <> ?1");
    set(&format!(
        "UPDATE transactions SET external_id = 'amazon-refund-contra:{A}:999' WHERE id = ?1"
    ));
    f.age();
    assert!(!f.skipped().contains(&A.to_string()));
    assert_eq!(fetch().unwrap().transactions_imported, 1);
    assert!(f.skipped().contains(&A.to_string()));
    assert_eq!(f.sums(), before);
}

/// The import has only the refund of an order, with the category on its offset.
#[test]
fn a_category_on_the_offset_of_a_refund_counts_once() {
    let f = fx();
    let add = |cents: i64, text: &str, category: i64| {
        let purpose = format!("{text} {A}");
        f.add(f.orders, "2026-06-08", cents, A, &purpose, Some(category))
    };
    add(599, "Refund for order", f.transfer);
    let contra = add(-599, "Amazon contra refund for order", f.home);
    f.paid("08.06.2026", "-5,99 €", &[A]);
    let once = [-599, 0, 0];
    let charge = f.charge("2026-06-08", -599);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(
        (f.cat(charge), f.cat(contra)),
        (Some(f.home), Some(f.transfer))
    );
    assert_eq!(f.sums(), once);
    // linked by an older version, which left the offset alone
    let old = r#"UPDATE settings SET value = json_remove(value, '$.categories') WHERE key = ?1"#;
    f.v.db().unwrap().execute(old, [STATE_KEY]).unwrap();
    f.file(contra, Some(f.home));
    let db = f.v.db().unwrap();
    let mut state = load(&db).unwrap();
    state.auto = true;
    store(&db, &state).unwrap();
    after_fetch(&db).unwrap();
    drop(db);
    assert_eq!(f.cat(contra), Some(f.transfer));
    assert_eq!(f.sums(), once);
}

/// The order account offsets its orders: the items are the spending, the charge is a transfer.
#[test]
fn the_items_count_and_the_charge_is_a_transfer() {
    let f = fx();
    let items = f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1788, f.sport), ("Lampe", -1565, f.home)],
    );
    f.file(items[1], None);
    let charge = f.add(f.giro, "2026-06-08", -3353, "Amazon", "", None);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(f.cat(charge), Some(f.transfer));
    assert!(f.parts(charge).is_empty());
    assert_eq!(f.note(charge), format!("Kabel; Lampe – Bestellung {A}"));
    assert_eq!([f.cat(items[0]), f.cat(items[1])], [Some(f.sport), None]);
    // the user files the item, or by habit the charge: neither counts twice
    f.file(items[1], Some(f.home));
    f.fetch();
    assert_eq!(f.sums(), [-1565, -1788, 0]);
    f.file(charge, Some(f.sport));
    f.fetch();
    assert_eq!(f.cat(charge), Some(f.transfer));
    assert_eq!(f.sums(), [0, -3353, 0]);
}

/// Charges filed as a transfer must not talk the user into filing the purchase as one.
#[test]
fn a_linked_charge_is_no_example_for_a_category() {
    let f = fx();
    let suggested = |id: i64| {
        let found = f.v.suggest_categories(vec![id]).unwrap();
        found.first().map(|s| s.category_id)
    };
    // not linked, so the user's own habit: right for a charge, wrong for an item
    f.charge("2026-01-08", -700);
    f.charge("2026-02-08", -800);
    let item = f.add(f.orders, "2026-06-08", -900, "Amazon", "Kabel", None);
    let charge = f.add(f.giro, "2026-06-08", -900, "Amazon", "", None);
    assert_eq!(suggested(charge), Some(f.transfer));
    assert_eq!(suggested(item), None);
    // items the user has filed do count
    for day in ["2026-06-01", "2026-06-02"] {
        f.add(f.orders, day, -900, "Amazon", "Kabel", Some(f.home));
    }
    assert_eq!(suggested(item), Some(f.home));

    // linking files the charges: they say nothing about another shop with the same wording
    let f = fx();
    let mut charges = Vec::new();
    for (code, day, cents) in [(A, "2026-06-08", -1000), (B, "2026-07-08", -2000)] {
        f.order(code, day, &[("Kabel", cents, f.sport)]);
        charges.push(f.add(f.giro, day, cents, "Amazon", "Kreditkartenumsatz", None));
    }
    f.v.apply_amazon_links(charges.clone()).unwrap();
    assert!(charges.iter().all(|c| f.cat(*c) == Some(f.transfer)));
    let other = f.add(f.giro, "2026-07-09", -900, "Kreditkartenumsatz", "", None);
    let amazon = f.add(f.giro, "2026-07-09", -900, "Amazon", "", None);
    let found = f.v.suggest_categories(vec![other, amazon]).unwrap();
    assert!(found.iter().all(|s| s.category_id != f.transfer));
}

#[test]
fn unlinking_keeps_what_the_user_filed_since() {
    let f = fx();
    let items = f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), ("Lampe", -500, f.home)],
    );
    let charge = f.add(f.giro, "2026-06-09", -1500, "Amazon", "", None);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    f.file(items[0], Some(f.home));
    f.v.unlink_amazon_charge(charge).unwrap();
    assert_eq!((f.cat(charge), f.note(charge)), (None, String::new()));
    assert_eq!([f.cat(items[0]), f.cat(items[1])], [Some(f.home); 2]);
}

/// The charge was filed before the order came in.
#[test]
fn a_category_on_the_charge_moves_to_the_item_and_back() {
    let f = fx();
    let item = f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)])[0];
    f.file(item, None);
    let charge = f.add(f.giro, "2026-06-09", -1000, "Amazon", "", Some(f.home));
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(
        (f.cat(charge), f.cat(item)),
        (Some(f.transfer), Some(f.home))
    );
    f.v.unlink_amazon_charge(charge).unwrap();
    assert_eq!((f.cat(charge), f.cat(item)), (Some(f.home), None));
}

#[test]
fn a_refund_in_the_order_account_counts_there() {
    let f = fx();
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    f.refund_only(1000);
    f.paid("08.06.2026", "-10,00 €", &[A]);
    f.paid("20.06.2026", "+10,00 €", &[A]);
    let charge = f.add(f.giro, "2026-06-08", -1000, "Amazon", "", None);
    let back = f.add(f.giro, "2026-06-21", 1000, "Amazon", "", None);
    assert_eq!(f.v.apply_amazon_links(vec![charge, back]).unwrap(), 2);
    assert_eq!([f.cat(charge), f.cat(back)], [Some(f.transfer); 2]);
    assert_eq!(f.sums(), [0, 0, 0]);
    f.fetch();
    assert_eq!(f.sums(), [0, 0, 0]);
}

/// What the order cost counts, also when a balance paid a part of it; a discount makes it cheaper.
#[test]
fn an_order_counts_in_full_and_a_discount_lowers_it() {
    let f = fx();
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    let charge = f.charge("2026-06-10", -800);
    f.v.link_amazon_charge(charge, vec![A.into()]).unwrap();
    assert_eq!(f.sums(), [0, -1000, 200]);
    let f = fx();
    let rest = "Versand und Rabatte";
    let rows = f.order(
        A,
        "2026-06-08",
        &[("Kabel", -1000, f.sport), (rest, 200, f.home)],
    );
    f.v.db()
        .unwrap()
        .execute(
            "UPDATE transactions SET external_id = 'amazon-item:' || ?2 || ':rest' WHERE id = ?1",
            params![rows[1], A],
        )
        .unwrap();
    let charge = f.charge("2026-06-08", -800);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(f.sums(), [0, -800, 0]);
}

/// The order's booking without a name takes the items Amazon shows for it.
#[test]
fn an_order_booking_without_a_name_takes_the_items() {
    let f = fx();
    let rest = "Difference (shipping costs, coupon etc.)";
    let rows = f.order(
        A,
        "2026-06-08",
        &[("Halter", -1797, f.sport), (rest, -49650, f.home)],
    );
    let charge = f.charge("2026-06-08", -51447);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    let before = f.sums();
    for _ in 0..2 {
        f.read(A, &[("Halter", "17,97 €"), ("Ladestation", "490,00 €")]);
        f.fetch();
        assert_eq!(
            f.parts(rows[1]),
            [
                (Some(f.home), -49000, "Ladestation".to_string()),
                (Some(f.home), -650, rest.to_string()),
            ]
        );
        assert_eq!(
            (f.sums(), f.cat(charge)),
            (before.clone(), Some(f.transfer))
        );
    }
    f.v.unlink_amazon_charge(charge).unwrap();
    assert_eq!((f.parts(rows[1]), f.cat(rows[1])), (vec![], Some(f.home)));
}

/// An order account that lacks a part of the order cannot stand for the charge.
#[test]
fn a_charge_counts_when_the_order_account_lacks_an_item() {
    let f = fx();
    f.add(f.orders, "2026-06-08", -1000, A, "Kabel", Some(f.sport));
    let contra = format!("Amazon contra {A}");
    f.add(f.orders, "2026-06-08", 3000, A, &contra, Some(f.transfer));
    let charge = f.charge("2026-06-08", -3000);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(f.parts(charge).len(), 2);
}

/// A split of the user's own stays where it is.
#[test]
fn a_charge_the_user_split_is_not_turned() {
    let f = fx();
    f.by_charge();
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    let charge = f.charge("2026-06-08", -1000);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    let part = |category, amount_cents| TransactionSplitInput {
        uuid: None,
        category_id: Some(category),
        amount_cents,
        note: String::new(),
    };
    let own = vec![part(f.sport, -400), part(f.home, -600)];
    f.v.set_transaction_splits(charge, own).unwrap();
    f.turn();
    assert_eq!(f.parts(charge).len(), 2);
}

/// The budget counted the charge's account: from now on the items are in the order account.
#[test]
fn the_budget_counts_the_order_account_too() {
    let f = fx();
    let settings = crate::models::EnvelopeSettings {
        start_year: 2026,
        start_month: 6,
        start_balance_cents: 0,
        account_ids: vec![f.giro],
        income: vec![],
    };
    f.v.save_envelope_settings(settings).unwrap();
    // paid from an account outside the budget: nothing to add yet
    let accounts = || f.v.envelope_settings().unwrap().unwrap().account_ids;
    const C: &str = "302-3333333-3333333";
    let contra = format!("Amazon contra {C}");
    f.add(f.orders, "2026-05-08", -700, C, "Buch", Some(f.home));
    f.add(f.orders, "2026-05-08", 700, C, &contra, Some(f.transfer));
    let card = {
        let db = f.v.db().unwrap();
        db.execute(
            "INSERT INTO accounts(group_id, external_ref, name, kind, currency)
             SELECT group_id, 'card', 'Karte', 'credit_card', 'EUR' FROM accounts WHERE id = ?1",
            [f.giro],
        )
        .unwrap();
        db.last_insert_rowid()
    };
    let other = f.add(card, "2026-05-08", -700, "Amazon", "", None);
    f.v.apply_amazon_links(vec![other]).unwrap();
    assert_eq!((f.cat(other), accounts()), (Some(f.transfer), vec![f.giro]));
    f.order(A, "2026-06-08", &[("Kabel", -1000, f.sport)]);
    let charge = f.add(f.giro, "2026-06-09", -1000, "Amazon", "", None);
    f.v.apply_amazon_links(vec![charge]).unwrap();
    assert_eq!(accounts(), [f.giro, f.orders]);
    let june = f.v.envelope_months(2026, 6, 1).unwrap().remove(0);
    let spent = |id| {
        june.rows
            .iter()
            .find(|r| r.category_id == id)
            .unwrap()
            .activity_cents
    };
    assert_eq!((spent(f.sport), spent(f.transfer)), (-1000, 0));
    // taken out by the user: stays out
    let mut settings = f.v.envelope_settings().unwrap().unwrap();
    settings.account_ids = vec![f.giro];
    f.v.save_envelope_settings(settings).unwrap();
    f.order(B, "2026-06-20", &[("Lampe", -500, f.home)]);
    f.add(f.giro, "2026-06-20", -500, "Amazon", "", None);
    f.fetch();
    assert_eq!(accounts(), [f.giro]);
}
