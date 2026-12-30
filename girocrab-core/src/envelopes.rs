//! Envelope budgeting: every euro on the chosen accounts is assigned to a category, and what is
//! left in a category moves on to the next month.
//!
//! The whole plan is one JSON document under [`PLAN_KEY`] in the encrypted settings, so it needs
//! no table of its own and other versions of the app keep opening the vault. The months are never
//! stored: they are computed from the start month on, so a booking that is categorized later
//! corrects every following month.
//!
//! Devices exchange whole vaults (`docs/SYNC_ABGLEICH.md`): [`merge_attached`] combines the plans
//! of two of them. The newest edit wins, for each amount on its own and for the settings as a
//! whole. Builds without this module keep the document of their own vault and ignore a peer's.
//!
//! Which categories are income follows from their role (`Category.effective_role`); the plan only
//! knows when their money can be assigned.
//!
//! Counted are the bookings that move the balance of an account (`balances::counts_sql`), with
//! their stored amounts. Hence, for every month up to the newest booking:
//! `to_budget + envelopes + overspending + income held for next month = balance of the accounts`.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::dates::now_ms;
use crate::error::{CoreError, CoreResult};
use crate::i18n::tr;
use crate::models::*;
use crate::planning::{stored_effective_sql, sums_condition};
use crate::sync_merge::take_newer;
use crate::vault::Vault;
use crate::vault::balances::{COUNTED_FROM, counts_sql};

const PLAN_KEY: &str = "envelopes.plan";
/// Largest amount of one envelope and of the starting balance: sums stay far from the `i64` limit.
const MAX_CENTS: i64 = 100_000_000_000_000;
/// Months a plan can span.
const MAX_MONTHS: i32 = 1200;

/// Months since year 0, so that months can be counted and compared.
type MonthIndex = i32;

/// The stored document. Categories and accounts are local ids; a merge translates them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Plan {
    settings: Settings,
    /// Edit stamp of `settings`; 0 = none.
    #[serde(default)]
    settings_ms: i64,
    /// `YYYY-MM` → category → what the user set there. An amount set back to 0 stays with its
    /// stamp, so that an older one of another device does not return.
    #[serde(default)]
    months: BTreeMap<String, BTreeMap<i64, Entry>>,
    /// When the plan was last deleted: nothing older counts any more.
    #[serde(default)]
    deleted_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, PartialOrd, Serialize, Deserialize)]
struct Settings {
    /// First month, `YYYY-MM`.
    start: String,
    start_balance_cents: i64,
    accounts: Vec<i64>,
    /// Income category → its money can be assigned from the following month on. Not listed = as the
    /// category above it, else in the same month. Ignored for a category without an income role.
    income: BTreeMap<i64, bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
struct Entry {
    #[serde(default)]
    cents: i64,
    #[serde(default)]
    cents_ms: i64,
    /// Overspending stays in the category, from this month on. `None` = as in the month before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rollover: Option<bool>,
    #[serde(default)]
    rollover_ms: i64,
}

impl Entry {
    fn merge(&mut self, other: Entry) {
        take_newer(
            &mut self.cents,
            &mut self.cents_ms,
            other.cents,
            other.cents_ms,
        );
        take_newer(
            &mut self.rollover,
            &mut self.rollover_ms,
            other.rollover,
            other.rollover_ms,
        );
    }
}

/// Stamp of an edit made now: newer than the value it replaces, also after the clock was set back.
fn stamp(previous: i64) -> i64 {
    now_ms().max(previous + 1)
}

fn month_index(year: i32, month: u32) -> CoreResult<MonthIndex> {
    if !(1..=12).contains(&month) || !(1900..=9998).contains(&year) {
        return Err(CoreError::invalid(tr("Ungültiger Monat.")));
    }
    Ok(year * 12 + month as i32 - 1)
}

fn year_month(index: MonthIndex) -> (i32, u32) {
    (index.div_euclid(12), index.rem_euclid(12) as u32 + 1)
}

fn month_key(index: MonthIndex) -> String {
    let (year, month) = year_month(index);
    format!("{year:04}-{month:02}")
}

fn parse_month_key(key: &str) -> CoreResult<MonthIndex> {
    let parsed = key
        .split_once('-')
        .and_then(|(y, m)| Some((y.parse().ok()?, m.parse().ok()?)));
    let (year, month) = parsed.ok_or_else(|| CoreError::invalid(tr("Ungültiger Monat.")))?;
    month_index(year, month)
}

fn check_amount(cents: i64) -> CoreResult<()> {
    if !(-MAX_CENTS..=MAX_CENTS).contains(&cents) {
        return Err(CoreError::invalid(tr("Der Betrag ist zu groß.")));
    }
    Ok(())
}

/// The stored document of `schema` (`main`, `other`), also after a deletion.
fn read(db: &Connection, schema: &str) -> CoreResult<Option<Plan>> {
    // the schema name is only ever one of the fixed attachment names
    let json: Option<String> = db
        .query_row(
            &format!("SELECT value FROM {schema}.settings WHERE key = ?1"),
            [PLAN_KEY],
            |r| r.get(0),
        )
        .optional()?;
    json.map(|json| {
        serde_json::from_str(&json)
            .map_err(|_| CoreError::invalid(tr("Der Budgetplan ist nicht lesbar.")))
    })
    .transpose()
}

/// The plan in use; `None` = none was set up, or it was deleted.
fn load(db: &Connection) -> CoreResult<Option<Plan>> {
    Ok(read(db, "main")?.filter(|p| p.settings_ms > p.deleted_ms))
}

fn store(db: &Connection, plan: &Plan) -> CoreResult<()> {
    let json = serde_json::to_string(plan)
        .map_err(|_| CoreError::invalid(tr("Der Budgetplan ist nicht lesbar.")))?;
    Vault::set_setting_inner(db, PLAN_KEY, &json)
}

/// Lets the budget count `account` too if it counts `beside`: what was spent there is booked in
/// `account` from now on, and a transfer between the two.
pub(crate) fn count_with(db: &Connection, beside: i64, account: i64) -> CoreResult<()> {
    let Some(mut plan) = load(db)? else {
        return Ok(());
    };
    let accounts = &mut plan.settings.accounts;
    if !accounts.contains(&beside) || accounts.contains(&account) {
        return Ok(());
    }
    accounts.push(account);
    accounts.sort_unstable();
    plan.settings_ms = stamp(plan.settings_ms);
    store(db, &plan)
}

/// Deleted category → the live one it was combined into. Its envelope goes along, like its
/// bookings. Only applied while computing: the document keeps both, or two devices that combine
/// at different times would count an amount twice.
struct Combined(HashMap<i64, i64>);

impl Combined {
    fn load(db: &Connection) -> CoreResult<Self> {
        let mut stmt = db.prepare(
            "SELECT gone.id, target.id FROM categories gone
               JOIN categories target ON target.uuid = gone.merged_into
              WHERE gone.deleted_ms IS NOT NULL",
        )?;
        let targets = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(Self(targets))
    }

    fn resolve(&self, mut id: i64) -> i64 {
        for _ in 0..32 {
            match self.0.get(&id) {
                Some(&next) => id = next,
                None => break,
            }
        }
        id
    }

    fn entries(&self, stored: &BTreeMap<i64, Entry>) -> BTreeMap<i64, Entry> {
        let mut out: BTreeMap<i64, Entry> = BTreeMap::new();
        for (&id, entry) in stored {
            let kept = out.entry(self.resolve(id)).or_default();
            kept.cents += entry.cents;
            if entry.rollover.is_some() {
                take_newer(
                    &mut kept.rollover,
                    &mut kept.rollover_ms,
                    entry.rollover,
                    entry.rollover_ms,
                );
            }
        }
        out
    }

    fn income(&self, stored: &BTreeMap<i64, bool>) -> BTreeMap<i64, bool> {
        let mut out = BTreeMap::new();
        for (&id, &next_month) in stored {
            let target = self.resolve(id);
            // the setting of the remaining category itself wins
            if target == id || !stored.contains_key(&target) {
                out.insert(target, next_month);
            }
        }
        out
    }
}

/// Takes the newer values of the plan in the attached vault `other` over, after its categories were
/// merged. `accounts` translates its account ids.
pub(crate) fn merge_attached(conn: &Connection, accounts: &HashMap<i64, i64>) -> CoreResult<()> {
    // an unreadable plan (a later format) must not stop the sync of everything else
    let (Ok(own), Ok(Some(mut other))) = (read(conn, "main"), read(conn, "other")) else {
        return Ok(());
    };
    // By uuid, a deleted category to its own row: the map of the category merge leads to the
    // category it was combined into, whose own amount would then be replaced instead of added to.
    let categories: HashMap<i64, i64> = conn
        .prepare(
            "SELECT o.id, m.id FROM other.categories o JOIN main.categories m ON m.uuid = o.uuid",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let before = own.clone();
    let mut plan = own.unwrap_or_default();

    other.settings.accounts = other
        .settings
        .accounts
        .iter()
        .filter_map(|id| accounts.get(id).copied())
        .collect();
    other.settings.accounts.sort_unstable();
    other.settings.accounts.dedup();
    other.settings.income = other
        .settings
        .income
        .iter()
        .filter_map(|(id, &next_month)| Some((*categories.get(id)?, next_month)))
        .collect();
    take_newer(
        &mut plan.settings,
        &mut plan.settings_ms,
        other.settings,
        other.settings_ms,
    );
    for (month, entries) in other.months {
        let own = plan.months.entry(month).or_default();
        for (id, entry) in entries {
            if let Some(&id) = categories.get(&id) {
                own.entry(id).or_default().merge(entry);
            }
        }
    }
    plan.deleted_ms = plan.deleted_ms.max(other.deleted_ms);
    plan.drop_deleted();
    // unchanged = no write: a write would make the other device sync again, and so on
    if before.as_ref() != Some(&plan) {
        store(conn, &plan)?;
    }
    Ok(())
}

impl Plan {
    /// Removes what is older than the last deletion of the plan.
    fn drop_deleted(&mut self) {
        let deleted = self.deleted_ms;
        if self.settings_ms <= deleted {
            self.settings = Settings::default();
            self.settings_ms = 0;
        }
        for entries in self.months.values_mut() {
            for entry in entries.values_mut() {
                if entry.cents_ms <= deleted {
                    (entry.cents, entry.cents_ms) = (0, 0);
                }
                if entry.rollover_ms <= deleted {
                    (entry.rollover, entry.rollover_ms) = (None, 0);
                }
            }
            entries.retain(|_, entry| *entry != Entry::default());
        }
        self.months.retain(|_, entries| !entries.is_empty());
    }
}

/// One category in the order of the tree.
struct Node {
    id: i64,
    parent: Option<usize>,
    depth: u32,
    has_children: bool,
    name: String,
    sf_symbol: String,
    color_hex: String,
    /// Income by its role; `Some(true)` = for the next month (own setting or that of the closest
    /// income category above).
    income: Option<bool>,
}

fn tree(db: &Connection, income: &BTreeMap<i64, bool>) -> CoreResult<Vec<Node>> {
    let roles = Vault::category_roles(db)?;
    let mut rows = Vault::category_rows(db)?;
    rows.sort_by(|a, b| a.5.cmp(&b.5).then_with(|| a.2.cmp(&b.2)));
    let known: std::collections::HashSet<i64> = rows.iter().map(|r| r.0).collect();
    let mut children: HashMap<Option<i64>, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        // a category whose parent is gone stands at the top level instead of getting lost
        let parent = r.1.filter(|p| known.contains(p));
        children.entry(parent).or_default().push(i);
    }
    let mut nodes: Vec<Node> = Vec::with_capacity(rows.len());
    let mut stack: Vec<(usize, Option<usize>)> = children
        .get(&None)
        .into_iter()
        .flatten()
        .rev()
        .map(|&i| (i, None))
        .collect();
    while let Some((i, parent)) = stack.pop() {
        let r = &rows[i];
        let above = parent.map(|p| &nodes[p]);
        let earns = roles
            .get(&r.0)
            .is_some_and(|(role, _)| matches!(role, CategoryRole::Income | CategoryRole::Salary));
        let node = Node {
            id: r.0,
            parent,
            // an income category has no row: what is spent below it moves up to its place
            depth: above.map_or(0, |p| p.depth + u32::from(p.income.is_none())),
            has_children: false,
            name: r.2.clone(),
            sf_symbol: r.3.clone(),
            color_hex: r.4.clone(),
            income: earns.then(|| {
                let own = income.get(&r.0).copied();
                own.or_else(|| above?.income).unwrap_or(false)
            }),
        };
        nodes.push(node);
        let at = nodes.len() - 1;
        for &child in children.get(&Some(rows[i].0)).into_iter().flatten().rev() {
            stack.push((child, Some(at)));
        }
    }
    for i in 0..nodes.len() {
        // income categories are no envelopes: they do not make their parent a group
        if let (Some(p), None) = (nodes[i].parent, nodes[i].income) {
            nodes[p].has_children = true;
        }
    }
    Ok(nodes)
}

/// Month → category → sum of the counted bookings, from the start month on.
type Sums = HashMap<String, HashMap<Option<i64>, i64>>;

fn sums(db: &Connection, settings: &Settings) -> CoreResult<Sums> {
    let mut out = Sums::new();
    if settings.accounts.is_empty() {
        return Ok(out);
    }
    let ids = settings
        .accounts
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    // budgets are amounts in EUR: other currencies are never added to them (#1049)
    let condition = format!(
        "{} AND t.booking_date >= ?1 AND t.id IN (SELECT t.id {COUNTED_FROM}
            WHERE t.account_id IN ({ids}) AND {})",
        sums_condition(0),
        counts_sql()
    );
    // the tree holds live categories only: a booking still pointing to a deleted one has none
    let mut stmt = db.prepare(&format!(
        "SELECT substr(e.booking_date, 1, 7), c.id, SUM(e.amount_cents)
           FROM {} e LEFT JOIN categories c ON c.id = e.category_id AND c.deleted_ms IS NULL
          GROUP BY 1, 2",
        stored_effective_sql("", &condition)
    ))?;
    let rows = stmt.query_map([format!("{}-01", settings.start)], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    for row in rows {
        let (month, category, cents): (String, Option<i64>, i64) = row?;
        *out.entry(month).or_default().entry(category).or_default() += cents;
    }
    Ok(out)
}

/// What one month hands to the next.
struct Carry {
    /// Not assigned yet (negative: assigned too much); the starting balance in the first month.
    to_budget: i64,
    /// Income of the month before that was held back.
    income: i64,
    /// Overspending that the unassigned money has to cover.
    overspent: i64,
    envelopes: HashMap<i64, i64>,
    rollover: HashMap<i64, bool>,
}

fn compute_month(
    index: MonthIndex,
    nodes: &[Node],
    sums: &HashMap<Option<i64>, i64>,
    entries: &BTreeMap<i64, Entry>,
    carry: Carry,
) -> (EnvelopeMonth, Carry) {
    let mut income = carry.income;
    let mut next = Carry {
        to_budget: 0,
        income: 0,
        overspent: 0,
        envelopes: HashMap::new(),
        rollover: HashMap::new(),
    };
    // own amounts of every category, then the sums of the groups on top
    let mut own: Vec<Option<EnvelopeRow>> = Vec::with_capacity(nodes.len());
    for node in nodes {
        let booked = sums.get(&Some(node.id)).copied().unwrap_or(0);
        if let Some(next_month) = node.income {
            *(if next_month {
                &mut next.income
            } else {
                &mut income
            }) += booked;
            own.push(None);
            continue;
        }
        let entry = entries.get(&node.id).copied().unwrap_or_default();
        let rolls = entry
            .rollover
            .or_else(|| carry.rollover.get(&node.id).copied())
            .unwrap_or(false);
        next.rollover.insert(node.id, rolls);
        let balance = entry.cents + booked + carry.envelopes.get(&node.id).copied().unwrap_or(0);
        if balance > 0 || rolls {
            next.envelopes.insert(node.id, balance);
        } else {
            next.overspent += balance;
        }
        own.push(Some(EnvelopeRow {
            category_id: node.id,
            name: node.name.clone(),
            sf_symbol: node.sf_symbol.clone(),
            color_hex: node.color_hex.clone(),
            depth: node.depth,
            is_group: false,
            budgeted_cents: entry.cents,
            activity_cents: booked,
            balance_cents: balance,
            rolls_overspending: rolls,
        }));
    }
    let mut totals = own.clone();
    for i in (0..nodes.len()).rev() {
        // children come after their parent, so their sums are complete here
        let Some((budgeted, activity, balance)) = totals[i]
            .as_ref()
            .map(|r| (r.budgeted_cents, r.activity_cents, r.balance_cents))
        else {
            continue;
        };
        if let Some(parent) = nodes[i].parent.and_then(|p| totals[p].as_mut()) {
            parent.budgeted_cents += budgeted;
            parent.activity_cents += activity;
            parent.balance_cents += balance;
        }
    }
    let (mut budgeted, mut activity, mut balance) = (0, 0, 0);
    let mut rows = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let (Some(own), Some(total)) = (&own[i], &totals[i]) else {
            continue;
        };
        budgeted += own.budgeted_cents;
        activity += own.activity_cents;
        balance += own.balance_cents;
        if !node.has_children {
            rows.push(own.clone());
            continue;
        }
        rows.push(EnvelopeRow {
            is_group: true,
            rolls_overspending: false,
            ..total.clone()
        });
        // money directly in the group gets an envelope of its own below it
        if own.budgeted_cents != 0 || own.activity_cents != 0 || own.balance_cents != 0 {
            rows.push(EnvelopeRow {
                depth: node.depth + 1,
                ..own.clone()
            });
        }
    }
    let uncategorized = sums.get(&None).copied().unwrap_or(0);
    let to_budget = carry.to_budget + income + carry.overspent + uncategorized - budgeted;
    next.to_budget = to_budget;
    let (year, month) = year_month(index);
    let result = EnvelopeMonth {
        year,
        month,
        carried_cents: carry.to_budget,
        income_cents: income,
        overspent_cents: carry.overspent,
        uncategorized_cents: uncategorized,
        budgeted_cents: budgeted,
        activity_cents: activity,
        balance_cents: balance,
        to_budget_cents: to_budget,
        held_cents: next.income,
        rows,
    };
    (result, next)
}

#[uniffi::export]
impl Vault {
    /// The settings of the envelope budget; `None` = none has been set up.
    pub fn envelope_settings(&self) -> Result<Option<EnvelopeSettings>, CoreError> {
        let db = self.db()?;
        let Some(Plan { settings, .. }) = load(&db)? else {
            return Ok(None);
        };
        let (start_year, start_month) = year_month(parse_month_key(&settings.start)?);
        let income = Combined::load(&db)?.income(&settings.income);
        Ok(Some(EnvelopeSettings {
            start_year,
            start_month,
            start_balance_cents: settings.start_balance_cents,
            account_ids: settings.accounts,
            income: income
                .into_iter()
                .map(|(category_id, next_month)| EnvelopeIncome {
                    category_id,
                    next_month,
                })
                .collect(),
        }))
    }

    /// Sets the envelope budget up or changes its settings; assigned amounts stay.
    pub fn save_envelope_settings(&self, settings: EnvelopeSettings) -> Result<(), CoreError> {
        let start = month_index(settings.start_year, settings.start_month)?;
        check_amount(settings.start_balance_cents)?;
        if settings.account_ids.is_empty() {
            return Err(CoreError::invalid(tr("Wählen Sie mindestens ein Konto.")));
        }
        let db = self.db()?;
        let mut plan = read(&db, "main")?.unwrap_or_default();
        let mut accounts = settings.account_ids;
        accounts.sort_unstable();
        accounts.dedup();
        plan.settings = Settings {
            start: month_key(start),
            start_balance_cents: settings.start_balance_cents,
            accounts,
            income: settings
                .income
                .iter()
                .map(|i| (i.category_id, i.next_month))
                .collect(),
        };
        plan.settings_ms = stamp(plan.settings_ms.max(plan.deleted_ms));
        store(&db, &plan)
    }

    /// Removes the envelope budget with every assigned amount, on every synced device.
    pub fn delete_envelope_plan(&self) -> Result<(), CoreError> {
        let db = self.db()?;
        let Some(mut plan) = load(&db)? else {
            return Ok(());
        };
        let newest = plan
            .months
            .values()
            .flat_map(BTreeMap::values)
            .map(|e| e.cents_ms.max(e.rollover_ms))
            .fold(plan.settings_ms, i64::max);
        plan.deleted_ms = stamp(newest);
        plan.drop_deleted();
        store(&db, &plan)
    }

    /// Balance of the accounts (EUR) at the start of a month: the starting balance to suggest.
    pub fn envelope_start_balance(
        &self,
        year: i32,
        month: u32,
        account_ids: Vec<i64>,
    ) -> Result<i64, CoreError> {
        let first_day = format!("{}-01", month_key(month_index(year, month)?));
        let ids: Vec<i64> = self
            .list_accounts()?
            .into_iter()
            .filter(|a| account_ids.contains(&a.id))
            .filter(|a| a.currency.is_empty() || a.currency.eq_ignore_ascii_case("EUR"))
            .map(|a| a.id)
            .collect();
        let mut sum = 0;
        for id in ids {
            // each account on its own: their histories begin on different days
            let history = self.balance_history(vec![id], 0)?;
            sum += history
                .iter()
                .rev()
                .find(|d| d.date < first_day)
                .or_else(|| history.first())
                .map_or(0, |d| d.balance_cents);
        }
        Ok(sum)
    }

    /// `count` months from the given one on. Months before the start of the budget are left out.
    pub fn envelope_months(
        &self,
        year: i32,
        month: u32,
        count: u32,
    ) -> Result<Vec<EnvelopeMonth>, CoreError> {
        let first = month_index(year, month)?;
        let last = first + count.clamp(1, 12) as i32 - 1;
        let db = self.db()?;
        let Some(plan) = load(&db)? else {
            return Ok(Vec::new());
        };
        let start = parse_month_key(&plan.settings.start)?;
        if last - start > MAX_MONTHS {
            return Err(CoreError::invalid(tr("Ungültiger Monat.")));
        }
        let combined = Combined::load(&db)?;
        let nodes = tree(&db, &combined.income(&plan.settings.income))?;
        let sums = sums(&db, &plan.settings)?;
        let (no_sums, no_entries) = (HashMap::new(), BTreeMap::new());
        let mut carry = Carry {
            to_budget: plan.settings.start_balance_cents,
            income: 0,
            overspent: 0,
            envelopes: HashMap::new(),
            rollover: HashMap::new(),
        };
        let mut out = Vec::new();
        for index in start..=last {
            let key = month_key(index);
            let (month, next) = compute_month(
                index,
                &nodes,
                sums.get(&key).unwrap_or(&no_sums),
                &combined.entries(plan.months.get(&key).unwrap_or(&no_entries)),
                carry,
            );
            carry = next;
            if index >= first {
                out.push(month);
            }
        }
        Ok(out)
    }

    /// Assigns an amount to a category for one month (0 = none; negative takes money out again).
    pub fn set_envelope_amount(
        &self,
        year: i32,
        month: u32,
        category_id: i64,
        cents: i64,
    ) -> Result<(), CoreError> {
        check_amount(cents)?;
        self.edit_envelope(year, month, category_id, |entry, combined| {
            let ms = entry.cents_ms;
            (entry.cents, entry.cents_ms) = (if combined { 0 } else { cents }, stamp(ms));
        })
    }

    /// Whether overspending stays in the category from this month on, instead of reducing the
    /// money left to assign in the following month.
    pub fn set_envelope_rollover(
        &self,
        year: i32,
        month: u32,
        category_id: i64,
        rolls_overspending: bool,
    ) -> Result<(), CoreError> {
        self.edit_envelope(year, month, category_id, |entry, _| {
            let ms = entry.rollover_ms;
            (entry.rollover, entry.rollover_ms) = (Some(rolls_overspending), stamp(ms));
        })
    }
}

impl Vault {
    /// Runs `edit` on the entry of the category and, with `true`, on those of the categories
    /// combined into it: their amounts are part of the figure the user sees and replaces.
    fn edit_envelope(
        &self,
        year: i32,
        month: u32,
        category_id: i64,
        edit: impl Fn(&mut Entry, bool),
    ) -> CoreResult<()> {
        let index = month_index(year, month)?;
        let db = self.db()?;
        let mut plan = load(&db)?
            .ok_or_else(|| CoreError::invalid(tr("Es ist kein Budgetplan eingerichtet.")))?;
        if index < parse_month_key(&plan.settings.start)? {
            return Err(CoreError::invalid(tr("Ungültiger Monat.")));
        }
        let combined = Combined::load(&db)?;
        let entries = plan.months.entry(month_key(index)).or_default();
        entries.entry(category_id).or_default();
        for (&id, entry) in entries.iter_mut() {
            if combined.resolve(id) == category_id {
                edit(entry, id != category_id);
            }
        }
        store(&db, &plan)
    }
}

#[cfg(test)]
mod tests;
