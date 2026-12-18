//! Contract types of ranges (P8a H1a; spec §5, plan "Design / Ranges"): machine-wide named
//! **pools**, a project's declared **ranges** (sent per request from the checkout's own
//! `hostler.toml`, never stored per project), a workspace's **allocations** (one value per slot,
//! bound by slot name), and the one-time **import** with its undo.
//!
//! Ranges are dedicated records, not claims: they are no `ResourceKind`, and no event carries
//! them (clients read `ranges.show` / `ranges.list` when they need them).
//!
//! Values travel as decimal strings: a port (`"12100"`), or a block pool's value, which keeps
//! its optional leading `+` (`"+79996660000"`). The engine compares them as u64.

use serde::{Deserialize, Serialize};

/// The reserved name of the machine's port pool. There is no default ports pool: a person sets
/// it (`hostler ranges pool set ports <A-B>`) or the import defines it.
pub const PORTS_POOL: &str = "ports";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RangePoolKind {
    /// The machine's port pool (`ports`): monotonic, a value is never issued twice.
    Ports,
    /// Aligned blocks of `size` values; a block is reissued after its workspace is forgotten.
    Block,
}

/// Who defined a pool: a person (`pool define` / `pool set`) or the one-time import.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RangeDefinedBy {
    Person,
    Import,
}

/// An inclusive run of values (`from..=to`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeRun {
    pub from: String,
    pub to: String,
}

/// A pool's definition, as a person or the import gives it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangePoolDefinition {
    pub name: String,
    pub kind: RangePoolKind,
    /// The bounds, inclusive.
    pub from: String,
    pub to: String,
    /// Block pools: the values per block. `None` for the ports pool.
    pub size: Option<u64>,
    /// Runs never issued (block pools: aligned to the blocks).
    pub reserved: Vec<RangeRun>,
}

/// A defined pool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangePool {
    pub definition: RangePoolDefinition,
    /// Ports: the high-water mark, the lowest value above every value ever issued or burned;
    /// `ensure` issues from it. `None` for block pools.
    pub high_water: Option<String>,
    pub defined_by: RangeDefinedBy,
    /// The import that defined it.
    pub import_id: Option<String>,
}

/// One `[ranges.<name>]` of a checkout's `hostler.toml`: the pool it draws from and its slot
/// names (ports: consecutive values, bound by name; block pools: exactly one slot).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeDecl {
    pub name: String,
    pub pool: String,
    pub slots: Vec<String>,
}

/// One slot's value: a port, or a block's first value with `last` its last one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeSlotValue {
    pub slot: String,
    pub value: String,
    /// A block's last value; `None` for a port.
    pub last: Option<String>,
}

/// A workspace's values for one declared range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeAllocation {
    pub workspace_id: String,
    pub workspace_path: String,
    pub range: String,
    pub pool: String,
    /// In the declaration's slot order.
    pub slots: Vec<RangeSlotValue>,
    /// 1 when allocated (or imported); +1 per reassign. A no-op `ensure` keeps it.
    pub generation: u64,
    pub allocated_at_ms: i64,
    /// The import that bound it.
    pub import_id: Option<String>,
}

/// `ranges.show`: a read. `workspace_id` comes from `workspace.lookup` (`None`: the checkout is
/// not a registered workspace, so it has no allocations); `declared` is the checkout's own
/// `[ranges]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangesShow {
    pub workspace_id: Option<String>,
    pub declared: Vec<RangeDecl>,
}

/// `ranges.ensure`: allocates the workspace's whole declared set in one transaction, or
/// nothing. The workspace's id and path are revalidated inside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangesEnsure {
    pub workspace_id: String,
    pub path: String,
    pub declared: Vec<RangeDecl>,
}

/// `ranges.show`'s and `ranges.ensure`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangesView {
    pub workspace_id: Option<String>,
    pub allocations: Vec<RangeAllocation>,
    /// Declared ranges without an allocation.
    pub missing: Vec<RangeDecl>,
    pub pools: Vec<RangePool>,
}

/// `ranges.reassign`: retires the range's old values and gives new ones, in one transaction.
/// An agent runs it only with the operator's explicit permission.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangesReassign {
    pub workspace_id: String,
    pub path: String,
    /// The checkout's own declaration of the range (H1a-1): its pool and its slot names, which
    /// may differ from the allocation's (a changed slot set is what reassign resolves).
    pub range: RangeDecl,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeReassignOutcome {
    pub allocation: RangeAllocation,
    /// The values retired (ports: never issued again).
    pub retired: Vec<RangeSlotValue>,
}

/// `ranges.pool_define` (person-only): defines a pool, or changes one already defined.
/// `evict`: workspace paths whose blocks the change may free, as the person confirmed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangePoolDefine {
    pub definition: RangePoolDefinition,
    pub evict: Vec<String>,
    pub person: bool,
}

/// `ranges.pool_set` (person-only): sets a pool's bounds (`hostler ranges pool set ports
/// <A-B>`). Ports are never evicted, only retired by reassign.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangePoolSet {
    pub name: String,
    pub from: String,
    pub to: String,
    pub evict: Vec<String>,
    pub person: bool,
}

/// `ranges.pool_define`'s and `ranges.pool_set`'s answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangePoolOutcome {
    pub pool: RangePool,
    /// The allocations the person's `evict` freed.
    pub evicted: Vec<RangeAllocation>,
    /// For example "the ephemeral range could not be read; not checked".
    pub warnings: Vec<String>,
}

/// The one-time import's manifest (P8b's cut-over tool writes it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeImportManifest {
    /// The pools to define; one that already exists refuses the whole import.
    pub pools: Vec<RangePoolDefinition>,
    /// Values never to be issued by `ensure` (ports): inclusive runs per pool.
    pub burn: Vec<RangeBurnRun>,
    /// Registered checkouts and their legacy values.
    pub bindings: Vec<RangeImportBinding>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeBurnRun {
    pub pool: String,
    pub from: String,
    pub to: String,
}

/// A checkout path and the values it keeps; a checkout without legacy values is not listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeImportBinding {
    pub path: String,
    pub ranges: Vec<RangeImportValues>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeImportValues {
    pub range: String,
    pub pool: String,
    pub slots: Vec<RangeSlotValue>,
}

/// `ranges.import` (person-only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangesImport {
    pub manifest: RangeImportManifest,
    pub person: bool,
}

/// `ranges.import_undo` (person-only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangesImportUndo {
    pub import_id: String,
    pub person: bool,
}

/// `ranges.import`'s and `ranges.import_undo`'s answer: the import as recorded in
/// `range_imports` (`pools` and `allocations` are its `created_json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RangeImportRecord {
    pub id: String,
    /// The SHA-256 of the manifest, as the service computed it.
    pub manifest_sha256: String,
    pub at_ms: i64,
    pub undone_at_ms: Option<i64>,
    /// The same manifest stands already: nothing was written; `id` is that import's.
    pub already_imported: bool,
    /// The pools it created.
    pub pools: Vec<RangePoolDefinition>,
    /// The allocations it bound (generation 1).
    pub allocations: Vec<RangeAllocation>,
    /// How many values the burn set holds.
    pub burned: u64,
    /// For example "the ephemeral range could not be read; not checked" when the import defined
    /// the ports pool (H1a-3). The answer's only: not in `created_json`, so undo never compares
    /// it; undo answers none.
    pub warnings: Vec<String>,
}

/// The ranges errors with their exact texts (the guide quotes them). Each names the case and
/// the command that resolves it.
pub mod errors {
    use serde_json::json;

    use super::{PORTS_POOL, RangePoolKind};
    use crate::contract::{ErrorCode, HostlerError};

    /// The person's command that defines `pool`.
    pub fn define_command(pool: &str) -> String {
        if pool == PORTS_POOL {
            "hostler ranges pool set ports <A-B>".into()
        } else {
            format!("hostler ranges pool define {pool} --kind block --from <v> --to <v> --size <n>")
        }
    }

    /// A declaration names a pool this machine has not defined. No allocator runs before a
    /// pool exists; there is no default ports pool.
    pub fn pool_missing(pool: &str) -> HostlerError {
        HostlerError {
            code: ErrorCode::RangePoolMissing,
            message: format!(
                "no pool named {pool} is defined on this machine; a person defines it. A person \
                 runs this; an agent asks the operator."
            ),
            details: json!({ "pool": pool }),
            recovery: Some(define_command(pool)),
        }
    }

    /// No value is left: ports past the pool's upper bound (pruning never cures it), or no free
    /// aligned block.
    pub fn exhausted(pool: &str, kind: RangePoolKind, mark: Option<&str>) -> HostlerError {
        let (message, recovery) = match kind {
            RangePoolKind::Ports => (
                format!(
                    "the pool {pool} is exhausted: values are issued from {} and none is left \
                     below its upper bound; ports are never reissued, so only a wider pool helps",
                    mark.unwrap_or("its high-water mark")
                ),
                format!("hostler ranges pool set {pool} <wider A-B>"),
            ),
            RangePoolKind::Block => (
                format!("the pool {pool} has no free block left"),
                format!(
                    "hostler workspace prune --dry-run lists the gone checkouts whose blocks a \
                     prune would free; an agent runs hostler workspace prune only with the \
                     operator's explicit permission. Or a person widens the pool: {}",
                    define_command(pool)
                ),
            ),
        };
        HostlerError {
            code: ErrorCode::RangeExhausted,
            message,
            details: json!({ "pool": pool, "high_water": mark }),
            recovery: Some(recovery),
        }
    }

    /// `range_conflict`: a pool conflict, changed slots, an import refused or an undo refused.
    /// `problems` names each item; `recovery` is the command that resolves it.
    pub fn conflict(message: String, problems: &[String], recovery: &str) -> HostlerError {
        HostlerError {
            code: ErrorCode::RangeConflict,
            message,
            details: json!({ "problems": problems }),
            recovery: Some(recovery.into()),
        }
    }

    /// The workspace's slots for `range` differ from its allocation's (P-18): refused until a
    /// reassign.
    pub fn slots_changed(range: &str) -> HostlerError {
        conflict(
            format!(
                "the slots of range {range} changed in hostler.toml; this workspace keeps its \
                 values until they are reassigned (an agent runs it only with the operator's \
                 explicit permission)"
            ),
            &[format!("{range}: slots changed")],
            &format!("hostler ranges reassign {range}"),
        )
    }

    /// A person-only ranges or workspace call without the person's confirmation (P2-8), as
    /// `devices.*` refuse theirs. `command`: the command after `hostler`, e.g. `ranges pool set
    /// ports <A-B>`.
    pub fn person_required(command: &str) -> HostlerError {
        HostlerError {
            code: ErrorCode::PermissionDenied,
            message: format!(
                "`hostler {command}` needs a person at a terminal. A person runs this; an agent \
                 asks the operator."
            ),
            details: json!({ "command": command }),
            recovery: Some(format!("hostler {command}")),
        }
    }
}

/// Values for the contract tests (here, in `wire.rs` and in the Swift fixtures).
#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn ports_definition() -> RangePoolDefinition {
        RangePoolDefinition {
            name: PORTS_POOL.into(),
            kind: RangePoolKind::Ports,
            from: "12100".into(),
            to: "12999".into(),
            size: None,
            reserved: Vec::new(),
        }
    }

    pub fn block_definition() -> RangePoolDefinition {
        RangePoolDefinition {
            name: "stage-phones".into(),
            kind: RangePoolKind::Block,
            from: "+15550000000".into(),
            to: "+15550009999".into(),
            size: Some(100),
            reserved: vec![RangeRun {
                from: "+15550009900".into(),
                to: "+15550009999".into(),
            }],
        }
    }

    pub fn ports_pool() -> RangePool {
        RangePool {
            definition: ports_definition(),
            high_water: Some("12102".into()),
            defined_by: RangeDefinedBy::Person,
            import_id: None,
        }
    }

    pub fn block_pool() -> RangePool {
        RangePool {
            definition: block_definition(),
            high_water: None,
            defined_by: RangeDefinedBy::Import,
            import_id: Some("imp-1".into()),
        }
    }

    pub fn metro_decl() -> RangeDecl {
        RangeDecl {
            name: "metro".into(),
            pool: PORTS_POOL.into(),
            slots: vec!["app".into(), "admin".into()],
        }
    }

    pub fn phones_decl() -> RangeDecl {
        RangeDecl {
            name: "stage-phones".into(),
            pool: "stage-phones".into(),
            slots: vec!["block".into()],
        }
    }

    pub fn metro_allocation() -> RangeAllocation {
        RangeAllocation {
            workspace_id: "ws-1".into(),
            workspace_path: "/work/app".into(),
            range: "metro".into(),
            pool: PORTS_POOL.into(),
            slots: vec![
                RangeSlotValue {
                    slot: "app".into(),
                    value: "12100".into(),
                    last: None,
                },
                RangeSlotValue {
                    slot: "admin".into(),
                    value: "12101".into(),
                    last: None,
                },
            ],
            generation: 1,
            allocated_at_ms: 1_000,
            import_id: None,
        }
    }

    pub fn block_allocation() -> RangeAllocation {
        RangeAllocation {
            workspace_id: "ws-1".into(),
            workspace_path: "/work/app".into(),
            range: "stage-phones".into(),
            pool: "stage-phones".into(),
            slots: vec![RangeSlotValue {
                slot: "block".into(),
                value: "+15550000000".into(),
                last: Some("+15550000099".into()),
            }],
            generation: 1,
            allocated_at_ms: 1_000,
            import_id: Some("imp-1".into()),
        }
    }

    pub fn view() -> RangesView {
        RangesView {
            workspace_id: Some("ws-1".into()),
            allocations: vec![metro_allocation()],
            missing: vec![phones_decl()],
            pools: vec![ports_pool(), block_pool()],
        }
    }

    pub fn manifest() -> RangeImportManifest {
        RangeImportManifest {
            pools: vec![ports_definition(), block_definition()],
            burn: vec![RangeBurnRun {
                pool: PORTS_POOL.into(),
                from: "12100".into(),
                to: "12163".into(),
            }],
            bindings: vec![RangeImportBinding {
                path: "/work/app".into(),
                ranges: vec![RangeImportValues {
                    range: "stage-phones".into(),
                    pool: "stage-phones".into(),
                    slots: block_allocation().slots,
                }],
            }],
        }
    }

    pub fn import_record() -> RangeImportRecord {
        RangeImportRecord {
            id: "imp-1".into(),
            manifest_sha256: "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
                .into(),
            at_ms: 2_000,
            undone_at_ms: None,
            already_imported: false,
            // H1a-2-3: the manifest's pools, ports included (the warning is about that one).
            pools: vec![ports_definition(), block_definition()],
            allocations: vec![block_allocation()],
            burned: 64,
            warnings: vec!["the ephemeral range could not be read; not checked".into()],
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::fixtures::*;
    use super::*;
    use crate::contract::ErrorCode;

    #[test]
    fn ranges_types_have_the_wire_shape() {
        assert_eq!(
            serde_json::to_value(block_allocation()).unwrap(),
            json!({
                "workspace_id": "ws-1",
                "workspace_path": "/work/app",
                "range": "stage-phones",
                "pool": "stage-phones",
                "slots": [{"slot": "block", "value": "+15550000000", "last": "+15550000099"}],
                "generation": 1,
                "allocated_at_ms": 1_000,
                "import_id": "imp-1"
            })
        );
        assert_eq!(
            serde_json::to_value(ports_definition()).unwrap(),
            json!({
                "name": "ports",
                "kind": "ports",
                "from": "12100",
                "to": "12999",
                "size": null,
                "reserved": []
            })
        );
        assert_eq!(
            serde_json::to_value(RangeDefinedBy::Import).unwrap(),
            json!("import")
        );
        for value in [
            serde_json::to_value(view()).unwrap(),
            serde_json::to_value(manifest()).unwrap(),
            serde_json::to_value(import_record()).unwrap(),
        ] {
            assert!(value.is_object());
        }
        let back: RangesView =
            serde_json::from_value(serde_json::to_value(view()).unwrap()).unwrap();
        assert_eq!(back, view());
        let back: RangeImportRecord =
            serde_json::from_value(serde_json::to_value(import_record()).unwrap()).unwrap();
        assert_eq!(back, import_record());
    }

    #[test]
    fn ranges_error_texts_are_exact() {
        let e = errors::pool_missing("ports");
        assert_eq!(e.code, ErrorCode::RangePoolMissing);
        assert_eq!(
            e.recovery.as_deref(),
            Some("hostler ranges pool set ports <A-B>")
        );
        let e = errors::pool_missing("stage-phones");
        assert_eq!(
            e.recovery.as_deref(),
            Some(
                "hostler ranges pool define stage-phones --kind block --from <v> --to <v> --size \
                 <n>"
            )
        );
        let e = errors::exhausted("ports", RangePoolKind::Ports, Some("13000"));
        assert_eq!(e.code, ErrorCode::RangeExhausted);
        assert!(e.message.contains("issued from 13000"), "{}", e.message);
        assert_eq!(
            e.recovery.as_deref(),
            Some("hostler ranges pool set ports <wider A-B>")
        );
        assert!(!e.recovery.as_deref().unwrap().contains("prune"));
        // H1a-9: pruning forgets workspaces: a preview first, and the operator's permission.
        let e = errors::exhausted("stage-phones", RangePoolKind::Block, None);
        assert_eq!(e.code, ErrorCode::RangeExhausted);
        assert_eq!(
            e.recovery.as_deref(),
            Some(
                "hostler workspace prune --dry-run lists the gone checkouts whose blocks a prune \
                 would free; an agent runs hostler workspace prune only with the operator's \
                 explicit permission. Or a person widens the pool: hostler ranges pool define \
                 stage-phones --kind block --from <v> --to <v> --size <n>"
            )
        );
        let e = errors::slots_changed("metro");
        assert_eq!(e.code, ErrorCode::RangeConflict);
        assert_eq!(e.recovery.as_deref(), Some("hostler ranges reassign metro"));
        assert_eq!(e.details, json!({ "problems": ["metro: slots changed"] }));
        let e = errors::person_required("ranges pool set ports <A-B>");
        assert_eq!(e.code, ErrorCode::PermissionDenied);
        assert_eq!(
            e.message,
            "`hostler ranges pool set ports <A-B>` needs a person at a terminal. A person runs \
             this; an agent asks the operator."
        );
        assert_eq!(
            e.recovery.as_deref(),
            Some("hostler ranges pool set ports <A-B>")
        );
    }

    #[test]
    fn ranges_error_codes_on_the_wire() {
        for (code, wire) in [
            (ErrorCode::RangePoolMissing, "range_pool_missing"),
            (ErrorCode::RangeExhausted, "range_exhausted"),
            (ErrorCode::RangeConflict, "range_conflict"),
        ] {
            assert_eq!(serde_json::to_value(code).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<ErrorCode>(json!(wire)).unwrap(),
                code
            );
        }
    }
}
