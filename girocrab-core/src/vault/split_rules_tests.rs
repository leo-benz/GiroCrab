use super::*;
use crate::models::RuleField;
use crate::test_support::TempDir;

struct Setup {
    v: std::sync::Arc<Vault>,
    house: i64,
    utilities: i64,
    _dir: TempDir,
}

fn setup() -> Setup {
    let dir = TempDir::new("girocrab-split-rules");
    let path = dir.join("v.db").to_string_lossy().to_string();
    let v = Vault::open(path, vec![5u8; 32]).unwrap();
    v.db()
        .unwrap()
        .execute_batch(
            "INSERT INTO account_groups(name) VALUES ('G');
             INSERT INTO accounts(group_id, external_ref, name, iban)
             VALUES ((SELECT max(id) FROM account_groups), 'A1', 'Konto', 'DE02120300000000202051');",
        )
        .unwrap();
    let house = v
        .create_category("Hausgeld Test".into(), None, String::new(), String::new())
        .unwrap();
    let utilities = v
        .create_category(
            "Nebenkosten Test".into(),
            None,
            String::new(),
            String::new(),
        )
        .unwrap();
    Setup {
        v,
        house,
        utilities,
        _dir: dir,
    }
}

impl Setup {
    fn rule(&self, cents: i64) -> Rule {
        Rule {
            id: 0,
            name: "WEG".into(),
            category_id: self.house,
            field: RuleField::Any,
            match_kind: MatchKind::Keyword,
            pattern: "Muster WEG".into(),
            case_sensitive: false,
            min_amount_cents: None,
            max_amount_cents: None,
            account_ids: Vec::new(),
            priority: 0,
            enabled: true,
            match_count: 0,
            tag_ids: Vec::new(),
            split: Some(RuleSplit {
                category_id: self.utilities,
                amount_cents: cents,
                share_bp: 0,
            }),
        }
    }

    fn share_rule(&self, share_bp: i64) -> Rule {
        let mut rule = self.rule(0);
        rule.split.as_mut().unwrap().share_bp = share_bp;
        rule
    }

    fn book(&self, external_id: &str, cents: i64) -> i64 {
        let db = self.v.db().unwrap();
        db.execute(
            "INSERT INTO transactions(account_id, external_id, booking_date, amount_cents, counterparty)
             VALUES ((SELECT max(id) FROM accounts), ?1, '2026-01-02', ?2, 'Muster WEG')",
            params![external_id, cents],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    /// As a fetch that delivered `id`.
    fn fetched(&self, id: i64) {
        Vault::apply_rules_to_new(&self.v.db().unwrap(), &HashSet::from([id])).unwrap();
    }

    fn parts(&self, id: i64) -> Vec<(Option<i64>, i64)> {
        let parts = self.v.list_transaction_splits(id).unwrap();
        parts
            .iter()
            .map(|p| (p.category_id, p.amount_cents))
            .collect()
    }

    fn category(&self, id: i64) -> Option<i64> {
        let sql = "SELECT category_id FROM transactions WHERE id = ?1";
        let db = self.v.db().unwrap();
        db.query_row(sql, [id], |r| r.get(0)).unwrap()
    }
}

#[test]
fn a_fetched_booking_is_split_into_the_fixed_amount_and_the_rest() {
    let s = setup();
    s.v.save_rule(s.rule(12_000)).unwrap();
    let (debit, refund) = (s.book("T1", -35_050), s.book("T2", 20_000));
    s.fetched(debit);
    s.fetched(refund);
    assert_eq!(
        s.parts(debit),
        [(Some(s.house), -23_050), (Some(s.utilities), -12_000)]
    );
    assert_eq!(
        s.parts(refund),
        [(Some(s.house), 8_000), (Some(s.utilities), 12_000)]
    );
    assert_eq!(s.category(debit), None, "the parts carry the categories");
}

#[test]
fn a_booking_not_larger_than_the_amount_only_gets_the_category() {
    let s = setup();
    s.v.save_rule(s.rule(12_000)).unwrap();
    for (external_id, cents) in [("T1", -12_000), ("T2", -500)] {
        let id = s.book(external_id, cents);
        s.fetched(id);
        assert!(s.parts(id).is_empty());
        assert_eq!(s.category(id), Some(s.house));
    }
}

#[test]
fn a_pending_booking_is_split_once_the_bank_booked_it() {
    let s = setup();
    s.v.save_rule(s.rule(12_000)).unwrap();
    let id = s.book("pending-1", -35_000);
    s.fetched(id);
    assert!(s.parts(id).is_empty());
    s.v.db()
        .unwrap()
        .execute(
            "UPDATE transactions SET external_id = 'T1' WHERE id = ?1",
            [id],
        )
        .unwrap();
    s.fetched(id);
    assert_eq!(s.parts(id).len(), 2);
}

#[test]
fn edited_and_removed_splits_stay_as_the_user_left_them() {
    let s = setup();
    let rule = s.v.save_rule(s.rule(12_000)).unwrap();
    let (edited, removed) = (s.book("T1", -35_000), s.book("T2", -35_000));
    s.fetched(edited);
    s.fetched(removed);
    let part = |cents| TransactionSplitInput {
        uuid: None,
        category_id: Some(s.house),
        amount_cents: cents,
        note: String::new(),
    };
    s.v.set_transaction_splits(edited, vec![part(-30_000), part(-5_000)])
        .unwrap();
    s.v.set_transaction_splits(removed, Vec::new()).unwrap();
    s.v.apply_rules(false).unwrap();
    s.fetched(edited);
    s.fetched(removed);
    assert_eq!(
        s.parts(edited),
        [(Some(s.house), -30_000), (Some(s.house), -5_000)]
    );
    assert!(s.parts(removed).is_empty());
    // applying this very rule is a request to split
    s.v.apply_rule(rule, false).unwrap();
    assert_eq!(s.parts(removed).len(), 2);
    assert_eq!(s.parts(edited)[1].1, -5_000);
}

#[test]
fn applying_the_rule_splits_what_it_categorised_before() {
    let s = setup();
    let mut rule = s.rule(12_000);
    rule.split = None;
    rule.id = s.v.save_rule(rule.clone()).unwrap();
    let id = s.book("T1", -35_000);
    s.fetched(id);
    assert_eq!(s.category(id), Some(s.house));
    rule.split = s.rule(12_000).split;
    s.v.save_rule(rule.clone()).unwrap();
    assert_eq!(s.v.apply_rule(rule.id, true).unwrap(), 0);
    assert!(s.parts(id).is_empty(), "it has a category");
    assert_eq!(s.v.apply_rule(rule.id, false).unwrap(), 1);
    assert_eq!(s.parts(id).len(), 2);
}

#[test]
fn an_earlier_rule_wins_and_tags_reach_both_parts() {
    let s = setup();
    let tag = s.v.create_tag("Wohnung".into(), String::new()).unwrap().id;
    let mut rule = s.rule(12_000);
    rule.tag_ids = vec![tag];
    rule.priority = 10;
    s.v.save_rule(rule).unwrap();
    let id = s.book("T1", -35_000);
    s.fetched(id);
    let tagged = s.v.split_editor_state(id).unwrap().tags_by_uuid;
    assert_eq!(tagged.values().filter(|t| **t == [tag]).count(), 2);

    let mut first = s.rule(12_000);
    first.split = None;
    first.category_id = s.utilities;
    s.v.save_rule(first).unwrap();
    let id = s.book("T2", -35_000);
    s.fetched(id);
    assert!(s.parts(id).is_empty());
    assert_eq!(s.category(id), Some(s.utilities));
}

#[test]
fn the_part_loses_its_category_when_that_is_deleted() {
    let s = setup();
    s.v.save_rule(s.rule(12_000)).unwrap();
    s.v.delete_category(s.utilities).unwrap();
    let split =
        s.v.list_rules()
            .unwrap()
            .into_iter()
            .find(|r| r.name == "WEG");
    assert_eq!(split.unwrap().split.unwrap().category_id, 0);
    let id = s.book("T1", -35_000);
    s.fetched(id);
    assert_eq!(s.parts(id), [(Some(s.house), -23_000), (None, -12_000)]);
}

#[test]
fn a_split_that_can_not_work_is_refused() {
    let s = setup();
    assert!(s.v.save_rule(s.rule(0)).is_err());
    assert!(s.v.save_rule(s.rule(-100)).is_err());
    let mut no_rest = s.rule(100);
    no_rest.category_id = 0;
    assert!(s.v.save_rule(no_rest).is_err());
}

#[test]
fn a_rules_file_carries_the_split() {
    let s = setup();
    s.v.save_rule(s.rule(12_000)).unwrap();
    let id =
        s.v.list_rules()
            .unwrap()
            .iter()
            .find(|r| r.name == "WEG")
            .unwrap()
            .id;
    let file = s.v.export_rules(vec![id]).unwrap();
    assert_eq!(
        s.v.import_rules_and_tags(file.clone())
            .unwrap()
            .rules_imported,
        0
    );
    s.v.delete_rule(id).unwrap();
    assert_eq!(s.v.import_rules_and_tags(file).unwrap().rules_imported, 1);
    let rules = s.v.list_rules().unwrap();
    let back = rules.iter().find(|r| r.name == "WEG").unwrap();
    assert_eq!(back.split, s.rule(12_000).split);
}

#[test]
fn a_share_follows_the_amount_of_the_booking() {
    let s = setup();
    s.v.save_rule(s.share_rule(5_098)).unwrap();
    for (external_id, cents, rest, part) in [
        ("T1", -12_480, -6_118, -6_362),
        ("T2", -13_104, -6_424, -6_680),
        ("T3", 12_480, 6_118, 6_362),
    ] {
        let id = s.book(external_id, cents);
        s.fetched(id);
        assert_eq!(
            s.parts(id),
            [(Some(s.house), rest), (Some(s.utilities), part)]
        );
    }
}

#[test]
fn a_share_that_leaves_a_part_empty_does_not_split() {
    let s = setup();
    s.v.save_rule(s.share_rule(5_098)).unwrap();
    for (external_id, cents) in [("T1", -1), ("T2", 0)] {
        let id = s.book(external_id, cents);
        s.fetched(id);
        assert!(s.parts(id).is_empty());
        assert_eq!(s.category(id), Some(s.house));
    }
}

#[test]
fn a_share_outside_its_range_or_next_to_an_amount_is_refused() {
    let s = setup();
    for share_bp in [-1, 10_000, 12_000] {
        assert!(s.v.save_rule(s.share_rule(share_bp)).is_err());
    }
    let mut both = s.share_rule(5_000);
    both.split.as_mut().unwrap().amount_cents = 100;
    assert!(s.v.save_rule(both).is_err());
}

#[test]
fn a_rules_file_carries_the_share() {
    let s = setup();
    let id = s.v.save_rule(s.share_rule(5_098)).unwrap();
    let file = s.v.export_rules(vec![id]).unwrap();
    s.v.delete_rule(id).unwrap();
    assert_eq!(s.v.import_rules_and_tags(file).unwrap().rules_imported, 1);
    let rules = s.v.list_rules().unwrap();
    let back = rules.iter().find(|r| r.name == "WEG").unwrap();
    assert_eq!(back.split, s.share_rule(5_098).split);
}
