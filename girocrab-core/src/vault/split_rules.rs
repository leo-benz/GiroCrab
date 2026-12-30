//! Rules that split: a fixed amount or share of every booking they categorise goes to a second category,
//! the rest keeps the rule's own (`Rule::split`).

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use super::{PENDING_SQL, Vault};
use crate::error::{CoreError, CoreResult};
use crate::i18n::{tr, trf};
use crate::models::{MatchKind, Rule, RuleSplit, TransactionSplitInput};

/// Refuses a rule whose split could never be carried out.
pub(crate) fn check(rule: &Rule) -> CoreResult<()> {
    let Some(split) = &rule.split else {
        return Ok(());
    };
    if rule.category_id == 0 || rule.match_kind == MatchKind::CounterBooking {
        return Err(CoreError::invalid(tr(
            "Zum Aufteilen braucht die Regel eine Kategorie für den Rest. Regeln für Umbuchungen teilen nicht auf.",
        )));
    }
    if split.share_bp != 0 {
        if split.amount_cents != 0 || !(1..10_000).contains(&split.share_bp) {
            return Err(CoreError::invalid(tr(
                "Der abgeteilte Anteil muss zwischen 0 und 100 % liegen.",
            )));
        }
    } else if split.amount_cents <= 0 {
        return Err(CoreError::invalid(tr(
            "Der abgeteilte Betrag muss größer als 0 sein.",
        )));
    }
    Ok(())
}

/// Stores the split of rule `id`; its category by uuid, so it means the same on every device.
pub(crate) fn store(conn: &Connection, id: i64, split: Option<&RuleSplit>) -> CoreResult<()> {
    let uuid = match split.map(|s| s.category_id) {
        None | Some(0) => String::new(),
        Some(category) => conn
            .query_row(
                "SELECT uuid FROM categories WHERE id = ?1 AND deleted_ms IS NULL",
                [category],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound {
                what: trf("Kategorie {0}", &[&category]),
            })?,
    };
    conn.execute(
        "UPDATE rules SET split_category_uuid = ?2, split_cents = ?3, split_share_bp = ?4
          WHERE id = ?1",
        params![
            id,
            uuid,
            split.map_or(0, |s| s.amount_cents),
            split.map_or(0, |s| s.share_bp)
        ],
    )?;
    Ok(())
}

/// Category uuid -> live category id; one combined with another by a merge leads to that one.
pub(crate) fn live_categories(conn: &Connection) -> CoreResult<HashMap<String, i64>> {
    Ok(conn
        .prepare(
            "WITH RECURSIVE follow(uuid, id, live, next) AS (
                 SELECT uuid, id, deleted_ms IS NULL, merged_into FROM categories
                  WHERE uuid IN (SELECT split_category_uuid FROM rules)
                 UNION
                 SELECT f.uuid, c.id, c.deleted_ms IS NULL, c.merged_into
                   FROM follow f JOIN categories c ON c.uuid = f.next WHERE NOT f.live)
             SELECT uuid, id FROM follow WHERE live",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?)
}

impl Vault {
    /// Splits what `rules` categorised, among the bookings `only` (`None` = all). A split the
    /// user removed stays removed. Returns the bookings it split.
    pub(crate) fn split_by_rules<'a>(
        conn: &Connection,
        rules: impl Iterator<Item = &'a Rule>,
        only: Option<&HashSet<i64>>,
    ) -> CoreResult<HashSet<i64>> {
        let mut done = HashSet::new();
        for rule in rules {
            done.extend(Self::split_categorised(conn, rule, only, false)?);
        }
        Ok(done)
    }

    /// `split_by_rules` for a rule the user applies: also where a split was removed before.
    pub(crate) fn split_by_rule(
        conn: &Connection,
        rule: &Rule,
        only: Option<&HashSet<i64>>,
    ) -> CoreResult<HashSet<i64>> {
        Self::split_categorised(conn, rule, only, true)
    }

    /// Left with the rule's category alone: a booking too small to leave both parts an amount, one
    /// the bank has not booked yet (it is split once it is) and one linked to a loan by hand.
    fn split_categorised(
        conn: &Connection,
        rule: &Rule,
        only: Option<&HashSet<i64>>,
        by_user: bool,
    ) -> CoreResult<HashSet<i64>> {
        let mut done = HashSet::new();
        let Some(split) = &rule.split else {
            return Ok(done);
        };
        let ids_json = only.map(serde_json::to_string).transpose()?;
        let ids_sql = if ids_json.is_some() {
            " AND t.id IN (SELECT value FROM json_each(?1))"
        } else {
            ""
        };
        let removed_sql = if by_user { "" } else { " AND t.splits_ms = 0" };
        let rows: Vec<(i64, i64)> = conn
            .prepare(&format!(
                "SELECT t.id, t.amount_cents FROM transactions t JOIN accounts a ON a.id = t.account_id
                  WHERE t.category_source = 'rule' AND t.rule_id = {rule_id}
                    AND abs(t.amount_cents) > {cents}
                    AND t.deleted_ms IS NULL AND a.deleted_ms IS NULL AND a.archived_unix IS NULL
                    AND NOT {PENDING_SQL}{removed_sql}{ids_sql}
                    AND NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id)
                    AND NOT EXISTS (SELECT 1 FROM loan_links l WHERE l.transaction_id = t.id
                                       AND l.part_uuid = '' AND l.source = 'manual')",
                rule_id = rule.id,
                cents = split.amount_cents,
            ))?
            .query_map(params_from_iter(ids_json), |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (id, amount) in rows {
            let Some(off) = split.part_of(amount) else {
                continue;
            };
            let part = |category: i64, amount_cents| TransactionSplitInput {
                uuid: None,
                category_id: (category != 0).then_some(category),
                amount_cents,
                note: String::new(),
            };
            // the rest first, as in the split editor
            let parts = [
                part(rule.category_id, amount - off),
                part(split.category_id, off),
            ];
            crate::planning::store_splits(conn, id, &parts)?;
            // two devices that split the same booking agree on its parts
            crate::planning::derive_split_uuids(conn, id)?;
            if !by_user {
                // the lowest stamp: a split edited by hand on another device wins the merge
                conn.execute("UPDATE transactions SET splits_ms = 1 WHERE id = ?1", [id])?;
            }
            crate::planning::enforce_split_rules_for(conn, id)?;
            done.insert(id);
        }
        Ok(done)
    }
}

#[cfg(test)]
#[path = "split_rules_tests.rs"]
mod tests;
