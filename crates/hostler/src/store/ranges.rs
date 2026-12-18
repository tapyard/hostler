//! Ranges rows (P8a H1b; schema 7): pools, issued and burned ports, allocations and imports.
//! Every write is one immediate transaction; the maths is `crate::ranges::pools`'.
//!
//! Storage notes:
//! - `range_issued.value` and `range_pools.high_water` hold ports only (at most 65535);
//! - block values stay text (inside `slots_json`, `bounds_json` and `reserved_json`), so a
//!   value above `i64::MAX` never meets SQLite's signed integers;
//! - `range_pools.size` is a u64 stored bit for bit in the signed column (`u64_to_sql`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Store;
use crate::contract::HostlerError;
use crate::contract::ranges::{
    RangeAllocation, RangeDecl, RangeDefinedBy, RangeImportManifest, RangeImportRecord, RangePool,
    RangePoolDefinition, RangePoolKind, RangeReassignOutcome, RangeRun, RangeSlotValue, errors,
};
use crate::project::display_path;
use crate::ranges::pools::{self, Shape};
use crate::ranges::problems::short;
use crate::ranges::values::parse_port;
use crate::ranges::{
    IdentifiedWorkspace, MAX_IMPORT_RECORD_BYTES, Problems, bad_definition, bad_request,
    check_slots, import_refused, internal, invalid_decls, valid_name,
};

type Res<T> = Result<T, HostlerError>;

/// Store failures become `internal`; refusals are built by the callers.
trait Db<T> {
    fn db(self) -> Res<T>;
}

impl<T, E: Into<anyhow::Error>> Db<T> for Result<T, E> {
    fn db(self) -> Res<T> {
        self.map_err(|e| internal(e.into()))
    }
}

fn text(e: String) -> HostlerError {
    internal(anyhow::anyhow!(e))
}

#[derive(Serialize, Deserialize)]
struct Bounds {
    from: String,
    to: String,
}

/// `range_imports.created_json`: exactly what the import created, which undo compares.
#[derive(Serialize, Deserialize)]
struct Created {
    pools: Vec<RangePoolDefinition>,
    allocations: Vec<RangeAllocation>,
    burned: u64,
    /// Each created pool's stored row right after the import (HR-2).
    rows: Vec<PoolStored>,
}

/// Every persisted column of a `range_pools` row, as text and numbers (HR-2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PoolStored {
    name: String,
    kind: String,
    bounds_json: String,
    size: Option<i64>,
    reserved_json: String,
    high_water: Option<i64>,
    defined_by: String,
    import_id: Option<String>,
}

/// A stored pool with its parsed shape and the highest port issued or burned in it.
struct PoolRow {
    pool: RangePool,
    shape: Shape,
}

pub(crate) fn u64_to_sql(value: u64) -> i64 {
    value as i64
}

pub(crate) fn u64_from_sql(value: i64) -> u64 {
    value as u64
}

const POOLS: &str = "SELECT p.name, p.kind, p.bounds_json, p.size, p.reserved_json, \
     p.defined_by, p.import_id, (SELECT MAX(i.value) FROM range_issued i WHERE i.pool = p.name) \
     FROM range_pools p";

const ALLOCATIONS: &str = "SELECT a.workspace_id, COALESCE(w.path, ''), a.range_name, a.pool, \
     a.slots_json, a.generation, a.allocated_at_ms, a.import_id FROM range_allocations a \
     LEFT JOIN workspaces w ON w.id = a.workspace_id";

impl Store {
    /// Every pool, by name.
    pub fn range_pools(&self) -> Res<Vec<RangePool>> {
        Ok(load_pools(&self.conn)?
            .into_values()
            .map(|row| row.pool)
            .collect())
    }

    /// Every allocation (`None`), or one workspace's, ordered by workspace path and range.
    pub fn range_allocations(&self, workspace_id: Option<&str>) -> Res<Vec<RangeAllocation>> {
        allocations_in(&self.conn, workspace_id)
    }

    /// Every allocation, by workspace id, read in one statement (`workspace.list`'s join).
    pub fn range_allocations_by_workspace(&self) -> Res<BTreeMap<String, Vec<RangeAllocation>>> {
        let mut out: BTreeMap<String, Vec<RangeAllocation>> = BTreeMap::new();
        for allocation in allocations_in(&self.conn, None)? {
            out.entry(allocation.workspace_id.clone())
                .or_default()
                .push(allocation);
        }
        Ok(out)
    }

    /// A workspace's allocations and every pool, in one read transaction.
    pub fn ranges_read(
        &self,
        workspace_id: Option<&str>,
    ) -> Res<(Vec<RangeAllocation>, Vec<RangePool>)> {
        let tx = self.conn.unchecked_transaction().db()?;
        let allocations = match workspace_id {
            Some(id) => allocations_in(&tx, Some(id))?,
            None => Vec::new(),
        };
        let pools = pool_list(&tx)?;
        tx.commit().db()?;
        Ok((allocations, pools))
    }

    /// `workspace forget`'s part (H2 calls `release_workspace_ranges` inside its own
    /// transaction): ends every allocation of the workspace. Ports stay in `range_issued`, so
    /// they are retired for good; blocks are free again.
    pub fn release_workspace_ranges(&self, workspace_id: &str) -> Res<Vec<RangeAllocation>> {
        let tx = self.immediate_tx().db()?;
        let released = release_workspace_ranges(&tx, workspace_id).db()?;
        tx.commit().db()?;
        Ok(released)
    }

    /// `ranges.ensure`'s transaction: the workspace's whole declared set, or nothing.
    pub fn ranges_ensure(
        &self,
        workspace_id: &str,
        path: &str,
        declared: &[RangeDecl],
        now_ms: i64,
    ) -> Res<(Vec<RangeAllocation>, Vec<RangePool>)> {
        let tx = self.immediate_tx().db()?;
        let workspace_path = check_workspace(&tx, workspace_id, path)?;
        let pools = load_pools(&tx)?;
        let existing: BTreeMap<String, RangeAllocation> = allocations_in(&tx, Some(workspace_id))?
            .into_iter()
            .map(|allocation| (allocation.range.clone(), allocation))
            .collect();

        // Every check before the first write: a refusal names the first missing pool, or every
        // misfit declaration.
        let mut misfits = Vec::new();
        for decl in declared {
            let pool = pools
                .get(&decl.pool)
                .ok_or_else(|| errors::pool_missing(&decl.pool))?;
            misfits.extend(misfit(decl, pool));
        }
        if !misfits.is_empty() {
            return Err(invalid_decls(&misfits));
        }
        for decl in declared {
            if let Some(have) = existing.get(&decl.name) {
                if have.pool != decl.pool {
                    return Err(pool_changed(&decl.name, &have.pool, &decl.pool));
                }
                if !same_slot_set(&have.slots, &decl.slots) {
                    return Err(errors::slots_changed(&decl.name));
                }
            }
        }

        for decl in declared.iter().filter(|d| !existing.contains_key(&d.name)) {
            let slots = allocate(&tx, &pools[&decl.pool], &decl.slots)?;
            insert_allocation(
                &tx,
                &RangeAllocation {
                    workspace_id: workspace_id.to_owned(),
                    workspace_path: workspace_path.clone(),
                    range: decl.name.clone(),
                    pool: decl.pool.clone(),
                    slots,
                    generation: 1,
                    allocated_at_ms: now_ms,
                    import_id: None,
                },
            )?;
        }
        let allocations = allocations_in(&tx, Some(workspace_id))?;
        let pools = pool_list(&tx)?;
        tx.commit().db()?;
        Ok((allocations, pools))
    }

    /// `ranges.reassign`'s transaction.
    pub fn ranges_reassign(
        &self,
        workspace_id: &str,
        path: &str,
        decl: &RangeDecl,
        now_ms: i64,
    ) -> Res<RangeReassignOutcome> {
        let tx = self.immediate_tx().db()?;
        let workspace_path = check_workspace(&tx, workspace_id, path)?;
        let pools = load_pools(&tx)?;
        let pool = pools
            .get(&decl.pool)
            .ok_or_else(|| errors::pool_missing(&decl.pool))?;
        let problems = misfit(decl, pool);
        if !problems.is_empty() {
            return Err(invalid_decls(&problems));
        }
        let old = allocation(&tx, workspace_id, &decl.name)?.ok_or_else(|| {
            bad_request(format!(
                "this workspace has no allocation for range {}; `hostler ranges ensure` \
                 allocates it",
                decl.name
            ))
        })?;
        delete_allocation(&tx, workspace_id, &decl.name)?;
        let slots = allocate(&tx, pool, &decl.slots)?;
        let allocation = RangeAllocation {
            workspace_id: workspace_id.to_owned(),
            workspace_path,
            range: decl.name.clone(),
            pool: decl.pool.clone(),
            slots,
            generation: old.generation + 1,
            allocated_at_ms: now_ms,
            import_id: None,
        };
        insert_allocation(&tx, &allocation)?;
        tx.commit().db()?;
        Ok(RangeReassignOutcome {
            allocation,
            retired: old.slots,
        })
    }

    /// `ranges.pool_define`'s and `ranges.pool_set`'s transaction: the change is resolved,
    /// validated against everything the pool holds, and written inside one immediate
    /// transaction, so a concurrent change is either seen or waited for (R1 H1b-2).
    pub fn ranges_pool_change(
        &self,
        change: PoolChange<'_>,
        evict: &[String],
    ) -> Res<(RangePool, Vec<RangeAllocation>)> {
        let tx = self.immediate_tx().db()?;
        let pools = load_pools(&tx)?;
        let (definition, shape) = match change {
            PoolChange::Define { definition, shape } => (definition.clone(), shape.clone()),
            PoolChange::Bounds { name, from, to } => {
                // The pool as it is now: its kind, size and reserved runs stay; a pool that is
                // gone is never recreated by a bounds change.
                let existing = pools.get(name).ok_or_else(|| errors::pool_missing(name))?;
                let definition = RangePoolDefinition {
                    from: from.to_owned(),
                    to: to.to_owned(),
                    ..existing.pool.definition.clone()
                };
                let shape = pools::shape(&definition).map_err(|p| bad_definition(&p))?;
                (definition, shape)
            }
        };
        let (definition, shape) = (&definition, &shape);
        let name = definition.name.as_str();
        if let Some(existing) = pools.get(name) {
            if existing.pool.definition == *definition && evict.is_empty() {
                return Ok((existing.pool.clone(), Vec::new()));
            }
            if existing.pool.definition.kind != definition.kind {
                return Err(errors::conflict(
                    format!(
                        "the pool {name} exists with another kind; a pool's kind never changes"
                    ),
                    &[format!("pool {name}: kind differs")],
                    &errors::define_command(name),
                ));
            }
        }
        let live = allocations_where(&tx, "WHERE a.pool = ?1", &[&name])?;
        let mut problems = Vec::new();
        let mut evicted = Vec::new();
        match shape {
            Shape::Ports { from, to } => {
                if !evict.is_empty() {
                    return Err(bad_request(
                        "ports are never evicted; `hostler ranges reassign <range>` retires a \
                         workspace's ports"
                            .into(),
                    ));
                }
                if let Some(problem) = ports_shrink_problem(&tx, name, *to)? {
                    problems.push(problem);
                }
                for allocation in &live {
                    for value in &allocation.slots {
                        let port = parse_port(&value.value).map_err(text)?;
                        if port < *from || port > *to {
                            problems.push(format!(
                                "{}: port {port} falls outside {from}-{to}",
                                label(allocation)
                            ));
                        }
                    }
                }
            }
            Shape::Block(block) => {
                // Each path names exactly one registered workspace, resolved here against every
                // row; its allocations in this pool are freed once (R1 H1b-1).
                let ids = evict_ids(&tx, name, evict, &live, &mut problems)?;
                evicted.extend(
                    live.iter()
                        .filter(|a| ids.contains(&a.workspace_id))
                        .cloned(),
                );
                let mut held = Vec::new();
                for allocation in live.iter().filter(|a| !evicted.contains(a)) {
                    for value in &allocation.slots {
                        match block.parse_slot(value) {
                            Err(e) => problems.push(format!("{}: {e}", label(allocation))),
                            Ok(span) => match block.misfit(span) {
                                Some(why) => problems.push(format!(
                                    "{}: {} would be {why}",
                                    label(allocation),
                                    value.value
                                )),
                                None => held.push((span, label(allocation))),
                            },
                        }
                    }
                }
                held.sort();
                for pair in held.windows(2) {
                    if pools::overlap(pair[0].0, pair[1].0) {
                        problems.push(format!("{} would overlap {}", pair[1].1, pair[0].1));
                    }
                }
            }
        }
        if !problems.is_empty() {
            let recovery = match shape {
                Shape::Ports { .. } => {
                    "hostler ranges pool set ports <A-B> with bounds that keep every issued port \
                     and live allocation"
                        .to_string()
                }
                Shape::Block(_) => format!(
                    "{} --evict <workspace path> (a person confirms each eviction)",
                    errors::define_command(name)
                ),
            };
            return Err(errors::conflict(
                format!(
                    "the change of pool {name} conflicts with what it holds; nothing was changed"
                ),
                &problems,
                &recovery,
            ));
        }

        for allocation in &evicted {
            delete_allocation(&tx, &allocation.workspace_id, &allocation.range)?;
        }
        write_pool(&tx, definition, RangeDefinedBy::Person, None)?;
        let pool = load_pools(&tx)?
            .remove(name)
            .map(|row| row.pool)
            .ok_or_else(|| internal(anyhow::anyhow!("the pool {name} was not written")))?;
        tx.commit().db()?;
        Ok((pool, evicted))
    }

    /// `ranges.import`'s transaction. `shapes` holds the manifest's pool definitions that
    /// passed their own checks; `problems` the ones that did not (the whole import is refused
    /// with them and with every problem found here).
    pub fn ranges_import(
        &self,
        manifest: &RangeImportManifest,
        shapes: &BTreeMap<String, Shape>,
        mut problems: Problems,
        identified: &BTreeMap<String, IdentifiedWorkspace>,
        now_ms: i64,
        before_commit: &dyn Fn() -> Res<()>,
    ) -> Res<RangeImportRecord> {
        let sha = manifest_sha256(manifest)?;
        let tx = self.immediate_tx().db()?;
        if let Some(mut record) = standing_import(&tx, &sha)? {
            record.already_imported = true;
            return Ok(record);
        }
        let existing = load_pools(&tx)?;

        let mut defined: BTreeMap<&str, &RangePoolDefinition> = BTreeMap::new();
        for definition in &manifest.pools {
            let name = definition.name.as_str();
            if defined.insert(name, definition).is_some() {
                problems.push(format!("pool {name}: listed twice"));
            }
            if let Some(row) = existing.get(name) {
                problems.push(format!(
                    "pool {name}: already exists ({}, defined by {}); the import never changes \
                     an existing pool",
                    pools::describe(&row.pool.definition),
                    match row.pool.defined_by {
                        RangeDefinedBy::Person => "a person",
                        RangeDefinedBy::Import => "an import",
                    }
                ));
            }
        }
        let shape_of = |pool: &str| shapes.get(pool).filter(|_| defined.contains_key(pool));
        // A ports pool never ends below a port issued or burned before, an undone import's
        // burns included (R1 H1b-3).
        for definition in &manifest.pools {
            if let Some(Shape::Ports { to, .. }) = shape_of(&definition.name)
                && let Some(problem) = ports_shrink_problem(&tx, &definition.name, *to)?
            {
                problems.push(format!("pool {}: {problem}", definition.name));
            }
        }
        // The id now, so the record's size is known before any write (R1 H1b-5).
        let id = uuid::Uuid::new_v4().to_string();

        // The burn set: ports only, inside a ports pool this manifest defines.
        let mut burn: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
        for run in &manifest.burn {
            let label = format!("burn {} {}..{}", run.pool, short(&run.from), short(&run.to));
            match shape_of(&run.pool) {
                Some(Shape::Ports { from, to }) => {
                    match (parse_port(&run.from), parse_port(&run.to)) {
                        (Ok(start), Ok(end)) if start <= end && start >= *from && end <= *to => {
                            burn.entry(run.pool.clone())
                                .or_default()
                                .extend(start..=end);
                        }
                        (Ok(start), Ok(end)) if start <= end => {
                            problems.push(format!("{label}: outside the pool {from}-{to}"))
                        }
                        (Ok(_), Ok(_)) => {
                            problems.push(format!("{label}: its start is above its end"))
                        }
                        (Err(e), _) | (_, Err(e)) => problems.push(format!("{label}: {e}")),
                    }
                }
                Some(Shape::Block(_)) => {
                    problems.push(format!("{label}: only ports are burned, not a block pool"))
                }
                None => problems.push(format!("{label}: names no pool this manifest defines")),
            }
        }

        // Every port an earlier import (standing or undone) bound, with its owner (HR-1).
        let prior = prior_port_bindings(&tx)?;

        // The bindings: registered workspaces, values that are free, aligned and consecutive.
        let mut paths = BTreeSet::new();
        let mut ids: BTreeMap<String, String> = BTreeMap::new();
        let mut ports_bound: BTreeMap<(String, u64), String> = BTreeMap::new();
        let mut blocks_bound: Vec<(String, (u64, u64), String)> = Vec::new();
        let mut planned: Vec<RangeAllocation> = Vec::new();
        for binding in &manifest.bindings {
            let path = binding.path.as_str();
            // Every label quotes the path cut short (HR-9).
            let shown = short(path);
            if !paths.insert(display_path(Path::new(path))) {
                problems.push(format!("{shown}: listed twice"));
                continue;
            }
            let Some(workspace) = identified.get(path) else {
                problems.push(format!(
                    "{shown}: not a registered workspace (unregistered, copied or forgotten); \
                     run `hostler workspace --json` in that checkout first"
                ));
                continue;
            };
            let workspace_path = match import_row(&tx, workspace, path)? {
                Ok(stored) => stored,
                Err(problem) => {
                    problems.push(problem);
                    continue;
                }
            };
            if let Some(other) = ids.insert(workspace.id.clone(), shown.clone()) {
                problems.push(format!("{shown}: the same workspace as {other}"));
                continue;
            }
            let have: BTreeSet<String> = allocations_in(&tx, Some(&workspace.id))?
                .into_iter()
                .map(|a| a.range)
                .collect();
            let mut ranges_seen = BTreeSet::new();
            for values in &binding.ranges {
                if !valid_name(&values.range) {
                    problems.push(format!("{shown}: a range name is not valid"));
                    continue;
                }
                let label = format!("{shown}: range {}", values.range);
                let before = problems.len();
                if !ranges_seen.insert(values.range.as_str()) {
                    problems.push(format!("{label}: listed twice"));
                }
                if have.contains(&values.range) {
                    problems.push(format!(
                        "{label}: the workspace already has an allocation for it"
                    ));
                }
                let names: Vec<String> = values.slots.iter().map(|v| v.slot.clone()).collect();
                problems.extend(check_slots(&label, &names));
                let Some(shape) = shape_of(&values.pool) else {
                    problems.push(format!(
                        "{label}: pool {} is not one this manifest defines",
                        values.pool
                    ));
                    continue;
                };
                let mut slots = Vec::new();
                match shape {
                    Shape::Ports { .. } => {
                        let burned = burn.get(&values.pool);
                        let mut previous: Option<u64> = None;
                        for value in &values.slots {
                            let port = match parse_port(&value.value) {
                                Ok(port) => port,
                                Err(e) => {
                                    problems.push(format!("{label}: {e}"));
                                    continue;
                                }
                            };
                            if value.last.is_some() {
                                problems.push(format!("{label}: a port has no last value"));
                            }
                            if previous.is_some_and(|p| p + 1 != port) {
                                problems.push(format!(
                                    "{label}: the ports are not consecutive in slot order"
                                ));
                            }
                            previous = Some(port);
                            if !burned.is_some_and(|set| set.contains(&port)) {
                                problems
                                    .push(format!("{label}: port {port} is not in the burn set"));
                            }
                            // A port issued before this import binds again only as an earlier
                            // import bound it: the same workspace id, range and slot (HR-1).
                            if issued_already(&tx, &values.pool, port)?
                                && !prior
                                    .get(&(values.pool.clone(), port))
                                    .is_some_and(|owners| {
                                        owners.contains(&(
                                            workspace.id.clone(),
                                            values.range.clone(),
                                            value.slot.clone(),
                                        ))
                                    })
                            {
                                problems.push(format!(
                                    "{label}: port {port} was issued before; only an exact replay \
                                     of an earlier import's binding (this workspace, range {}, \
                                     slot {}) may bind it again",
                                    values.range,
                                    short(&value.slot)
                                ));
                            }
                            if let Some(other) =
                                ports_bound.insert((values.pool.clone(), port), shown.clone())
                            {
                                problems
                                    .push(format!("{label}: port {port} is bound to {other} too"));
                            }
                            slots.push(RangeSlotValue {
                                slot: value.slot.clone(),
                                value: port.to_string(),
                                last: None,
                            });
                        }
                    }
                    Shape::Block(block) => {
                        if values.slots.len() != 1 {
                            problems.push(format!("{label}: a block pool takes exactly one slot"));
                        }
                        for value in values.slots.iter().take(1) {
                            let start = match block.format.parse(&value.value) {
                                Ok(start) => start,
                                Err(e) => {
                                    problems.push(format!("{label}: {e}"));
                                    continue;
                                }
                            };
                            let Some(span) = block.block_at(start) else {
                                problems.push(format!(
                                    "{label}: {} is not the start of an aligned block",
                                    value.value
                                ));
                                continue;
                            };
                            if let Some(last) = &value.last
                                && block.format.parse(last).ok() != Some(span.1)
                            {
                                problems.push(format!(
                                    "{label}: its last value is not the block's last"
                                ));
                            }
                            if block.overlaps_reserved(span) {
                                problems.push(format!(
                                    "{label}: {} is inside a reserved run",
                                    value.value
                                ));
                            }
                            if let Some((_, _, other)) = blocks_bound.iter().find(|(pool, s, _)| {
                                *pool == values.pool && pools::overlap(*s, span)
                            }) {
                                problems.push(format!(
                                    "{label}: block {} is bound to {other} too",
                                    value.value
                                ));
                            }
                            blocks_bound.push((values.pool.clone(), span, shown.clone()));
                            slots.push(block.slot(&value.slot, span).map_err(text)?);
                        }
                    }
                }
                if problems.len() == before {
                    planned.push(RangeAllocation {
                        workspace_id: workspace.id.clone(),
                        workspace_path: workspace_path.clone(),
                        range: values.range.clone(),
                        pool: values.pool.clone(),
                        slots,
                        generation: 1,
                        allocated_at_ms: now_ms,
                        import_id: Some(id.clone()),
                    });
                }
            }
        }
        // The record is the answer of this call, of a retry and of the undo: it must fit one
        // reply with room for the envelope, the warnings and the undo time.
        let created = Created {
            pools: manifest.pools.clone(),
            allocations: planned,
            burned: burn.values().map(|values| values.len() as u64).sum(),
            rows: Vec::new(),
        };
        let created_json = serde_json::to_string(&created).db()?;
        if created_json.len() > MAX_IMPORT_RECORD_BYTES {
            problems.push(format!(
                "the import record would be {} bytes, above the {MAX_IMPORT_RECORD_BYTES}-byte \
                 budget of one reply; do not split the manifest (each pool's burns and \
                 bindings import together): stop the cut-over and ask the operator",
                created_json.len()
            ));
        }
        if !problems.is_empty() {
            return Err(import_refused(&problems.into_vec()));
        }

        for definition in &manifest.pools {
            write_pool(&tx, definition, RangeDefinedBy::Import, Some(&id))?;
        }
        for (pool, values) in &burn {
            for value in values {
                tx.execute(
                    "INSERT OR IGNORE INTO range_issued (pool, value, import_id) VALUES (?1, ?2, ?3)",
                    params![pool, u64_to_sql(*value), id],
                )
                .db()?;
            }
            update_high_water(&tx, pool)?;
        }
        for allocation in &created.allocations {
            insert_allocation(&tx, allocation)?;
        }
        // The pools' rows as the import left them, which undo compares (HR-2).
        let mut created = created;
        created.rows = pool_rows(&tx, &created.pools)?;
        let created_json = serde_json::to_string(&created).db()?;
        tx.execute(
            "INSERT INTO range_imports (id, manifest_sha256, created_json, at_ms, undone_at_ms) \
             VALUES (?1, ?2, ?3, ?4, NULL)",
            params![id, sha, created_json, now_ms],
        )
        .db()?;
        // P8a H1c-2-5: the caller's last word (its deadline); an error rolls everything back.
        before_commit()?;
        tx.commit().db()?;
        Ok(record(id, sha, now_ms, None, created))
    }

    /// The import of `manifest` that stands (not undone), read-only (P8a H1c-2-4): a retry
    /// whose checkouts can no longer be identified still gets the import's record.
    pub fn standing_import_of(
        &self,
        manifest: &RangeImportManifest,
    ) -> Res<Option<RangeImportRecord>> {
        let sha = manifest_sha256(manifest)?;
        let tx = self.conn.unchecked_transaction().db()?;
        let found = standing_import(&tx, &sha)?;
        tx.commit().db()?;
        Ok(found.map(|mut record| {
            record.already_imported = true;
            record
        }))
    }

    /// `ranges.import_undo`'s transaction.
    pub fn ranges_import_undo(&self, import_id: &str, now_ms: i64) -> Res<RangeImportRecord> {
        let tx = self.immediate_tx().db()?;
        let Some(stored) = import_by_id(&tx, import_id)? else {
            return Err(bad_request(format!("no import has the id {import_id}")));
        };
        if stored.undone_at_ms.is_some() {
            return Ok(stored);
        }
        let mut problems = Vec::new();
        let created: BTreeSet<(String, String)> = stored
            .allocations
            .iter()
            .map(|a| (a.workspace_id.clone(), a.range.clone()))
            .collect();
        for made in &stored.allocations {
            let what = format!(
                "allocation {} of {} ({})",
                made.range, made.workspace_path, made.workspace_id
            );
            match allocation(&tx, &made.workspace_id, &made.range)? {
                None => problems.push(format!("{what}: missing (its workspace was forgotten)")),
                Some(live) if live.generation != 1 => problems.push(format!(
                    "{what}: reassigned (generation {})",
                    live.generation
                )),
                Some(live) => {
                    let mut changed = Vec::new();
                    if live.pool != made.pool {
                        changed.push("pool");
                    }
                    if live.slots != made.slots {
                        changed.push("slots");
                    }
                    if live.import_id.as_deref() != Some(import_id) {
                        changed.push("import id");
                    }
                    if live.allocated_at_ms != made.allocated_at_ms {
                        changed.push("allocated at");
                    }
                    if !changed.is_empty() {
                        problems.push(format!("{what}: altered ({})", changed.join(", ")));
                    }
                }
            }
        }
        let pools = load_pools(&tx)?;
        let rows = import_rows(&tx, import_id)?;
        for made in &stored.pools {
            let name = made.name.as_str();
            // The pool's high-water mark as the import left it (HR-2): an ensure moves it, and
            // a forget of that workspace does not move it back.
            if let (Some(then), Some(now)) = (
                rows.iter().find(|row| row.name == name),
                pool_row(&tx, name)?,
            ) && then.high_water != now.high_water
            {
                problems.push(format!(
                    "pool {name}: its high-water mark moved from {} to {} (ports were issued \
                     after the import)",
                    mark(then.high_water),
                    mark(now.high_water)
                ));
            }
            match pools.get(name) {
                None => problems.push(format!("pool {name}: missing")),
                Some(row) => {
                    if row.pool.definition != *made {
                        problems.push(format!(
                            "pool {name}: its definition changed since the import (now {})",
                            pools::describe(&row.pool.definition)
                        ));
                    }
                    if row.pool.import_id.as_deref() != Some(import_id)
                        || row.pool.defined_by != RangeDefinedBy::Import
                    {
                        problems.push(format!(
                            "pool {name}: no longer the import's (defined by {})",
                            match row.pool.defined_by {
                                RangeDefinedBy::Person => "a person",
                                RangeDefinedBy::Import => "another import",
                            }
                        ));
                    }
                }
            }
            for foreign in allocations_where(&tx, "WHERE a.pool = ?1", &[&name])?
                .into_iter()
                .filter(|a| !created.contains(&(a.workspace_id.clone(), a.range.clone())))
            {
                problems.push(format!(
                    "pool {name}: holds an allocation the import did not create: {}",
                    label(&foreign)
                ));
            }
        }
        if !problems.is_empty() {
            return Err(errors::conflict(
                format!(
                    "the import {import_id} cannot be undone: rows it made have changed; nothing \
                     was changed"
                ),
                &problems,
                "hostler ranges list --json (undo removes rows only exactly as the import made \
                 them; recover forward from here)",
            ));
        }
        for made in &stored.allocations {
            delete_allocation(&tx, &made.workspace_id, &made.range)?;
        }
        for made in &stored.pools {
            tx.execute("DELETE FROM range_pools WHERE name = ?1", [&made.name])
                .db()?;
        }
        tx.execute(
            "UPDATE range_imports SET undone_at_ms = ?1 WHERE id = ?2",
            params![now_ms, import_id],
        )
        .db()?;
        tx.commit().db()?;
        Ok(RangeImportRecord {
            undone_at_ms: Some(now_ms),
            ..stored
        })
    }
}

/// A pool change: a whole definition (`pool define`, and `pool set ports`, whose definition is
/// its bounds), or new bounds for an existing pool, completed from the stored definition inside
/// the transaction (`pool set <block pool>`).
pub enum PoolChange<'a> {
    Define {
        definition: &'a RangePoolDefinition,
        shape: &'a Shape,
    },
    Bounds {
        name: &'a str,
        from: &'a str,
        to: &'a str,
    },
}

/// The ports pool may never end below a port ever issued or burned: such a pool could issue
/// nothing, and the value stays retired anyway. `pool set`, `pool define` and the import share
/// it (R1 H1b-3).
fn ports_shrink_problem(conn: &Connection, pool: &str, to: u64) -> Res<Option<String>> {
    Ok(match max_issued(conn, pool)? {
        Some(max) if to < max => Some(format!(
            "{to} is below {max}, a port already issued or burned: ports are never reissued, so \
             the pool may only end at or above it"
        )),
        _ => None,
    })
}

/// The workspace ids the person's `evict` paths name, each resolved against every registered
/// workspace: a path of no workspace, of several (named by id), or of one without an allocation
/// in `pool` is a problem.
fn evict_ids(
    conn: &Connection,
    pool: &str,
    evict: &[String],
    live: &[RangeAllocation],
    problems: &mut Vec<String>,
) -> Res<BTreeSet<String>> {
    let mut stmt = conn
        .prepare("SELECT id, path FROM workspaces ORDER BY id")
        .db()?;
    let rows: Vec<(String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .db()?
        .collect::<Result<_, _>>()
        .db()?;
    let mut ids = BTreeSet::new();
    for path in evict {
        let matched: Vec<&str> = rows
            .iter()
            .filter(|(_, stored)| same_path(stored, path))
            .map(|(id, _)| id.as_str())
            .collect();
        match matched.as_slice() {
            [] => problems.push(format!("{path}: not a registered workspace")),
            [id] if live.iter().any(|a| a.workspace_id == *id) => {
                ids.insert((*id).to_owned());
            }
            [_] => problems.push(format!("{path}: holds no allocation in pool {pool}")),
            many => problems.push(format!(
                "{path}: the path of several workspaces ({}); evict only by a path that names \
                 one: forget the stale one first (hostler workspace forget <id>)",
                many.join(", ")
            )),
        }
    }
    Ok(ids)
}

fn mark(value: Option<i64>) -> String {
    value.map_or_else(|| "none".into(), |v| v.to_string())
}

/// The pool rows an import recorded right after it wrote them (HR-2).
fn import_rows(conn: &Connection, id: &str) -> Res<Vec<PoolStored>> {
    let json: String = conn
        .query_row(
            "SELECT created_json FROM range_imports WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .db()?;
    let created: Created = serde_json::from_str(&json).db()?;
    Ok(created.rows)
}

/// Whether `port` of `pool` is already in `range_issued` (before this transaction's writes).
fn issued_already(conn: &Connection, pool: &str, port: u64) -> Res<bool> {
    conn.query_row(
        "SELECT 1 FROM range_issued WHERE pool = ?1 AND value = ?2",
        params![pool, u64_to_sql(port)],
        |_| Ok(()),
    )
    .optional()
    .db()
    .map(|found| found.is_some())
}

/// (pool, port) → its owners as (workspace id, range, slot).
type PriorBindings = BTreeMap<(String, u64), BTreeSet<(String, String, String)>>;

/// Every port an earlier import bound, standing or undone, with its owners (workspace id,
/// range, slot): the only bindings a later import may make again on an issued port (HR-1).
fn prior_port_bindings(conn: &Connection) -> Res<PriorBindings> {
    let mut stmt = conn
        .prepare("SELECT created_json FROM range_imports")
        .db()?;
    let rows: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .db()?
        .collect::<Result<_, _>>()
        .db()?;
    let mut out = PriorBindings::new();
    for json in rows {
        let created: Created = serde_json::from_str(&json).db()?;
        let ports: BTreeSet<&str> = created
            .pools
            .iter()
            .filter(|pool| pool.kind == RangePoolKind::Ports)
            .map(|pool| pool.name.as_str())
            .collect();
        for allocation in created
            .allocations
            .iter()
            .filter(|a| ports.contains(a.pool.as_str()))
        {
            for slot in &allocation.slots {
                if let Ok(port) = parse_port(&slot.value) {
                    out.entry((allocation.pool.clone(), port))
                        .or_default()
                        .insert((
                            allocation.workspace_id.clone(),
                            allocation.range.clone(),
                            slot.slot.clone(),
                        ));
                }
            }
        }
    }
    Ok(out)
}

/// The stored rows of `pools`, every column (HR-2).
fn pool_rows(conn: &Connection, pools: &[RangePoolDefinition]) -> Res<Vec<PoolStored>> {
    let mut out = Vec::new();
    for pool in pools {
        if let Some(row) = pool_row(conn, &pool.name)? {
            out.push(row);
        }
    }
    Ok(out)
}

fn pool_row(conn: &Connection, name: &str) -> Res<Option<PoolStored>> {
    conn.query_row(
        "SELECT name, kind, bounds_json, size, reserved_json, high_water, defined_by, import_id \
         FROM range_pools WHERE name = ?1",
        [name],
        |row| {
            Ok(PoolStored {
                name: row.get(0)?,
                kind: row.get(1)?,
                bounds_json: row.get(2)?,
                size: row.get(3)?,
                reserved_json: row.get(4)?,
                high_water: row.get(5)?,
                defined_by: row.get(6)?,
                import_id: row.get(7)?,
            })
        },
    )
    .optional()
    .db()
}

/// Ends every allocation of a workspace inside the caller's transaction (`workspace forget`,
/// H2): ports stay issued, blocks are free again. Answers what it ended.
///
/// A ports pool's values are also written to `range_issued` (kept as they are when already
/// there) and the pool's `high_water` follows (`update_high_water`). An ensure or an import
/// already put them there; this keeps a retired port retired even for a row that missed it,
/// so the guarantee holds by itself (H2, merge with H1b). Pools, imports and the burn set are
/// otherwise untouched.
pub(crate) fn release_workspace_ranges(
    conn: &Connection,
    workspace_id: &str,
) -> anyhow::Result<Vec<RangeAllocation>> {
    let released =
        allocations_in(conn, Some(workspace_id)).map_err(|e| anyhow::anyhow!(e.message))?;
    for allocation in &released {
        let kind: Option<String> = conn
            .query_row(
                "SELECT kind FROM range_pools WHERE name = ?1",
                [&allocation.pool],
                |row| row.get(0),
            )
            .optional()?;
        if kind.as_deref() != Some("ports") {
            continue;
        }
        for slot in &allocation.slots {
            let port = parse_port(&slot.value).map_err(|e| {
                anyhow::anyhow!(
                    "the port of slot {} of range {}: {e}",
                    slot.slot,
                    allocation.range
                )
            })?;
            conn.execute(
                "INSERT OR IGNORE INTO range_issued (pool, value, import_id) VALUES (?1, ?2, NULL)",
                params![allocation.pool, u64_to_sql(port)],
            )?;
        }
        update_high_water(conn, &allocation.pool).map_err(|e| anyhow::anyhow!(e.message))?;
    }
    conn.execute(
        "DELETE FROM range_allocations WHERE workspace_id = ?1",
        [workspace_id],
    )?;
    Ok(released)
}

/// The SHA-256 of the manifest's compact serde JSON (the struct's field order), hex.
pub fn manifest_sha256(manifest: &RangeImportManifest) -> Res<String> {
    let bytes = serde_json::to_vec(manifest).db()?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn record(
    id: String,
    manifest_sha256: String,
    at_ms: i64,
    undone_at_ms: Option<i64>,
    created: Created,
) -> RangeImportRecord {
    RangeImportRecord {
        id,
        manifest_sha256,
        at_ms,
        undone_at_ms,
        already_imported: false,
        pools: created.pools,
        allocations: created.allocations,
        burned: created.burned,
        // The call's own warnings; never stored, so undo and `already_imported` answer none.
        warnings: Vec::new(),
    }
}

const IMPORTS: &str =
    "SELECT id, manifest_sha256, created_json, at_ms, undone_at_ms FROM range_imports";

fn import_from_row(row: &rusqlite::Row<'_>) -> Res<RangeImportRecord> {
    let created: String = row.get(2).db()?;
    let created: Created = serde_json::from_str(&created).db()?;
    Ok(record(
        row.get(0).db()?,
        row.get(1).db()?,
        row.get(3).db()?,
        row.get(4).db()?,
        created,
    ))
}

fn import_by_id(conn: &Connection, id: &str) -> Res<Option<RangeImportRecord>> {
    let mut stmt = conn.prepare(&format!("{IMPORTS} WHERE id = ?1")).db()?;
    let mut rows = stmt.query([id]).db()?;
    match rows.next().db()? {
        Some(row) => Ok(Some(import_from_row(row)?)),
        None => Ok(None),
    }
}

/// The import of this manifest that stands (not undone), if any.
fn standing_import(conn: &Connection, sha: &str) -> Res<Option<RangeImportRecord>> {
    let mut stmt = conn
        .prepare(&format!(
            "{IMPORTS} WHERE manifest_sha256 = ?1 AND undone_at_ms IS NULL ORDER BY at_ms LIMIT 1"
        ))
        .db()?;
    let mut rows = stmt.query([sha]).db()?;
    match rows.next().db()? {
        Some(row) => Ok(Some(import_from_row(row)?)),
        None => Ok(None),
    }
}

fn same_path(a: &str, b: &str) -> bool {
    display_path(Path::new(a)) == display_path(Path::new(b))
}

fn forgotten(conn: &Connection, id: &str) -> Res<bool> {
    conn.query_row(
        "SELECT 1 FROM forgotten_workspaces WHERE id = ?1",
        [id],
        |_| Ok(()),
    )
    .optional()
    .db()
    .map(|found| found.is_some())
}

/// The workspace is registered at `path` and not forgotten; answers its stored path.
fn check_workspace(conn: &Connection, id: &str, path: &str) -> Res<String> {
    if forgotten(conn, id)? {
        return Err(bad_request(format!(
            "the workspace {id} was forgotten; run `hostler workspace` in the checkout for a new \
             id"
        )));
    }
    let stored: Option<String> = conn
        .query_row("SELECT path FROM workspaces WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .db()?;
    match stored {
        None => Err(bad_request(format!(
            "unknown workspace {id}; register the checkout with `hostler workspace` first"
        ))),
        Some(stored) if !same_path(&stored, path) => Err(bad_request(format!(
            "the workspace {id} is registered at {stored}, not at {path}; run `hostler \
             workspace` in the checkout"
        ))),
        Some(stored) => Ok(stored),
    }
}

/// The import's re-check of a binding's workspace row, by id, path and git dir: `Ok(stored
/// path)` or the problem.
fn import_row(
    conn: &Connection,
    workspace: &IdentifiedWorkspace,
    path: &str,
) -> Res<Result<String, String>> {
    if forgotten(conn, &workspace.id)? {
        return Ok(Err(format!("{path}: its workspace was forgotten")));
    }
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT path, git_dir FROM workspaces WHERE id = ?1",
            [&workspace.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .db()?;
    Ok(match row {
        None => Err(format!(
            "{path}: not a registered workspace (unregistered, copied or forgotten); run \
             `hostler workspace --json` in that checkout first"
        )),
        Some((stored, git_dir))
            if !same_path(&stored, path) || !same_path(&git_dir, &workspace.git_dir) =>
        {
            Err(format!(
                "{path}: its workspace row changed since it was identified (now {stored}); rerun \
                 the import"
            ))
        }
        Some((stored, _)) => Ok(stored),
    })
}

/// Why `decl` cannot draw from `pool` (block pools: exactly one slot).
/// Why `decl` can never draw from `pool`, whatever it holds: a block pool takes exactly one
/// slot, and a ports range needs no more slots than the pool has ports in all (R1 H1b-8). A
/// declaration that fits the pool but not what is left is `range_exhausted` instead.
fn misfit(decl: &RangeDecl, pool: &PoolRow) -> Vec<String> {
    match pool.shape {
        Shape::Block(_) if decl.slots.len() != 1 => vec![format!(
            "ranges.{}: the block pool {} takes exactly one slot",
            decl.name, decl.pool
        )],
        Shape::Ports { from, to } if decl.slots.len() as u64 > to - from + 1 => vec![format!(
            "ranges.{}: {} slots can never fit the pool {} ({from}-{to}, {} ports in all)",
            decl.name,
            decl.slots.len(),
            decl.pool,
            to - from + 1
        )],
        _ => Vec::new(),
    }
}

fn same_slot_set(have: &[RangeSlotValue], want: &[String]) -> bool {
    let have: BTreeSet<&str> = have.iter().map(|v| v.slot.as_str()).collect();
    let want_set: BTreeSet<&str> = want.iter().map(String::as_str).collect();
    have == want_set && want.len() == have.len()
}

fn pool_changed(range: &str, old: &str, new: &str) -> HostlerError {
    errors::conflict(
        format!(
            "range {range} moved from pool {old} to pool {new} in hostler.toml; this workspace \
             keeps its values until they are reassigned (an agent runs it only with the \
             operator's explicit permission)"
        ),
        &[format!("{range}: pool changed")],
        &format!("hostler ranges reassign {range}"),
    )
}

fn label(allocation: &RangeAllocation) -> String {
    format!(
        "range {} of {} ({})",
        allocation.range, allocation.workspace_path, allocation.workspace_id
    )
}

/// New values for `slots` from `pool`, written to `range_issued` for ports.
fn allocate(conn: &Connection, pool: &PoolRow, slots: &[String]) -> Res<Vec<RangeSlotValue>> {
    let name = pool.pool.definition.name.as_str();
    match &pool.shape {
        Shape::Ports { from, to } => {
            let next = match max_issued(conn, name)? {
                Some(max) => (max + 1).max(*from),
                None => *from,
            };
            let last = next + slots.len() as u64 - 1;
            if last > *to {
                return Err(errors::exhausted(
                    name,
                    RangePoolKind::Ports,
                    Some(&next.to_string()),
                ));
            }
            let mut values = Vec::new();
            for (offset, slot) in slots.iter().enumerate() {
                let port = next + offset as u64;
                conn.execute(
                    "INSERT INTO range_issued (pool, value, import_id) VALUES (?1, ?2, NULL)",
                    params![name, u64_to_sql(port)],
                )
                .db()?;
                values.push(RangeSlotValue {
                    slot: slot.clone(),
                    value: port.to_string(),
                    last: None,
                });
            }
            update_high_water(conn, name)?;
            Ok(values)
        }
        Shape::Block(block) => {
            let mut taken = Vec::new();
            for allocation in allocations_where(conn, "WHERE a.pool = ?1", &[&name])? {
                for value in &allocation.slots {
                    taken.push(block.parse_slot(value).map_err(|e| {
                        internal(anyhow::anyhow!("a stored block of pool {name}: {e}"))
                    })?);
                }
            }
            let span = block
                .first_free(&taken)
                .ok_or_else(|| errors::exhausted(name, RangePoolKind::Block, None))?;
            Ok(vec![block.slot(&slots[0], span).map_err(text)?])
        }
    }
}

fn max_issued(conn: &Connection, pool: &str) -> Res<Option<u64>> {
    let max: Option<i64> = conn
        .query_row(
            "SELECT MAX(value) FROM range_issued WHERE pool = ?1",
            [pool],
            |row| row.get(0),
        )
        .db()?;
    Ok(max.map(u64_from_sql))
}

fn update_high_water(conn: &Connection, pool: &str) -> Res<()> {
    conn.execute(
        "UPDATE range_pools SET high_water = \
         (SELECT MAX(value) + 1 FROM range_issued WHERE pool = ?1) WHERE name = ?1",
        [pool],
    )
    .db()?;
    Ok(())
}

fn write_pool(
    conn: &Connection,
    definition: &RangePoolDefinition,
    defined_by: RangeDefinedBy,
    import_id: Option<&str>,
) -> Res<()> {
    let bounds = serde_json::to_string(&Bounds {
        from: definition.from.clone(),
        to: definition.to.clone(),
    })
    .db()?;
    let reserved = serde_json::to_string(&definition.reserved).db()?;
    conn.execute(
        "INSERT INTO range_pools (name, kind, bounds_json, size, reserved_json, high_water, \
         defined_by, import_id) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7) \
         ON CONFLICT(name) DO UPDATE SET kind = excluded.kind, bounds_json = \
         excluded.bounds_json, size = excluded.size, reserved_json = excluded.reserved_json, \
         defined_by = excluded.defined_by, import_id = excluded.import_id",
        params![
            definition.name,
            kind_str(definition.kind),
            bounds,
            definition.size.map(u64_to_sql),
            reserved,
            match defined_by {
                RangeDefinedBy::Person => "person",
                RangeDefinedBy::Import => "import",
            },
            import_id
        ],
    )
    .db()?;
    update_high_water(conn, &definition.name)
}

fn kind_str(kind: RangePoolKind) -> &'static str {
    match kind {
        RangePoolKind::Ports => "ports",
        RangePoolKind::Block => "block",
    }
}

fn load_pools(conn: &Connection) -> Res<BTreeMap<String, PoolRow>> {
    let mut stmt = conn.prepare(&format!("{POOLS} ORDER BY p.name")).db()?;
    let mut rows = stmt.query([]).db()?;
    let mut out = BTreeMap::new();
    while let Some(row) = rows.next().db()? {
        let name: String = row.get(0).db()?;
        let kind = match row.get::<_, String>(1).db()?.as_str() {
            "ports" => RangePoolKind::Ports,
            _ => RangePoolKind::Block,
        };
        let bounds: Bounds = serde_json::from_str(&row.get::<_, String>(2).db()?).db()?;
        let size: Option<i64> = row.get(3).db()?;
        let reserved: Vec<RangeRun> = serde_json::from_str(&row.get::<_, String>(4).db()?).db()?;
        let defined_by = match row.get::<_, String>(5).db()?.as_str() {
            "import" => RangeDefinedBy::Import,
            _ => RangeDefinedBy::Person,
        };
        let import_id: Option<String> = row.get(6).db()?;
        let max_issued: Option<i64> = row.get(7).db()?;
        let definition = RangePoolDefinition {
            name: name.clone(),
            kind,
            from: bounds.from,
            to: bounds.to,
            size: size.map(u64_from_sql),
            reserved,
        };
        let shape = pools::shape(&definition).map_err(|problems| {
            internal(anyhow::anyhow!(
                "the stored pool {name} does not parse: {}",
                problems.join("; ")
            ))
        })?;
        let high_water = match shape {
            Shape::Ports { from, .. } => Some(
                max_issued
                    .map(u64_from_sql)
                    .map_or(from, |max| (max + 1).max(from))
                    .to_string(),
            ),
            Shape::Block(_) => None,
        };
        out.insert(
            name,
            PoolRow {
                pool: RangePool {
                    definition,
                    high_water,
                    defined_by,
                    import_id,
                },
                shape,
            },
        );
    }
    Ok(out)
}

fn pool_list(conn: &Connection) -> Res<Vec<RangePool>> {
    Ok(load_pools(conn)?
        .into_values()
        .map(|row| row.pool)
        .collect())
}

/// Every allocation (`None`) or one workspace's, ordered by workspace path, id and range.
pub(crate) fn allocations_in(
    conn: &Connection,
    workspace_id: Option<&str>,
) -> Res<Vec<RangeAllocation>> {
    match workspace_id {
        Some(id) => allocations_where(conn, "WHERE a.workspace_id = ?1", &[&id]),
        None => allocations_where(conn, "", &[]),
    }
}

fn allocations_where(
    conn: &Connection,
    clause: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Res<Vec<RangeAllocation>> {
    let mut stmt = conn
        .prepare(&format!(
            "{ALLOCATIONS} {clause} ORDER BY COALESCE(w.path, ''), a.workspace_id, a.range_name"
        ))
        .db()?;
    let mut rows = stmt.query(args).db()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().db()? {
        let slots: String = row.get(4).db()?;
        let generation: i64 = row.get(5).db()?;
        out.push(RangeAllocation {
            workspace_id: row.get(0).db()?,
            workspace_path: row.get(1).db()?,
            range: row.get(2).db()?,
            pool: row.get(3).db()?,
            slots: serde_json::from_str(&slots).db()?,
            generation: u64_from_sql(generation),
            allocated_at_ms: row.get(6).db()?,
            import_id: row.get(7).db()?,
        });
    }
    Ok(out)
}

fn allocation(conn: &Connection, workspace_id: &str, range: &str) -> Res<Option<RangeAllocation>> {
    Ok(allocations_where(
        conn,
        "WHERE a.workspace_id = ?1 AND a.range_name = ?2",
        &[&workspace_id, &range],
    )?
    .into_iter()
    .next())
}

fn insert_allocation(conn: &Connection, allocation: &RangeAllocation) -> Res<()> {
    conn.execute(
        "INSERT INTO range_allocations (workspace_id, range_name, pool, slots_json, generation, \
         allocated_at_ms, import_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            allocation.workspace_id,
            allocation.range,
            allocation.pool,
            serde_json::to_string(&allocation.slots).db()?,
            u64_to_sql(allocation.generation),
            allocation.allocated_at_ms,
            allocation.import_id
        ],
    )
    .db()?;
    Ok(())
}

fn delete_allocation(conn: &Connection, workspace_id: &str, range: &str) -> Res<()> {
    conn.execute(
        "DELETE FROM range_allocations WHERE workspace_id = ?1 AND range_name = ?2",
        params![workspace_id, range],
    )
    .db()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn u64_round_trips_through_the_signed_column() {
        let store = Store::open_in_memory().unwrap();
        for value in [0u64, 1, i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX] {
            store
                .conn
                .execute(
                    "INSERT OR REPLACE INTO range_pools (name, kind, bounds_json, size, \
                     defined_by) VALUES ('p', 'block', '{}', ?1, 'person')",
                    [u64_to_sql(value)],
                )
                .unwrap();
            let back: i64 = store
                .conn
                .query_row("SELECT size FROM range_pools WHERE name = 'p'", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(u64_from_sql(back), value);
        }
    }
}
