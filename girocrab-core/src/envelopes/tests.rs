use rusqlite::params;

use super::*;

struct Fixture {
    v: std::sync::Arc<Vault>,
    dir: std::path::PathBuf,
    account: i64,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "gc-envelopes-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let v = Vault::open(dir.join("v.db").to_string_lossy().into(), vec![3u8; 32]).unwrap();
        v.db()
            .unwrap()
            .execute("INSERT INTO account_groups(name) VALUES ('G')", [])
            .unwrap();
        let mut f = Fixture { v, dir, account: 0 };
        f.account = f.add_account("A");
        f
    }

    fn add_account(&self, reference: &str) -> i64 {
        let db = self.v.db().unwrap();
        db.execute(
            "INSERT INTO accounts(group_id, external_ref, name)
             VALUES ((SELECT id FROM account_groups LIMIT 1), ?1, ?1)",
            [reference],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    fn cat(&self, name: &str, parent: Option<i64>) -> i64 {
        self.v
            .create_category(name.into(), parent, "tag".into(), "#000000".into())
            .unwrap()
    }

    fn tx(&self, date: &str, cents: i64, category: Option<i64>) -> i64 {
        self.tx_on(self.account, date, cents, category, "EUR")
    }

    fn tx_on(
        &self,
        account: i64,
        date: &str,
        cents: i64,
        category: Option<i64>,
        currency: &str,
    ) -> i64 {
        let db = self.v.db().unwrap();
        db.execute(
            "INSERT INTO transactions(account_id, external_id, booking_date, amount_cents, category_id, currency, category_source)
             VALUES (?1, (SELECT 'x' || COUNT(*) FROM transactions), ?2, ?3, ?4, ?5,
                     CASE WHEN ?4 IS NULL THEN 'none' ELSE 'manual' END)",
            params![account, date, cents, category, currency],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    fn role(&self, category: i64, role: CategoryRole) {
        self.v.set_category_role(category, Some(role)).unwrap();
    }

    /// A budget from January 2025 on; the listed categories get the role of income.
    fn plan(&self, start_balance_cents: i64, income: &[(i64, bool)]) {
        for &(category, _) in income {
            self.role(category, CategoryRole::Income);
        }
        self.v
            .save_envelope_settings(EnvelopeSettings {
                start_year: 2025,
                start_month: 1,
                start_balance_cents,
                account_ids: vec![self.account],
                income: income
                    .iter()
                    .map(|&(category_id, next_month)| EnvelopeIncome {
                        category_id,
                        next_month,
                    })
                    .collect(),
            })
            .unwrap();
    }

    fn assign(&self, month: u32, category: i64, cents: i64) {
        self.v
            .set_envelope_amount(2025, month, category, cents)
            .unwrap();
    }

    fn month(&self, month: u32) -> EnvelopeMonth {
        self.v.envelope_months(2025, month, 1).unwrap().remove(0)
    }
}

fn row(month: &EnvelopeMonth, category: i64) -> EnvelopeRow {
    month
        .rows
        .iter()
        .find(|r| r.category_id == category)
        .unwrap()
        .clone()
}

#[test]
fn leftovers_and_unassigned_money_move_to_the_next_month() {
    let f = Fixture::new();
    let (food, salary) = (f.cat("T-Essen", None), f.cat("T-Lohn", None));
    f.plan(100_00, &[(salary, false)]);
    f.tx("2024-12-31", -999_00, Some(food)); // before the start: part of the starting balance
    f.tx("2025-01-02", 2_000_00, Some(salary));
    f.tx("2025-01-31", -250_00, Some(food));
    f.assign(1, food, 400_00);

    let january = f.month(1);
    assert_eq!(january.carried_cents, 100_00);
    assert_eq!(january.income_cents, 2_000_00);
    assert_eq!(january.to_budget_cents, 1_700_00);
    assert_eq!(row(&january, food).activity_cents, -250_00);
    assert_eq!(row(&january, food).balance_cents, 150_00);
    assert!(january.rows.iter().all(|r| r.category_id != salary));

    let february = f.month(2);
    assert_eq!(february.carried_cents, 1_700_00);
    assert_eq!(february.to_budget_cents, 1_700_00);
    assert_eq!(row(&february, food).budgeted_cents, 0);
    assert_eq!(row(&february, food).balance_cents, 150_00);
}

#[test]
fn overspending_reduces_the_next_month_unless_it_stays_in_the_category() {
    let f = Fixture::new();
    let (food, trips) = (f.cat("T-Essen", None), f.cat("T-Reisen", None));
    f.plan(1_000_00, &[]);
    f.tx("2025-01-10", -30_00, Some(food));
    f.tx("2025-01-10", -70_00, Some(trips));
    f.v.set_envelope_rollover(2025, 1, trips, true).unwrap();

    let january = f.month(1);
    assert_eq!(january.to_budget_cents, 1_000_00);
    let february = f.month(2);
    assert_eq!(february.overspent_cents, -30_00);
    assert_eq!(february.to_budget_cents, 970_00);
    assert_eq!(row(&february, food).balance_cents, 0);
    assert_eq!(row(&february, trips).balance_cents, -70_00);

    // the choice holds until it is changed, and only from that month on
    f.v.set_envelope_rollover(2025, 3, trips, false).unwrap();
    assert!(row(&f.month(2), trips).rolls_overspending);
    assert!(!row(&f.month(3), trips).rolls_overspending);
    assert_eq!(f.month(4).overspent_cents, -70_00);
}

#[test]
fn income_can_be_held_for_the_next_month_and_covers_subcategories() {
    let f = Fixture::new();
    let income = f.cat("T-Einnahmen", None);
    let (salary, interest) = (
        f.cat("T-Lohn", Some(income)),
        f.cat("T-Zinsen", Some(income)),
    );
    // the setting of the closest category counts
    f.plan(0, &[(income, true), (interest, false)]);
    f.tx("2025-01-28", 2_000_00, Some(salary));
    f.tx("2025-01-30", 5_00, Some(interest));

    let january = f.month(1);
    assert_eq!(january.to_budget_cents, 5_00);
    assert_eq!(january.held_cents, 2_000_00);
    let february = f.month(2);
    assert_eq!(february.income_cents, 2_000_00);
    assert_eq!(february.to_budget_cents, 2_005_00);
}

#[test]
fn income_follows_the_role_of_the_category() {
    let f = Fixture::new();
    let (work, food) = (f.cat("T-Arbeit", None), f.cat("T-Essen", None));
    let (salary, travel) = (f.cat("T-Lohn", Some(work)), f.cat("T-Fahrt", Some(work)));
    f.plan(0, &[]);
    f.tx("2025-01-05", 1_000_00, Some(salary));
    f.tx("2025-01-06", -40_00, Some(travel));
    assert_eq!(f.month(1).income_cents, 0);
    assert_eq!(row(&f.month(1), salary).balance_cents, 1_000_00);

    // nothing to change in the budget: the role alone decides, for the categories below as well
    f.role(work, CategoryRole::Salary);
    f.role(travel, CategoryRole::Consumption);
    let january = f.month(1);
    assert_eq!(january.income_cents, 1_000_00);
    let shown = |id: i64| january.rows.iter().any(|r| r.category_id == id);
    assert!(!shown(work) && !shown(salary));
    let travel_row = row(&january, travel);
    assert_eq!((travel_row.balance_cents, travel_row.depth), (-40_00, 0));

    // a setting left from an income category does not make an expense income
    f.plan(0, &[(food, true)]);
    f.role(food, CategoryRole::Consumption);
    f.tx("2025-01-07", -10_00, Some(food));
    assert_eq!(f.month(1).held_cents, 0);
    assert_eq!(row(&f.month(1), food).balance_cents, -10_00);
}

#[test]
fn groups_sum_up_and_money_in_the_group_itself_gets_its_own_row() {
    let f = Fixture::new();
    let car = f.cat("T-Auto", None);
    let fuel = f.cat("T-Tanken", Some(car));
    f.plan(0, &[]);
    f.assign(1, fuel, 80_00);
    f.tx("2025-01-05", -50_00, Some(fuel));

    let rows = |m: &EnvelopeMonth| -> Vec<EnvelopeRow> {
        m.rows
            .iter()
            .filter(|r| [car, fuel].contains(&r.category_id))
            .cloned()
            .collect()
    };
    let before = rows(&f.month(1));
    assert_eq!(before.len(), 2);
    assert!(before[0].is_group && !before[1].is_group);
    assert_eq!(before[0].balance_cents, 30_00);

    f.tx("2025-01-06", -20_00, Some(car));
    let january = f.month(1);
    let after = rows(&january);
    assert_eq!(after.len(), 3);
    assert_eq!(
        (after[0].activity_cents, after[0].balance_cents),
        (-70_00, 10_00)
    );
    assert_eq!(
        (after[1].category_id, after[1].is_group, after[1].depth),
        (car, false, 1)
    );
    assert_eq!(after[1].balance_cents, -20_00);
    assert_eq!(january.balance_cents, 10_00, "a group is not counted twice");
}

/// The promise of the module: whatever is booked, the envelopes and the unassigned money add up
/// to the balance of the accounts.
#[test]
fn every_month_adds_up_to_the_account_balance() {
    let f = Fixture::new();
    let (food, trips, salary) = (
        f.cat("T-Essen", None),
        f.cat("T-Reisen", None),
        f.cat("T-Lohn", None),
    );
    let bakery = f.cat("T-Bäcker", Some(food));
    f.plan(321_00, &[(salary, true)]);
    f.v.set_envelope_rollover(2025, 2, trips, true).unwrap();
    let mut booked = 0;
    for month in 1..=6u32 {
        let day = |d: u32| format!("2025-{month:02}-{d:02}");
        let n = i64::from(month);
        let parts = f.tx(&day(3), -90_00, None);
        f.v.set_transaction_splits(
            parts,
            vec![
                TransactionSplitInput {
                    uuid: None,
                    category_id: Some(bakery),
                    amount_cents: -60_00,
                    note: String::new(),
                },
                TransactionSplitInput {
                    uuid: None,
                    category_id: None,
                    amount_cents: -30_00,
                    note: String::new(),
                },
            ],
        )
        .unwrap();
        f.tx(&day(4), -13_37 * n, Some(food));
        f.tx(&day(5), -200_01, Some(trips));
        f.tx(&day(6), 7_00, None);
        f.tx(&day(28), 1_500_00 + n, Some(salary));
        booked += -90_00 - 13_37 * n - 200_01 + 7_00 + 1_500_00 + n;
        f.assign(month, bakery, 55_00 * n);
        f.assign(month, trips, 100_00);

        let m = f.month(month);
        let assigned = m.to_budget_cents + m.balance_cents + m.held_cents;
        assert_eq!(assigned, 321_00 + booked, "month {month}");
        assert_eq!(
            m.to_budget_cents,
            m.carried_cents + m.income_cents + m.overspent_cents + m.uncategorized_cents
                - m.budgeted_cents
        );
    }
}

#[test]
fn only_euro_bookings_of_the_chosen_accounts_count() {
    let f = Fixture::new();
    let food = f.cat("T-Essen", None);
    let other = f.add_account("B");
    f.plan(0, &[]);
    f.tx("2025-01-05", -10_00, Some(food));
    f.tx_on(other, "2025-01-05", -500_00, Some(food), "EUR");
    f.tx_on(f.account, "2025-01-05", -700_00, Some(food), "USD");
    let gone = f.tx("2025-01-05", -900_00, Some(food));
    f.v.db()
        .unwrap()
        .execute(
            "UPDATE transactions SET deleted_ms = 1 WHERE id = ?1",
            [gone],
        )
        .unwrap();
    assert_eq!(row(&f.month(1), food).activity_cents, -10_00);
}

#[test]
fn a_combined_category_takes_its_envelope_along() {
    let f = Fixture::new();
    let (old, new) = (f.cat("T-Alt", None), f.cat("T-Neu", None));
    f.plan(100_00, &[]);
    f.assign(1, old, 30_00);
    f.assign(1, new, 20_00);
    {
        let db = f.v.db().unwrap();
        db.execute("UPDATE categories SET uuid = 'target' WHERE id = ?1", [new])
            .unwrap();
        db.execute(
            "UPDATE categories SET deleted_ms = 1, merged_into = 'target' WHERE id = ?1",
            [old],
        )
        .unwrap();
    }
    let january = f.month(1);
    assert_eq!(row(&january, new).budgeted_cents, 50_00);
    assert_eq!(january.to_budget_cents, 50_00);
    // the next change replaces the sum the user sees
    f.assign(1, new, 10_00);
    assert_eq!(f.month(1).to_budget_cents, 90_00);
}

#[test]
fn settings_change_without_losing_amounts_and_deleting_removes_everything() {
    let f = Fixture::new();
    let food = f.cat("T-Essen", None);
    assert_eq!(f.v.envelope_settings().unwrap(), None);
    assert!(f.v.envelope_months(2025, 1, 1).unwrap().is_empty());
    assert!(f.v.set_envelope_amount(2025, 1, food, 1).is_err());

    f.plan(100_00, &[]);
    f.assign(2, food, 40_00);
    f.plan(500_00, &[]);
    assert_eq!(f.month(2).to_budget_cents, 460_00);
    assert!(f.v.set_envelope_amount(2024, 12, food, 1).is_err());
    assert!(f.v.set_envelope_amount(2025, 1, food, i64::MAX).is_err());
    // months before the start are left out
    let months = f.v.envelope_months(2024, 12, 3).unwrap();
    assert_eq!(
        months.iter().map(|m| m.month).collect::<Vec<_>>(),
        vec![1, 2]
    );

    f.v.delete_envelope_plan().unwrap();
    f.plan(500_00, &[]);
    assert_eq!(f.month(2).to_budget_cents, 500_00);
}

#[test]
fn the_suggested_starting_balance_is_the_one_before_the_first_day() {
    let f = Fixture::new();
    // an account without a bank keeps the sum of its bookings as its balance
    for (date, cents) in [
        ("2024-12-30", 70_00),
        ("2025-01-01", -20_00),
        ("2025-02-01", -5_00),
    ] {
        f.tx(date, cents, None);
    }
    f.v.db()
        .unwrap()
        .execute("UPDATE accounts SET balance_cents = 4500", [])
        .unwrap();
    let suggested = |year, month| {
        f.v.envelope_start_balance(year, month, vec![f.account])
            .unwrap()
    };
    assert_eq!(suggested(2025, 1), 70_00);
    assert_eq!(suggested(2025, 2), 50_00);
    assert_eq!(suggested(2020, 1), 0);
}

// ---------------------------------------------------------------- sync between devices

/// A second device with the same vault, made by the first sync into an empty vault that already
/// has categories of its own: the local ids differ.
struct Devices {
    a: Fixture,
    b: std::sync::Arc<Vault>,
    dir: std::path::PathBuf,
}

impl Drop for Devices {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Devices {
    fn new(a: Fixture) -> Self {
        let dir = a.dir.join("b");
        std::fs::create_dir_all(&dir).unwrap();
        let b = Vault::open(dir.join("v.db").to_string_lossy().into(), vec![3u8; 32]).unwrap();
        for n in 0..5 {
            b.create_category(format!("Nur B {n}"), None, "tag".into(), "#000000".into())
                .unwrap();
        }
        let devices = Devices { a, b, dir };
        devices.sync();
        devices
    }

    /// Both devices write a snapshot and merge the other's, as with the shared folder.
    fn sync(&self) {
        let (from_a, from_b) = (self.dir.join("a.snap"), self.dir.join("b.snap"));
        for (v, path) in [(&self.a.v, &from_a), (&self.b, &from_b)] {
            let _ = std::fs::remove_file(path);
            v.write_snapshot(path.to_string_lossy().into()).unwrap();
        }
        self.b
            .merge_peer_snapshot(from_a.to_string_lossy().into())
            .unwrap();
        self.a
            .v
            .merge_peer_snapshot(from_b.to_string_lossy().into())
            .unwrap();
    }

    fn id_on_b(&self, name: &str) -> i64 {
        self.b
            .db()
            .unwrap()
            .query_row(
                "SELECT id FROM categories WHERE name = ?1 AND deleted_ms IS NULL",
                [name],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Every figure of January to March by category name, the same on both devices.
    fn assert_same(&self) -> Vec<String> {
        let figures = |v: &Vault| {
            let mut out = Vec::new();
            for m in v.envelope_months(2025, 1, 3).unwrap() {
                out.push(format!(
                    "{} {} {}",
                    m.month, m.to_budget_cents, m.held_cents
                ));
                let mut rows: Vec<String> = m
                    .rows
                    .iter()
                    .map(|r| {
                        format!(
                            "{} {} {} {} {} {}",
                            m.month,
                            r.name,
                            r.budgeted_cents,
                            r.activity_cents,
                            r.balance_cents,
                            r.rolls_overspending
                        )
                    })
                    .collect();
                rows.sort();
                out.append(&mut rows);
            }
            out
        };
        let (a, b) = (figures(&self.a.v), figures(&self.b));
        assert_eq!(a, b);
        a
    }
}

fn budgeted(v: &Vault, month: u32, category: i64) -> i64 {
    row(&v.envelope_months(2025, month, 1).unwrap()[0], category).budgeted_cents
}

#[test]
fn a_new_device_gets_the_plan_although_its_ids_differ() {
    let f = Fixture::new();
    let (food, salary) = (f.cat("T-Essen", None), f.cat("T-Lohn", None));
    f.plan(100_00, &[(salary, true)]);
    f.tx("2025-01-02", 2_000_00, Some(salary));
    f.tx("2025-01-05", -30_00, Some(food));
    f.assign(1, food, 20_00);
    f.v.set_envelope_rollover(2025, 1, food, true).unwrap();
    let d = Devices::new(f);

    assert_ne!(d.id_on_b("T-Essen"), food, "the test needs different ids");
    let months = d.b.envelope_months(2025, 1, 2).unwrap();
    assert_eq!(months[0].to_budget_cents, 80_00);
    assert_eq!(months[1].income_cents, 2_000_00);
    assert_eq!(row(&months[1], d.id_on_b("T-Essen")).balance_cents, -10_00);
    d.assert_same();
}

#[test]
fn edits_on_both_devices_are_combined_and_the_newest_wins() {
    let f = Fixture::new();
    let (food, trips) = (f.cat("T-Essen", None), f.cat("T-Reisen", None));
    f.plan(1_000_00, &[]);
    f.assign(1, food, 10_00);
    let d = Devices::new(f);
    let (b_food, b_trips) = (d.id_on_b("T-Essen"), d.id_on_b("T-Reisen"));

    // different cells: both stay
    d.a.assign(1, trips, 70_00);
    d.b.set_envelope_amount(2025, 2, b_food, 33_00).unwrap();
    d.sync();
    assert_eq!(budgeted(&d.b, 1, b_trips), 70_00);
    assert_eq!(budgeted(&d.a.v, 2, food), 33_00);
    d.assert_same();

    // the same cell: the later edit counts, whichever device syncs first
    d.b.set_envelope_amount(2025, 1, b_food, 21_00).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    d.a.assign(1, food, 22_00);
    d.sync();
    assert_eq!(budgeted(&d.b, 1, b_food), 22_00);

    // an amount set back to 0 does not return from the other device
    d.b.set_envelope_amount(2025, 1, b_food, 0).unwrap();
    d.sync();
    d.sync();
    assert_eq!(budgeted(&d.a.v, 1, food), 0);
    d.assert_same();
}

#[test]
fn deleting_the_plan_reaches_the_other_device_and_a_new_one_starts_empty() {
    let f = Fixture::new();
    let food = f.cat("T-Essen", None);
    f.plan(1_000_00, &[]);
    f.assign(1, food, 10_00);
    let d = Devices::new(f);

    d.b.delete_envelope_plan().unwrap();
    d.sync();
    assert_eq!(d.a.v.envelope_settings().unwrap(), None);
    assert!(d.a.v.envelope_months(2025, 1, 1).unwrap().is_empty());

    d.a.plan(500_00, &[]);
    d.sync();
    assert_eq!(budgeted(&d.b, 1, d.id_on_b("T-Essen")), 0);
    assert_eq!(
        d.b.envelope_months(2025, 1, 1).unwrap()[0].to_budget_cents,
        500_00
    );
    d.assert_same();
}

/// Without an edit a sync must write nothing: each write makes the other device sync again.
#[test]
fn a_sync_without_edits_changes_nothing() {
    let f = Fixture::new();
    let food = f.cat("T-Essen", None);
    f.plan(1_000_00, &[]);
    f.assign(1, food, 10_00);
    let d = Devices::new(f);
    d.sync();
    let stored = |v: &Vault| Vault::setting_inner(&v.db().unwrap(), PLAN_KEY).unwrap();
    let before = (stored(&d.a.v), stored(&d.b));
    let snapshot = d.dir.join("a.snap");
    let stats =
        d.b.merge_peer_snapshot(snapshot.to_string_lossy().into())
            .unwrap();
    assert_eq!(stats.changes, 0);
    d.sync();
    assert_eq!((stored(&d.a.v), stored(&d.b)), before);
}

#[test]
fn a_category_combined_on_one_device_keeps_its_sum_on_both() {
    let f = Fixture::new();
    let (old, new) = (f.cat("T-Alt", None), f.cat("T-Neu", None));
    f.plan(100_00, &[]);
    f.assign(1, old, 30_00);
    f.assign(1, new, 20_00);
    let d = Devices::new(f);
    {
        let db = d.a.v.db().unwrap();
        db.execute(
            "UPDATE categories SET deleted_ms = ?2,
                    merged_into = (SELECT uuid FROM categories WHERE id = ?3) WHERE id = ?1",
            params![old, now_ms(), new],
        )
        .unwrap();
    }
    d.sync();
    d.sync();
    let b_new = d.id_on_b("T-Neu");
    assert_eq!(budgeted(&d.a.v, 1, new), 50_00);
    assert_eq!(budgeted(&d.b, 1, b_new), 50_00);
    d.b.set_envelope_amount(2025, 1, b_new, 5_00).unwrap();
    d.sync();
    assert_eq!(budgeted(&d.a.v, 1, new), 5_00);
    d.assert_same();
}

/// A device on a build without this module sends vaults without a plan.
#[test]
fn a_peer_without_a_plan_or_with_an_unreadable_one_leaves_it_alone() {
    let f = Fixture::new();
    let food = f.cat("T-Essen", None);
    f.plan(1_000_00, &[]);
    f.assign(1, food, 10_00);
    let d = Devices::new(f);
    for value in ["", "{\"format\": \"later\"}"] {
        Vault::set_setting_inner(&d.b.db().unwrap(), PLAN_KEY, value).unwrap();
        d.sync();
        assert_eq!(budgeted(&d.a.v, 1, food), 10_00);
    }
}
