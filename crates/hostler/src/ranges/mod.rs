//! The ranges engine (P8a H1b; plan "Design / Ranges", spec §5): machine-wide pools, a
//! workspace's allocations of its declared ranges, and the one-time import with its undo.
//!
//! The guarantees (plan "Review Focus" 1):
//! - every write is one immediate store transaction: an ensure of a whole declared set, a
//!   reassign, a pool change, an import, an undo;
//! - a port ever issued or burned (`range_issued`) is never issued by `ensure` again: ports are
//!   issued upward from the pool's high-water mark, and only an import binds a burned value;
//! - a block is reissued only once no live allocation holds it (its workspace was forgotten,
//!   reassigned or evicted by a person);
//! - reserved runs are never issued;
//! - no allocator runs before its pool exists (there is no default ports pool);
//! - the import refuses instead of retagging, and undo refuses when anything it made changed.
//!
//! The person checks are the handlers' (`service/server.rs`); the engine trusts its caller.
//! Identifying the import's checkouts (`workspace.lookup`'s rules, filesystem reads) happens
//! off the store lock, by the caller; the engine re-checks every row inside its transaction.

pub mod ephemeral;
pub mod pools;
pub mod problems;
pub mod values;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::json;

use crate::contract::ranges::{
    PORTS_POOL, RangeAllocation, RangeDecl, RangeImportManifest, RangeImportRecord,
    RangePoolDefinition, RangePoolKind, RangePoolOutcome, RangeReassignOutcome, RangesView,
};
use crate::contract::{ErrorCode, HostlerError};
use crate::heavy::engine::Clock;
use crate::store::{PoolChange, Store};

pub use ephemeral::{EphemeralPorts, FixedEphemeral, SystemEphemeral};
pub use pools::Shape;
pub use problems::Problems;

/// At most this many ranges per project, and slots per range.
pub const MAX_RANGES: usize = 16;
pub const MAX_SLOTS: usize = 16;

/// The import's limits (R1 H1b-5): its record is the answer of the call, of a retry and of the
/// undo, so it must always fit one reply (8 MiB). rn-looky needs about 45 bindings of 2 ranges
/// and 2 pools; these are far above that, and the record's encoded size is checked against
/// `MAX_IMPORT_RECORD_BYTES` (half a reply) before anything is written.
pub const MAX_IMPORT_POOLS: usize = 16;
pub const MAX_IMPORT_BINDINGS: usize = 1024;
/// Ranges per binding: the declaration limit, `MAX_RANGES`.
pub const MAX_IMPORT_ALLOCATIONS: usize = 1024;
pub const MAX_IMPORT_RECORD_BYTES: usize = 4 * 1024 * 1024;
/// Reserved runs per pool (a definition travels in replies and in the import record).
pub const MAX_RESERVED_RUNS: usize = 64;
/// Burn runs per import (the ledger needs about 63).
pub const MAX_IMPORT_BURN_RUNS: usize = 4096;
/// The longest checkout path a manifest or an `evict` list may carry.
pub const MAX_PATH_BYTES: usize = 4096;
/// The longest value text: 20 digits after an optional `+`.
pub const MAX_VALUE_BYTES: usize = values::MAX_DIGITS + 1;
/// Paths per `evict` list.
pub const MAX_EVICT: usize = 256;
/// The longest name (range, pool, slot): `valid_name`'s bound.
pub const MAX_NAME_BYTES: usize = 32;

/// The name rule of ranges, pools and slots: 1 to 32 bytes of lowercase ASCII letters, digits,
/// `-` and `_`, starting with a letter.
pub fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}

/// Checks a declared set on its own (names, duplicates, slot counts), as `hostler.toml`'s parser
/// does: the service gets the set over the wire and checks it again. Every problem is listed.
pub fn check_decls(declared: &[RangeDecl]) -> Vec<String> {
    let mut problems = Vec::new();
    // Sizes first: an oversized set is refused before any per-item diagnostic (HR-9).
    if declared.len() > MAX_RANGES {
        return vec![format!("at most {MAX_RANGES} ranges")];
    }
    let mut names = BTreeSet::new();
    for decl in declared {
        if !valid_name(&decl.name) {
            problems.push(
                "a range name must be 1 to 32 lowercase letters, digits, - or _, starting with \
                 a letter"
                    .into(),
            );
            continue;
        }
        let label = format!("ranges.{}", decl.name);
        if !names.insert(decl.name.as_str()) {
            problems.push(format!("{label}: declared twice"));
        }
        if !valid_name(&decl.pool) {
            problems.push(format!("{label}: pool is not a pool name"));
        }
        problems.extend(check_slots(&label, &decl.slots));
    }
    problems
}

pub(crate) fn check_slots(label: &str, slots: &[String]) -> Vec<String> {
    let mut problems = Vec::new();
    if slots.is_empty() || slots.len() > MAX_SLOTS {
        // No per-slot diagnostics for an oversized list (HR-9).
        return vec![format!("{label}: 1 to {MAX_SLOTS} slots")];
    }
    let mut seen = BTreeSet::new();
    for (index, slot) in slots.iter().enumerate() {
        if !valid_name(slot) {
            problems.push(format!("{label}: slots[{index}] is not a slot name"));
        } else if !seen.insert(slot.as_str()) {
            problems.push(format!("{label}: slots[{index}] is listed twice"));
        }
    }
    problems
}

/// A declared set the service refuses (`config_invalid`, as the plan says for invalid
/// declarations). Names and counts only, never a value.
pub fn invalid_decls(problems: &[String]) -> HostlerError {
    HostlerError {
        code: ErrorCode::ConfigInvalid,
        message: format!(
            "the declared ranges have problems:\n{}",
            problems.join("\n")
        ),
        details: json!({ "problems": problems }),
        recovery: Some("fix [ranges] in hostler.toml, then rerun the command".into()),
    }
}

/// A malformed pool definition or manifest value (the person's input).
pub fn bad_definition(problems: &[String]) -> HostlerError {
    HostlerError {
        code: ErrorCode::BadRequest,
        message: format!("the pool definition has problems:\n{}", problems.join("\n")),
        details: json!({ "problems": problems }),
        recovery: Some("fix the definition, then rerun the command".into()),
    }
}

pub(crate) fn bad_request(message: String) -> HostlerError {
    HostlerError {
        code: ErrorCode::BadRequest,
        message,
        details: json!({}),
        recovery: None,
    }
}

pub(crate) fn internal(e: anyhow::Error) -> HostlerError {
    HostlerError {
        code: ErrorCode::Internal,
        message: format!("the ranges store failed: {e:#}"),
        details: json!({}),
        recovery: None,
    }
}

/// A checkout the import binds, as the caller identified it off the store lock with
/// `workspace.lookup`'s rules (id file, store row, git dir, the copy test). The engine re-checks
/// the row by id, path and git dir inside the import's transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentifiedWorkspace {
    pub id: String,
    pub git_dir: String,
}

pub struct RangesEngine {
    store: Store,
    clock: Arc<dyn Clock>,
    ephemeral: Arc<dyn EphemeralPorts>,
    /// The byte budget of one refusal's problems (HR-9).
    diagnostic_budget: usize,
}

impl RangesEngine {
    pub fn new(store: Store, clock: Arc<dyn Clock>, ephemeral: Arc<dyn EphemeralPorts>) -> Self {
        RangesEngine {
            store,
            clock,
            ephemeral,
            diagnostic_budget: problems::DIAGNOSTIC_BUDGET,
        }
    }

    /// Another budget for the problems of one refusal (tests use a small one).
    pub fn with_diagnostic_budget(mut self, bytes: usize) -> Self {
        self.diagnostic_budget = bytes;
        self
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    /// `ranges.show`: a read. A workspace's allocations (declared ranges first, in the
    /// declaration's order with their slots in its order; then any others by name), the declared
    /// ranges without one, and every pool. `None`: not a registered workspace, so no allocation.
    pub fn show(
        &self,
        workspace_id: Option<&str>,
        declared: &[RangeDecl],
    ) -> Result<RangesView, HostlerError> {
        let problems = check_decls(declared);
        if !problems.is_empty() {
            return Err(invalid_decls(&problems));
        }
        let (allocations, pools) = self.store.ranges_read(workspace_id)?;
        let (allocations, missing) = arrange(allocations, declared);
        Ok(RangesView {
            workspace_id: workspace_id.map(str::to_owned),
            allocations,
            missing,
            pools,
        })
    }

    /// `ranges.ensure`: allocates every declared range the workspace lacks, in one immediate
    /// transaction, or nothing. An identical retry writes nothing; a reordered slot list keeps
    /// the values by name; a changed slot set or pool is `range_conflict` until a reassign.
    pub fn ensure(
        &self,
        workspace_id: &str,
        path: &str,
        declared: &[RangeDecl],
    ) -> Result<RangesView, HostlerError> {
        let problems = check_decls(declared);
        if !problems.is_empty() {
            return Err(invalid_decls(&problems));
        }
        let now = self.clock.now_ms();
        let (allocations, pools) = self
            .store
            .ranges_ensure(workspace_id, path, declared, now)?;
        let (allocations, missing) = arrange(allocations, declared);
        Ok(RangesView {
            workspace_id: Some(workspace_id.to_owned()),
            allocations,
            missing,
            pools,
        })
    }

    /// `ranges.list`: every allocation with its workspace's path.
    pub fn list(&self) -> Result<Vec<RangeAllocation>, HostlerError> {
        self.store.range_allocations(None)
    }

    /// Every allocation, by workspace id (for `workspace.list`'s join).
    pub fn by_workspace(&self) -> Result<BTreeMap<String, Vec<RangeAllocation>>, HostlerError> {
        self.store.range_allocations_by_workspace()
    }

    /// `ranges.reassign`: retires the range's values and gives new ones under `decl` (its pool
    /// and slots, which may differ from the old allocation's), in one transaction. Ports retire
    /// for good; a block pool frees the old block first, so the lowest free block may be the
    /// same one. The generation grows by one.
    pub fn reassign(
        &self,
        workspace_id: &str,
        path: &str,
        decl: &RangeDecl,
    ) -> Result<RangeReassignOutcome, HostlerError> {
        let problems = check_decls(std::slice::from_ref(decl));
        if !problems.is_empty() {
            return Err(invalid_decls(&problems));
        }
        let now = self.clock.now_ms();
        self.store.ranges_reassign(workspace_id, path, decl, now)
    }

    /// `ranges.pool_define`: defines a pool, or changes one. A change validates every live
    /// allocation against the new definition and refuses while one would fall outside, into a
    /// reserved run, or onto another; `evict` (workspace paths a person confirmed) frees those
    /// blocks first. Ports are never evicted. An identical definition writes nothing.
    pub fn pool_define(
        &self,
        definition: &RangePoolDefinition,
        evict: &[String],
    ) -> Result<RangePoolOutcome, HostlerError> {
        check_evict(evict)?;
        let (shape, warnings) = self.checked_shape(definition)?;
        let (pool, evicted) = self.store.ranges_pool_change(
            PoolChange::Define {
                definition,
                shape: &shape,
            },
            evict,
        )?;
        Ok(RangePoolOutcome {
            pool,
            evicted,
            warnings,
        })
    }

    /// `ranges.pool_set`: new bounds for a pool. `ports` is defined by it when missing; a block
    /// pool keeps its size and reserved runs and must exist (`range_pool_missing` otherwise).
    pub fn pool_set(
        &self,
        name: &str,
        from: &str,
        to: &str,
        evict: &[String],
    ) -> Result<RangePoolOutcome, HostlerError> {
        check_evict(evict)?;
        if !valid_name(name) {
            return Err(bad_definition(&[
                "the pool name must be 1 to 32 lowercase letters, digits, - or _, starting with \
                 a letter"
                    .into(),
            ]));
        }
        if name == PORTS_POOL {
            // The ports pool's definition is its bounds: checked (and probed) here, off the
            // store lock, then validated against what it holds inside the transaction.
            let definition = RangePoolDefinition {
                name: PORTS_POOL.into(),
                kind: RangePoolKind::Ports,
                from: from.to_owned(),
                to: to.to_owned(),
                size: None,
                reserved: Vec::new(),
            };
            return self.pool_define(&definition, evict);
        }
        // A block pool keeps its size and reserved runs as they are inside the transaction
        // (R1 H1b-2); a pool that is gone is `range_pool_missing`, never recreated.
        let (pool, evicted) = self
            .store
            .ranges_pool_change(PoolChange::Bounds { name, from, to }, evict)?;
        Ok(RangePoolOutcome {
            pool,
            evicted,
            warnings: Vec::new(),
        })
    }

    /// `ranges.import`: the one-time import, in one immediate transaction that writes no file.
    /// `identified` maps each binding's path to its workspace, as the caller identified it;
    /// a path missing from it is not a registered workspace. Refuses as a whole, naming every
    /// problem; the same manifest standing already answers that import with `already_imported`.
    /// The record's `warnings` are this call's (an unread ephemeral range); they are never part
    /// of `created_json`, so an `already_imported` answer and undo carry none.
    pub fn import(
        &self,
        manifest: &RangeImportManifest,
        identified: &BTreeMap<String, IdentifiedWorkspace>,
    ) -> Result<RangeImportRecord, HostlerError> {
        self.import_until(manifest, identified, &|| Ok(()))
    }

    /// `import`, with `before_commit` run inside the transaction right before it commits (P8a
    /// H1c-2-5: the service's deadline); an error from it rolls the whole import back.
    pub fn import_until(
        &self,
        manifest: &RangeImportManifest,
        identified: &BTreeMap<String, IdentifiedWorkspace>,
        before_commit: &dyn Fn() -> Result<(), HostlerError>,
    ) -> Result<RangeImportRecord, HostlerError> {
        let limits = import_limit_problems(manifest, self.diagnostic_budget);
        if !limits.is_empty() {
            return Err(import_refused(&limits));
        }
        let mut problems = Problems::new(self.diagnostic_budget);
        let mut warnings = Vec::new();
        let mut shapes = BTreeMap::new();
        let mut ephemeral = None;
        for definition in &manifest.pools {
            match pools::shape(definition) {
                Ok(shape) => {
                    if let Shape::Ports { from, to } = shape {
                        let probe = ephemeral.get_or_insert_with(|| self.ephemeral.read());
                        match pools::check_ephemeral(from, to, probe) {
                            Ok(Some(warning)) => warnings.push(warning),
                            Ok(None) => {}
                            Err(problem) => {
                                problems.push(format!("pool {}: {problem}", definition.name))
                            }
                        }
                    }
                    shapes.insert(definition.name.clone(), shape);
                }
                Err(found) => problems.extend(
                    found
                        .into_iter()
                        .map(|problem| format!("pool {}: {problem}", definition.name)),
                ),
            }
        }
        let now = self.clock.now_ms();
        let mut record = self.store.ranges_import(
            manifest,
            &shapes,
            problems,
            identified,
            now,
            before_commit,
        )?;
        if !record.already_imported {
            record.warnings = warnings;
        }
        Ok(record)
    }

    /// `ranges.import_undo`: deletes exactly the pools and allocations the import created, in
    /// one immediate transaction, keeping every burned value; refuses, naming each row, when any
    /// of them changed. An undone import answers its record again.
    pub fn import_undo(&self, import_id: &str) -> Result<RangeImportRecord, HostlerError> {
        let now = self.clock.now_ms();
        self.store.ranges_import_undo(import_id, now)
    }

    /// A definition's shape, with the ports pool's ephemeral check (read off the store lock).
    fn checked_shape(
        &self,
        definition: &RangePoolDefinition,
    ) -> Result<(Shape, Vec<String>), HostlerError> {
        let shape = pools::shape(definition).map_err(|problems| bad_definition(&problems))?;
        let mut warnings = Vec::new();
        if let Shape::Ports { from, to } = shape {
            match pools::check_ephemeral(from, to, &self.ephemeral.read()) {
                Ok(Some(warning)) => warnings.push(warning),
                Ok(None) => {}
                Err(problem) => return Err(bad_definition(&[problem])),
            }
        }
        Ok((shape, warnings))
    }
}

/// The manifest's sizes against the import's limits, before anything else is read or any
/// per-item diagnostic is built (HR-9): counts first, then the length of every name, path and
/// value. Labels name items by index, never by their text. At most `budget` bytes of problems.
pub fn import_limit_problems(manifest: &RangeImportManifest, budget: usize) -> Vec<String> {
    let mut counts = Vec::new();
    if manifest.pools.len() > MAX_IMPORT_POOLS {
        counts.push(format!("at most {MAX_IMPORT_POOLS} pools"));
    }
    if manifest.burn.len() > MAX_IMPORT_BURN_RUNS {
        counts.push(format!("at most {MAX_IMPORT_BURN_RUNS} burn runs"));
    }
    if manifest.bindings.len() > MAX_IMPORT_BINDINGS {
        counts.push(format!("at most {MAX_IMPORT_BINDINGS} bindings"));
    }
    if !counts.is_empty() {
        return counts;
    }
    let mut problems = Problems::new(budget);
    let long_name = |text: &str| text.len() > MAX_NAME_BYTES;
    let long_value = |text: &str| text.len() > MAX_VALUE_BYTES;
    for (index, pool) in manifest.pools.iter().enumerate() {
        if long_name(&pool.name) {
            problems.push(format!(
                "pools[{index}]: a name has at most {MAX_NAME_BYTES} bytes"
            ));
        }
        if pool.reserved.len() > MAX_RESERVED_RUNS {
            problems.push(format!(
                "pools[{index}]: at most {MAX_RESERVED_RUNS} reserved runs"
            ));
        } else if long_value(&pool.from)
            || long_value(&pool.to)
            || pool
                .reserved
                .iter()
                .any(|run| long_value(&run.from) || long_value(&run.to))
        {
            problems.push(format!(
                "pools[{index}]: a value has at most {MAX_VALUE_BYTES} bytes"
            ));
        }
    }
    for (index, run) in manifest.burn.iter().enumerate() {
        if long_name(&run.pool) || long_value(&run.from) || long_value(&run.to) {
            problems.push(format!(
                "burn[{index}]: a pool name or value is too long ({MAX_NAME_BYTES} and \
                 {MAX_VALUE_BYTES} bytes at most)"
            ));
        }
    }
    let mut allocations = 0usize;
    for (index, binding) in manifest.bindings.iter().enumerate() {
        if binding.path.len() > MAX_PATH_BYTES {
            problems.push(format!(
                "bindings[{index}]: a path has at most {MAX_PATH_BYTES} bytes"
            ));
        }
        if binding.ranges.len() > MAX_RANGES {
            problems.push(format!(
                "bindings[{index}]: at most {MAX_RANGES} ranges per binding"
            ));
            continue;
        }
        allocations += binding.ranges.len();
        for (r, values) in binding.ranges.iter().enumerate() {
            let label = format!("bindings[{index}].ranges[{r}]");
            if long_name(&values.range) || long_name(&values.pool) {
                problems.push(format!(
                    "{label}: a name has at most {MAX_NAME_BYTES} bytes"
                ));
            }
            if values.slots.len() > MAX_SLOTS {
                problems.push(format!("{label}: at most {MAX_SLOTS} slots"));
            } else if values.slots.iter().any(|slot| {
                long_name(&slot.slot)
                    || long_value(&slot.value)
                    || slot.last.as_deref().is_some_and(long_value)
            }) {
                problems.push(format!(
                    "{label}: a slot name or value is too long ({MAX_NAME_BYTES} and \
                     {MAX_VALUE_BYTES} bytes at most)"
                ));
            }
        }
    }
    if allocations > MAX_IMPORT_ALLOCATIONS {
        problems.push(format!(
            "{allocations} allocations; at most {MAX_IMPORT_ALLOCATIONS} in one import"
        ));
    }
    problems.into_vec()
}

/// An `evict` list's size, before any path is resolved or quoted (HR-9).
fn check_evict(evict: &[String]) -> Result<(), HostlerError> {
    if evict.len() > MAX_EVICT {
        return Err(bad_request(format!("at most {MAX_EVICT} evict paths")));
    }
    if evict.iter().any(|path| path.len() > MAX_PATH_BYTES) {
        return Err(bad_request(format!(
            "an evict path has at most {MAX_PATH_BYTES} bytes"
        )));
    }
    Ok(())
}

/// The import's refusal (the store's, too): every problem named, nothing changed.
pub fn import_refused(problems: &[String]) -> HostlerError {
    crate::contract::ranges::errors::conflict(
        "the import is refused; nothing was changed".into(),
        problems,
        "fix the manifest (the cut-over tool writes it), then rerun: hostler ranges import \
         <manifest.json>",
    )
}

/// The view's order: the declared ranges first, in declaration order and with their slots in
/// the declaration's order (bound by name); then the workspace's other allocations by name.
/// Returns the arranged allocations and the declared ranges without one.
pub fn arrange(
    allocations: Vec<RangeAllocation>,
    declared: &[RangeDecl],
) -> (Vec<RangeAllocation>, Vec<RangeDecl>) {
    let mut by_name: BTreeMap<String, RangeAllocation> = allocations
        .into_iter()
        .map(|allocation| (allocation.range.clone(), allocation))
        .collect();
    let mut arranged = Vec::new();
    let mut missing = Vec::new();
    for decl in declared {
        match by_name.remove(&decl.name) {
            Some(mut allocation) => {
                let same_set = allocation.slots.len() == decl.slots.len()
                    && decl
                        .slots
                        .iter()
                        .all(|slot| allocation.slots.iter().any(|value| &value.slot == slot));
                if same_set {
                    allocation.slots.sort_by_key(|value| {
                        decl.slots.iter().position(|slot| slot == &value.slot)
                    });
                }
                arranged.push(allocation);
            }
            None => missing.push(decl.clone()),
        }
    }
    arranged.extend(by_name.into_values());
    (arranged, missing)
}
