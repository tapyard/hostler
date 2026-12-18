//! The ranges engine and its store, at the engine boundary (P8a H1b; plan "Task H1b",
//! "Design / Ranges", "Review Focus" 1). Workspace rows are seeded directly; `workspace forget`
//! (H2) is simulated by its ranges part (`Store::release_workspace_ranges`) plus the
//! `forgotten_workspaces` row it records. Every path and value here is synthetic.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use hostler::contract::ErrorCode;
use hostler::contract::ranges::{
    PORTS_POOL, RangeAllocation, RangeBurnRun, RangeDecl, RangeImportBinding, RangeImportManifest,
    RangeImportValues, RangePoolDefinition, RangePoolKind, RangeRun, RangeSlotValue,
};
use hostler::heavy::engine::Clock;
use hostler::ranges::pools::EPHEMERAL_UNREAD;
use hostler::ranges::{FixedEphemeral, IdentifiedWorkspace, RangesEngine};
use hostler::store::Store;
use rusqlite::Connection;
use tempfile::TempDir;

// ---------------------------------------------------------------------------------------------
// The rig

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

/// A store file, an engine on it, and raw access for seeding and snapshots.
struct Rig {
    _dir: TempDir,
    db: PathBuf,
    engine: RangesEngine,
}

const EPHEMERAL: (u16, u16) = (49152, 65535);
const PHONES: &str = "stage-phones";

impl Rig {
    fn new() -> Rig {
        Rig::with_probe(Ok(EPHEMERAL))
    }

    fn with_probe(probe: Result<(u16, u16), String>) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hostler.db");
        let engine = engine_on(&db, probe);
        // Workspaces belong to a project (the store enforces its foreign keys).
        Connection::open(&db)
            .unwrap()
            .execute(
                "INSERT INTO projects (id, common_dir, name, created_at_ms) \
                 VALUES ('project-1', '/work/project/.git', 'project', 1)",
                [],
            )
            .unwrap();
        Rig {
            _dir: dir,
            db,
            engine,
        }
    }

    fn raw(&self) -> Connection {
        let conn = Connection::open(&self.db).unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        conn
    }

    /// A registered workspace row: id `ws-<name>`, path `/work/<name>`.
    fn workspace(&self, name: &str) -> Ws {
        let ws = Ws::new(name);
        self.engine
            .store()
            .upsert_workspace(&ws.id, "project-1", &ws.path, &ws.git_dir, 1)
            .unwrap();
        ws
    }

    /// A registered workspace row with any id and path (two ids may share a path).
    fn workspace_at(&self, id: &str, path: &str) -> Ws {
        let ws = Ws {
            id: id.into(),
            path: path.into(),
            git_dir: format!("{path}/.git"),
        };
        self.engine
            .store()
            .upsert_workspace(&ws.id, "project-1", &ws.path, &ws.git_dir, 1)
            .unwrap();
        ws
    }

    /// `workspace forget`'s ranges part and its forgotten-id row (H2's, simulated).
    fn forget(&self, ws: &Ws) -> Vec<RangeAllocation> {
        let released = self
            .engine
            .store()
            .release_workspace_ranges(&ws.id)
            .unwrap();
        let conn = self.raw();
        conn.execute(
            "INSERT INTO forgotten_workspaces (id, at_ms) VALUES (?1, 1)",
            [&ws.id],
        )
        .unwrap();
        conn.execute("DELETE FROM workspaces WHERE id = ?1", [&ws.id])
            .unwrap();
        released
    }

    fn set_ports(&self, from: &str, to: &str) {
        self.engine.pool_set(PORTS_POOL, from, to, &[]).unwrap();
    }

    fn define(&self, definition: &RangePoolDefinition) {
        self.engine.pool_define(definition, &[]).unwrap();
    }

    fn ensure(&self, ws: &Ws, declared: &[RangeDecl]) -> Vec<RangeAllocation> {
        self.engine
            .ensure(&ws.id, &ws.path, declared)
            .unwrap_or_else(|e| panic!("ensure {}: {e:?}", ws.path))
            .allocations
    }

    fn ensure_err(&self, ws: &Ws, declared: &[RangeDecl]) -> hostler::contract::HostlerError {
        self.engine
            .ensure(&ws.id, &ws.path, declared)
            .expect_err("expected a refusal")
    }

    /// Every ranges row and every claim, as text: "changes nothing" compares two of these.
    fn snapshot(&self) -> Vec<String> {
        let conn = self.raw();
        let mut out = Vec::new();
        for table in [
            "range_pools",
            "range_issued",
            "range_allocations",
            "range_imports",
            "forgotten_workspaces",
            "claims",
            "workspaces",
        ] {
            let mut stmt = conn
                .prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))
                .unwrap();
            let columns = stmt.column_count();
            let mut rows = stmt.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                let cells: Vec<String> = (0..columns)
                    .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                    .collect();
                out.push(format!("{table}: {}", cells.join(" | ")));
            }
        }
        out
    }

    fn issued(&self, pool: &str) -> Vec<u64> {
        let conn = self.raw();
        let mut stmt = conn
            .prepare("SELECT value FROM range_issued WHERE pool = ?1 ORDER BY value")
            .unwrap();
        stmt.query_map([pool], |row| row.get::<_, i64>(0))
            .unwrap()
            .map(|v| v.unwrap() as u64)
            .collect()
    }

    fn claims(&self) -> i64 {
        self.raw()
            .query_row("SELECT COUNT(*) FROM claims", [], |row| row.get(0))
            .unwrap()
    }
}

fn engine_on(db: &Path, probe: Result<(u16, u16), String>) -> RangesEngine {
    RangesEngine::new(
        Store::open(db).unwrap(),
        Arc::new(TestClock(AtomicI64::new(1_000))),
        Arc::new(FixedEphemeral(probe)),
    )
}

#[derive(Clone, Debug)]
struct Ws {
    id: String,
    path: String,
    git_dir: String,
}

impl Ws {
    fn new(name: &str) -> Ws {
        Ws {
            id: format!("ws-{name}"),
            path: format!("/work/{name}"),
            git_dir: format!("/work/{name}/.git"),
        }
    }

    fn identified(&self) -> IdentifiedWorkspace {
        IdentifiedWorkspace {
            id: self.id.clone(),
            git_dir: self.git_dir.clone(),
        }
    }
}

fn decl(name: &str, pool: &str, slots: &[&str]) -> RangeDecl {
    RangeDecl {
        name: name.into(),
        pool: pool.into(),
        slots: slots.iter().map(|s| (*s).into()).collect(),
    }
}

fn metro() -> RangeDecl {
    decl("metro", PORTS_POOL, &["looky", "pulse"])
}

fn phones() -> RangeDecl {
    decl(PHONES, PHONES, &["block"])
}

/// `+79990000000`..`+79990000999` in blocks of 100, the last block reserved.
fn phones_pool() -> RangePoolDefinition {
    block_pool(
        PHONES,
        "+79990000000",
        "+79990000999",
        100,
        &[("+79990000900", "+79990000999")],
    )
}

fn block_pool(
    name: &str,
    from: &str,
    to: &str,
    size: u64,
    reserved: &[(&str, &str)],
) -> RangePoolDefinition {
    RangePoolDefinition {
        name: name.into(),
        kind: RangePoolKind::Block,
        from: from.into(),
        to: to.into(),
        size: Some(size),
        reserved: reserved
            .iter()
            .map(|(from, to)| RangeRun {
                from: (*from).into(),
                to: (*to).into(),
            })
            .collect(),
    }
}

fn ports_pool(from: &str, to: &str) -> RangePoolDefinition {
    RangePoolDefinition {
        name: PORTS_POOL.into(),
        kind: RangePoolKind::Ports,
        from: from.into(),
        to: to.into(),
        size: None,
        reserved: Vec::new(),
    }
}

/// `slot=value` pairs of an allocation, in its order.
fn values(allocation: &RangeAllocation) -> Vec<String> {
    allocation
        .slots
        .iter()
        .map(|v| match &v.last {
            Some(last) => format!("{}={}..{}", v.slot, v.value, last),
            None => format!("{}={}", v.slot, v.value),
        })
        .collect()
}

fn find<'a>(allocations: &'a [RangeAllocation], range: &str) -> &'a RangeAllocation {
    allocations
        .iter()
        .find(|a| a.range == range)
        .unwrap_or_else(|| panic!("no {range} in {allocations:?}"))
}

fn problems(error: &hostler::contract::HostlerError) -> Vec<String> {
    error.details["problems"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|p| p.as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// Ports

#[test]
fn no_allocator_runs_before_a_pool_exists() {
    let rig = Rig::new();
    let a = rig.workspace("a");
    let before = rig.snapshot();
    let e = rig.ensure_err(&a, &[metro()]);
    assert_eq!(e.code, ErrorCode::RangePoolMissing);
    assert_eq!(
        e.recovery.as_deref(),
        Some("hostler ranges pool set ports <A-B>")
    );
    let e = rig.ensure_err(&a, &[phones()]);
    assert_eq!(e.code, ErrorCode::RangePoolMissing);
    assert_eq!(e.details["pool"], PHONES);
    assert_eq!(rig.snapshot(), before);
    // A block pool is never defined by `pool set`.
    let e = rig
        .engine
        .pool_set(PHONES, "+79990000000", "+79990000999", &[])
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::RangePoolMissing);
}

#[test]
fn ports_are_monotonic_across_reassign_forget_and_a_regrow() {
    let rig = Rig::new();
    rig.set_ports("12100", "12105");
    let (a, b, c, d) = (
        rig.workspace("a"),
        rig.workspace("b"),
        rig.workspace("c"),
        rig.workspace("d"),
    );

    let first = rig.ensure(&a, &[metro()]);
    assert_eq!(values(&first[0]), ["looky=12100", "pulse=12101"]);
    assert_eq!(first[0].generation, 1);

    let reassigned = rig.engine.reassign(&a.id, &a.path, &metro()).unwrap();
    assert_eq!(
        values(&reassigned.allocation),
        ["looky=12102", "pulse=12103"]
    );
    assert_eq!(reassigned.allocation.generation, 2);
    assert_eq!(
        reassigned
            .retired
            .iter()
            .map(|v| v.value.as_str())
            .collect::<Vec<_>>(),
        ["12100", "12101"]
    );

    assert_eq!(
        values(&rig.ensure(&b, &[metro()])[0]),
        ["looky=12104", "pulse=12105"]
    );

    // Exhausted: the error names the pool, the mark and the person's command.
    let e = rig.ensure_err(&c, &[metro()]);
    assert_eq!(e.code, ErrorCode::RangeExhausted);
    assert!(e.message.contains("issued from 12106"), "{}", e.message);
    assert_eq!(e.details["pool"], "ports");
    assert_eq!(e.details["high_water"], "12106");
    assert_eq!(
        e.recovery.as_deref(),
        Some("hostler ranges pool set ports <wider A-B>")
    );

    // Forgetting a workspace never cures it: its ports stay retired.
    rig.forget(&b);
    assert_eq!(
        rig.ensure_err(&c, &[metro()]).code,
        ErrorCode::RangeExhausted
    );

    // Growing the upper bound keeps everything, and issues upward from the mark.
    let grown = rig
        .engine
        .pool_set(PORTS_POOL, "12100", "12199", &[])
        .unwrap();
    assert_eq!(grown.pool.high_water.as_deref(), Some("12106"));
    assert_eq!(
        values(&rig.ensure(&c, &[metro()])[0]),
        ["looky=12106", "pulse=12107"]
    );
    assert_eq!(
        values(&rig.ensure(&d, &[metro()])[0]),
        ["looky=12108", "pulse=12109"]
    );
    assert_eq!(rig.issued(PORTS_POOL), (12100..=12109).collect::<Vec<_>>());
}

#[test]
fn a_shrink_below_an_issued_value_or_a_live_allocation_is_refused() {
    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    let (a, b) = (rig.workspace("a"), rig.workspace("b"));
    rig.ensure(&a, &[metro()]);
    rig.ensure(&b, &[metro()]);
    rig.forget(&b); // 12102..12103 stay issued
    let before = rig.snapshot();

    let e = rig
        .engine
        .pool_set(PORTS_POOL, "12100", "12102", &[])
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::RangeConflict);
    assert!(
        problems(&e)[0].contains("12102 is below 12103"),
        "{:?}",
        problems(&e)
    );
    // The lower bound past a live allocation.
    let e = rig
        .engine
        .pool_set(PORTS_POOL, "12101", "12999", &[])
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::RangeConflict);
    assert_eq!(
        problems(&e),
        ["range metro of /work/a (ws-a): port 12100 falls outside 12101-12999"]
    );
    // Ports are never evicted.
    let e = rig
        .engine
        .pool_set(PORTS_POOL, "12100", "12999", std::slice::from_ref(&a.path))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);
    assert!(e.message.contains("never evicted"), "{}", e.message);
    assert_eq!(rig.snapshot(), before);
}

#[test]
fn the_ports_pool_avoids_the_ephemeral_range_and_the_fixed_ports() {
    let rig = Rig::new();
    let before = rig.snapshot();
    let e = rig
        .engine
        .pool_set(PORTS_POOL, "49000", "49200", &[])
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);
    assert!(
        e.message
            .contains("overlaps the OS ephemeral range 49152-65535"),
        "{}",
        e.message
    );
    for (from, to, port) in [
        ("5000", "5100", "5037"),
        ("8000", "8081", "8081"),
        ("8082", "8200", "8082"),
    ] {
        let e = rig.engine.pool_set(PORTS_POOL, from, to, &[]).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadRequest);
        assert!(
            e.message.contains(&format!("must not contain {port}")),
            "{}",
            e.message
        );
    }
    let e = rig
        .engine
        .pool_set(PORTS_POOL, "80", "900", &[])
        .unwrap_err();
    assert!(e.message.contains("privileged"), "{}", e.message);
    assert_eq!(rig.snapshot(), before);

    let set = rig
        .engine
        .pool_set(PORTS_POOL, "12100", "12999", &[])
        .unwrap();
    assert!(set.warnings.is_empty());
}

#[test]
fn an_unreadable_probe_sets_the_pool_with_a_warning() {
    let rig = Rig::with_probe(Err("sysctl failed".into()));
    let set = rig
        .engine
        .pool_set(PORTS_POOL, "49000", "49200", &[])
        .unwrap();
    assert_eq!(set.warnings, [EPHEMERAL_UNREAD]);
    assert_eq!(set.pool.definition, ports_pool("49000", "49200"));
    assert_eq!(set.pool.high_water.as_deref(), Some("49000"));
}

// ---------------------------------------------------------------------------------------------
// Blocks

#[test]
fn blocks_are_reused_lowest_first_after_forget_and_keep_their_plus() {
    let rig = Rig::new();
    rig.define(&phones_pool());
    let ws: Vec<Ws> = (0..12).map(|n| rig.workspace(&format!("w{n}"))).collect();

    let first: Vec<String> = ws[..3]
        .iter()
        .map(|w| values(&rig.ensure(w, &[phones()])[0]).join(","))
        .collect();
    assert_eq!(
        first,
        [
            "block=+79990000000..+79990000099",
            "block=+79990000100..+79990000199",
            "block=+79990000200..+79990000299"
        ]
    );
    let released = rig.forget(&ws[1]);
    assert_eq!(released.len(), 1);
    assert_eq!(
        values(&rig.ensure(&ws[3], &[phones()])[0]),
        ["block=+79990000100..+79990000199"]
    );
    assert_eq!(
        values(&rig.ensure(&ws[4], &[phones()])[0]),
        ["block=+79990000300..+79990000399"]
    );
    // The reserved last block is never issued: nine blocks in all.
    for w in &ws[5..10] {
        rig.ensure(w, &[phones()]);
    }
    let e = rig.ensure_err(&ws[10], &[phones()]);
    assert_eq!(e.code, ErrorCode::RangeExhausted);
    assert!(e.recovery.as_deref().unwrap().contains("workspace prune"));
    let all = rig.engine.list().unwrap();
    assert!(
        all.iter()
            .all(|a| !a.slots[0].value.starts_with("+799900009")),
        "{all:?}"
    );
    assert_eq!(all.len(), 9);
}

#[test]
fn reserved_runs_in_the_middle_are_skipped() {
    let rig = Rig::new();
    rig.define(&block_pool("ids", "1000", "1999", 100, &[("1100", "1299")]));
    let (a, b) = (rig.workspace("a"), rig.workspace("b"));
    let d = decl("ids", "ids", &["block"]);
    assert_eq!(
        values(&rig.ensure(&a, std::slice::from_ref(&d))[0]),
        ["block=1000..1099"]
    );
    assert_eq!(values(&rig.ensure(&b, &[d])[0]), ["block=1300..1399"]);
}

#[test]
fn a_misaligned_resize_is_refused_while_it_conflicts_and_evict_frees_it() {
    let rig = Rig::new();
    rig.define(&phones_pool());
    let (a, b) = (rig.workspace("a"), rig.workspace("b"));
    rig.ensure(&a, &[phones()]); // +..000..099
    rig.ensure(&b, &[phones()]); // +..100..199
    let before = rig.snapshot();

    let mut resized = phones_pool();
    resized.size = Some(150);
    resized.reserved = vec![RangeRun {
        from: "+79990000900".into(),
        to: "+79990000999".into(),
    }];
    // Reserved runs are checked against the new size too: 900 is 6·150.
    let e = rig.engine.pool_define(&resized, &[]).unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest, "{e:?}");
    resized.reserved.clear();
    let e = rig.engine.pool_define(&resized, &[]).unwrap_err();
    assert_eq!(e.code, ErrorCode::RangeConflict);
    assert_eq!(
        problems(&e),
        [
            "range stage-phones of /work/a (ws-a): +79990000000 would be not an aligned block \
             of the pool",
            "range stage-phones of /work/b (ws-b): +79990000100 would be not an aligned block \
             of the pool"
        ]
    );
    assert!(e.recovery.as_deref().unwrap().contains("--evict"));
    // Evicting only one still conflicts, and changes nothing.
    let e = rig
        .engine
        .pool_define(&resized, std::slice::from_ref(&b.path))
        .unwrap_err();
    assert_eq!(problems(&e).len(), 1);
    assert_eq!(rig.snapshot(), before);
    // A path that holds nothing in the pool is named.
    let e = rig
        .engine
        .pool_define(
            &resized,
            &[a.path.clone(), b.path.clone(), "/work/none".into()],
        )
        .unwrap_err();
    assert_eq!(problems(&e), ["/work/none: not a registered workspace"]);

    let changed = rig
        .engine
        .pool_define(&resized, &[a.path.clone(), b.path.clone()])
        .unwrap();
    assert_eq!(
        changed
            .evicted
            .iter()
            .map(|a| a.workspace_id.as_str())
            .collect::<Vec<_>>(),
        ["ws-a", "ws-b"]
    );
    assert_eq!(changed.pool.definition.size, Some(150));
    assert!(rig.engine.list().unwrap().is_empty());
    assert_eq!(
        values(&rig.ensure(&a, &[phones()])[0]),
        ["block=+79990000000..+79990000149"]
    );

    // A resize that keeps every live block aligned needs no eviction: 150 → 50.
    let mut smaller = resized.clone();
    smaller.size = Some(50);
    let e = rig.engine.pool_define(&smaller, &[]).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::RangeConflict,
        "a 150 block is no 50 block"
    );
    let mut wider = resized.clone();
    wider.to = "+79990001949".into();
    rig.engine.pool_define(&wider, &[]).unwrap();
}

#[test]
fn block_values_overflow_and_mixed_forms_are_refused() {
    let rig = Rig::new();
    let before = rig.snapshot();
    for definition in [
        block_pool("p", "+79990000000", "+799900009999", 100, &[]),
        block_pool("p", "+79990000000", "79990000999", 100, &[]),
        block_pool("p", "99999999999999999999", "99999999999999999999", 1, &[]),
        block_pool("p", "1000", "1999", 0, &[]),
        block_pool("p", "1999", "1000", 10, &[]),
        block_pool("p", "1000", "1999", 100, &[("1050", "1149")]),
        block_pool(
            "p",
            "1000",
            "1999",
            100,
            &[("1100", "1299"), ("1200", "1299")],
        ),
        block_pool("Bad", "1000", "1999", 100, &[]),
        block_pool(PORTS_POOL, "1000", "1999", 100, &[]),
    ] {
        let e = rig.engine.pool_define(&definition, &[]).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadRequest, "{definition:?}: {e:?}");
    }
    assert_eq!(rig.snapshot(), before);
}

#[test]
fn large_unsigned_block_values_round_trip_through_the_store() {
    let rig = Rig::new();
    let top = block_pool(
        "top",
        "18446744073709551000",
        "18446744073709551615",
        100,
        &[],
    );
    rig.define(&top);
    let a = rig.workspace("a");
    let d = decl("top", "top", &["block"]);
    let made = rig.ensure(&a, std::slice::from_ref(&d));
    assert_eq!(
        values(&made[0]),
        ["block=18446744073709551000..18446744073709551099"]
    );
    // A huge block size (above i64::MAX) is stored bit for bit.
    let huge = block_pool(
        "huge",
        "00000000000000000000",
        "18446744073709551615",
        1 << 63 | 1,
        &[],
    );
    rig.define(&huge);
    drop(rig.engine);
    let again = engine_on(&rig.db, Ok(EPHEMERAL));
    let pools = again.store().range_pools().unwrap();
    assert_eq!(
        pools
            .iter()
            .find(|p| p.definition.name == "huge")
            .unwrap()
            .definition,
        huge
    );
    assert_eq!(
        pools
            .iter()
            .find(|p| p.definition.name == "top")
            .unwrap()
            .definition,
        top
    );
    let view = again.show(Some(&a.id), &[d]).unwrap();
    assert_eq!(view.allocations, made);
}

// ---------------------------------------------------------------------------------------------
// Declarations

#[test]
fn a_slot_reorder_keeps_values_by_name() {
    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    let a = rig.workspace("a");
    rig.ensure(&a, &[metro()]);
    let reordered = decl("metro", PORTS_POOL, &["pulse", "looky"]);
    let view = rig
        .engine
        .ensure(&a.id, &a.path, std::slice::from_ref(&reordered))
        .unwrap();
    assert_eq!(values(&view.allocations[0]), ["pulse=12101", "looky=12100"]);
    assert_eq!(view.allocations[0].generation, 1);
    assert!(view.missing.is_empty());
    let shown = rig.engine.show(Some(&a.id), &[reordered]).unwrap();
    assert_eq!(
        values(&shown.allocations[0]),
        ["pulse=12101", "looky=12100"]
    );
}

#[test]
fn a_slot_set_change_is_a_conflict_until_a_reassign_adopts_it() {
    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    rig.define(&phones_pool());
    let a = rig.workspace("a");
    rig.ensure(&a, &[metro(), phones()]);
    let before = rig.snapshot();

    let changed = decl("metro", PORTS_POOL, &["looky", "pulse", "admin"]);
    let e = rig.ensure_err(&a, &[changed.clone(), phones()]);
    assert_eq!(e.code, ErrorCode::RangeConflict);
    assert!(
        e.message.contains("slots of range metro changed"),
        "{}",
        e.message
    );
    assert_eq!(problems(&e), ["metro: slots changed"]);
    assert_eq!(e.recovery.as_deref(), Some("hostler ranges reassign metro"));
    // A renamed block slot too; and a range moved to another pool.
    let e = rig.ensure_err(&a, &[metro(), decl(PHONES, PHONES, &["phones"])]);
    assert_eq!(problems(&e), [format!("{PHONES}: slots changed")]);
    let e = rig.ensure_err(&a, &[metro(), decl(PHONES, "other", &["block"])]);
    assert_eq!(e.code, ErrorCode::RangePoolMissing);
    rig.define(&block_pool("other", "1000", "1999", 10, &[]));
    let e = rig.ensure_err(&a, &[metro(), decl(PHONES, "other", &["block"])]);
    assert_eq!(problems(&e), [format!("{PHONES}: pool changed")]);
    rig.engine.pool_define(&phones_pool(), &[]).unwrap(); // identical: a no-op
    let other = rig.snapshot();
    assert_eq!(&other[1..], &before[..]); // only the new pool row was added

    let outcome = rig.engine.reassign(&a.id, &a.path, &changed).unwrap();
    assert_eq!(
        values(&outcome.allocation),
        ["looky=12102", "pulse=12103", "admin=12104"]
    );
    assert_eq!(outcome.allocation.generation, 2);
    let renamed = decl(PHONES, PHONES, &["phones"]);
    let block = rig.engine.reassign(&a.id, &a.path, &renamed).unwrap();
    // The old block is freed first, so the same block comes back under the new slot name.
    assert_eq!(
        values(&block.allocation),
        ["phones=+79990000000..+79990000099"]
    );
    assert_eq!(block.allocation.generation, 2);
    assert_eq!(rig.ensure(&a, &[changed, renamed]).len(), 2);

    let e = rig
        .engine
        .reassign(&a.id, &a.path, &decl("nothing", PORTS_POOL, &["x"]))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);
}

#[test]
fn two_declarations_draw_from_one_pool() {
    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    rig.define(&phones_pool());
    let a = rig.workspace("a");
    let made = rig.ensure(
        &a,
        &[
            metro(),
            decl("admin", PORTS_POOL, &["web"]),
            phones(),
            decl("spare-phones", PHONES, &["block"]),
        ],
    );
    assert_eq!(values(find(&made, "metro")), ["looky=12100", "pulse=12101"]);
    assert_eq!(values(find(&made, "admin")), ["web=12102"]);
    assert_eq!(
        values(find(&made, PHONES)),
        ["block=+79990000000..+79990000099"]
    );
    assert_eq!(
        values(find(&made, "spare-phones")),
        ["block=+79990000100..+79990000199"]
    );
    // A block pool takes exactly one slot.
    let e = rig.ensure_err(&a, &[decl("two", PHONES, &["a", "b"])]);
    assert_eq!(e.code, ErrorCode::ConfigInvalid);
    // Invalid declarations over the wire.
    let e = rig.ensure_err(&a, &[metro(), metro()]);
    assert_eq!(e.code, ErrorCode::ConfigInvalid);
    assert!(problems(&e).contains(&"ranges.metro: declared twice".to_string()));
}

#[test]
fn an_ensure_failing_on_its_second_range_leaves_nothing() {
    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    rig.define(&block_pool("one", "1000", "1099", 100, &[]));
    let (a, b) = (rig.workspace("a"), rig.workspace("b"));
    rig.ensure(&b, &[decl("one", "one", &["block"])]);
    let before = rig.snapshot();

    // A missing pool on the second range.
    let e = rig.ensure_err(&a, &[metro(), phones()]);
    assert_eq!(e.code, ErrorCode::RangePoolMissing);
    assert_eq!(rig.snapshot(), before);
    // An exhausted pool on the second range: the first range's ports were not issued.
    let e = rig.ensure_err(&a, &[metro(), decl("one", "one", &["block"])]);
    assert_eq!(e.code, ErrorCode::RangeExhausted);
    assert_eq!(rig.snapshot(), before);
    assert!(rig.issued(PORTS_POOL).is_empty());
    // A workspace that is not registered, or registered elsewhere, or forgotten.
    let ghost = Ws::new("ghost");
    let e = rig
        .engine
        .ensure(&ghost.id, &ghost.path, &[metro()])
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);
    let e = rig
        .engine
        .ensure(&a.id, "/work/elsewhere", &[metro()])
        .unwrap_err();
    assert!(e.message.contains("registered at /work/a"), "{}", e.message);
    rig.forget(&b);
    let e = rig.engine.ensure(&b.id, &b.path, &[metro()]).unwrap_err();
    assert!(e.message.contains("was forgotten"), "{}", e.message);
}

#[test]
fn a_no_op_ensure_keeps_the_generation_and_writes_nothing() {
    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    rig.define(&phones_pool());
    let a = rig.workspace("a");
    let first = rig.ensure(&a, &[metro(), phones()]);
    let before = rig.snapshot();
    let again = rig.ensure(&a, &[metro(), phones()]);
    assert_eq!(again, first);
    assert!(again.iter().all(|a| a.generation == 1));
    assert_eq!(rig.snapshot(), before);
    // A declaration dropped from hostler.toml keeps its allocation (only forget, reassign or a
    // person's pool change ends one); it is listed after the declared ones.
    let view = rig.engine.ensure(&a.id, &a.path, &[phones()]).unwrap();
    assert_eq!(view.allocations.len(), 2);
    assert_eq!(view.allocations[0].range, PHONES);
    assert_eq!(rig.snapshot(), before);
}

#[test]
fn concurrent_ensures_never_overlap() {
    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    rig.define(&phones_pool());
    let ws: Vec<Ws> = (0..4).map(|n| rig.workspace(&format!("c{n}"))).collect();
    let db = rig.db.clone();
    let threads: Vec<_> = (0..8)
        .map(|n| {
            let db = db.clone();
            let w = ws[n % 4].clone();
            std::thread::spawn(move || {
                // Its own connection, as the service's engines have theirs.
                let engine = engine_on(&db, Ok(EPHEMERAL));
                engine
                    .ensure(&w.id, &w.path, &[metro(), phones()])
                    .unwrap()
                    .allocations
            })
        })
        .collect();
    let mut seen: BTreeMap<String, Vec<RangeAllocation>> = BTreeMap::new();
    for (n, thread) in threads.into_iter().enumerate() {
        let made = thread.join().unwrap();
        assert_eq!(made.len(), 2);
        let w = &ws[n % 4];
        match seen.get(&w.id) {
            // Both threads of one workspace see the same allocations.
            Some(other) => assert_eq!(&made, other),
            None => {
                seen.insert(w.id.clone(), made);
            }
        }
    }
    let all = rig.engine.list().unwrap();
    assert_eq!(all.len(), 8);
    let ports: BTreeSet<String> = all
        .iter()
        .filter(|a| a.pool == PORTS_POOL)
        .flat_map(|a| a.slots.iter().map(|v| v.value.clone()))
        .collect();
    assert_eq!(ports.len(), 8, "{all:?}");
    let blocks: BTreeSet<String> = all
        .iter()
        .filter(|a| a.pool == PHONES)
        .map(|a| a.slots[0].value.clone())
        .collect();
    assert_eq!(blocks.len(), 4, "{all:?}");
    assert_eq!(rig.issued(PORTS_POOL), (12100..12108).collect::<Vec<_>>());
    let grouped = rig.engine.by_workspace().unwrap();
    assert_eq!(grouped.len(), 4);
    assert!(grouped.values().all(|list| list.len() == 2));
}

// ---------------------------------------------------------------------------------------------
// The import

/// The ledger's shape, generated: 45 registered checkouts, 20 of them live (registered as
/// workspaces here), a high-water mark of 164 over 12100, 37 retired pairs, gone checkouts'
/// pairs (eight of them above the mark, as a reset mark leaves them). Live checkouts keep their
/// pair; some have a block, some have only a block, one has nothing (not listed).
struct Ledger {
    live: Vec<Ws>,
    manifest: RangeImportManifest,
}

fn ledger(rig: &Rig) -> Ledger {
    let mut live = Vec::new();
    let mut bindings = Vec::new();
    let mut burn = vec![RangeBurnRun {
        pool: PORTS_POOL.into(),
        from: "12100".into(),
        to: "12263".into(),
    }];
    // 37 retired pairs, inside the mark.
    for n in 0..37u64 {
        let port = 12100 + 2 * n;
        burn.push(RangeBurnRun {
            pool: PORTS_POOL.into(),
            from: port.to_string(),
            to: (port + 1).to_string(),
        });
    }
    for n in 0..45u64 {
        // Inside the mark for the first 37 checkouts; the last 8 (all gone) sit above it, as a
        // reset mark leaves them.
        let pair = 12190 + 2 * n;
        if n >= 20 {
            // A gone checkout: its pair is burned, never bound.
            burn.push(RangeBurnRun {
                pool: PORTS_POOL.into(),
                from: pair.to_string(),
                to: (pair + 1).to_string(),
            });
            continue;
        }
        let ws = rig.workspace(&format!("looky-{n}"));
        let mut ranges = Vec::new();
        if n % 5 != 4 {
            ranges.push(RangeImportValues {
                range: "metro".into(),
                pool: PORTS_POOL.into(),
                slots: vec![
                    slot("looky", &pair.to_string()),
                    slot("pulse", &(pair + 1).to_string()),
                ],
            });
        }
        if n % 3 == 0 || n % 5 == 4 {
            let start = 79_996_660_000 + 100 * n;
            ranges.push(RangeImportValues {
                range: PHONES.into(),
                pool: "looky-stage-phones".into(),
                slots: vec![RangeSlotValue {
                    slot: "block".into(),
                    value: format!("+{start}"),
                    last: Some(format!("+{}", start + 99)),
                }],
            });
        }
        if n != 19 {
            bindings.push(RangeImportBinding {
                path: ws.path.clone(),
                ranges,
            });
        }
        live.push(ws);
    }
    Ledger {
        live,
        manifest: RangeImportManifest {
            pools: vec![
                ports_pool("12100", "12999"),
                block_pool(
                    "looky-stage-phones",
                    "+79996660000",
                    "+79996669999",
                    100,
                    &[("+79996669900", "+79996669999")],
                ),
            ],
            burn,
            bindings,
        },
    }
}

fn slot(name: &str, value: &str) -> RangeSlotValue {
    RangeSlotValue {
        slot: name.into(),
        value: value.into(),
        last: None,
    }
}

fn identities(live: &[Ws]) -> BTreeMap<String, IdentifiedWorkspace> {
    live.iter()
        .map(|ws| (ws.path.clone(), ws.identified()))
        .collect()
}

#[test]
fn the_import_binds_a_generated_45_row_ledger_and_burns_every_pair() {
    let rig = Rig::new();
    let ledger = ledger(&rig);
    let record = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    assert!(record.warnings.is_empty());
    assert!(!record.already_imported);
    assert_eq!(record.pools, ledger.manifest.pools);
    // 164 values of the mark, plus the eight gone pairs above it.
    assert_eq!(record.burned, 180);
    assert_eq!(rig.issued(PORTS_POOL), (12100..=12279).collect::<Vec<_>>());
    // 19 bindings: 16 with a pair (6 of them with a block too), 3 with only a block.
    let all = rig.engine.list().unwrap();
    assert_eq!(all, record.allocations.to_vec().tap_sorted());
    assert_eq!(all.iter().filter(|a| a.range == "metro").count(), 16);
    assert_eq!(all.iter().filter(|a| a.range == PHONES).count(), 9);
    assert!(all.iter().all(|a| a.generation == 1));
    assert!(
        all.iter()
            .all(|a| a.import_id.as_deref() == Some(record.id.as_str()))
    );
    let first = find(
        &rig.engine
            .store()
            .range_allocations(Some("ws-looky-0"))
            .unwrap(),
        "metro",
    )
    .clone();
    assert_eq!(values(&first), ["looky=12190", "pulse=12191"]);
    // The pools are the import's; the ports pool issues above every burned value.
    let pools = rig.engine.store().range_pools().unwrap();
    assert!(
        pools
            .iter()
            .all(|p| p.import_id.as_deref() == Some(record.id.as_str()))
    );
    let ports = pools
        .iter()
        .find(|p| p.definition.name == PORTS_POOL)
        .unwrap();
    assert_eq!(ports.high_water.as_deref(), Some("12280"));
    // The import writes no claim.
    assert_eq!(rig.claims(), 0);

    // `ensure` never binds a burned value; a checkout the import did not list gets a new pair
    // and the lowest free block.
    let unlisted = &ledger.live[19];
    let made = rig.ensure(
        unlisted,
        &[metro(), decl(PHONES, "looky-stage-phones", &["block"])],
    );
    assert_eq!(values(find(&made, "metro")), ["looky=12280", "pulse=12281"]);
    let taken: BTreeSet<String> = all
        .iter()
        .filter(|a| a.range == PHONES)
        .map(|a| a.slots[0].value.clone())
        .collect();
    let block = &find(&made, PHONES).slots[0].value;
    assert!(!taken.contains(block), "{block}");
    // An imported workspace's identical ensure is a no-op.
    let imported = &ledger.live[0];
    let again = rig.ensure(
        imported,
        &[metro(), decl(PHONES, "looky-stage-phones", &["block"])],
    );
    assert!(again.iter().all(|a| a.generation == 1));
}

trait TapSorted {
    fn tap_sorted(self) -> Self;
}

impl TapSorted for Vec<RangeAllocation> {
    fn tap_sorted(mut self) -> Self {
        self.sort_by(|a, b| {
            (&a.workspace_path, &a.workspace_id, &a.range).cmp(&(
                &b.workspace_path,
                &b.workspace_id,
                &b.range,
            ))
        });
        self
    }
}

#[test]
fn the_same_manifest_again_is_answered_as_already_imported() {
    let rig = Rig::new();
    let ledger = ledger(&rig);
    let first = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    let before = rig.snapshot();
    let again = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    assert!(again.already_imported);
    assert_eq!(again.id, first.id);
    assert_eq!(again.manifest_sha256, first.manifest_sha256);
    assert_eq!(
        first.manifest_sha256,
        hostler::store::manifest_sha256(&ledger.manifest).unwrap()
    );
    assert_eq!(rig.snapshot(), before);
}

#[test]
fn every_import_refusal_changes_nothing() {
    // Each case: a fresh rig with the ledger seeded, one fault, then a snapshot comparison.
    type Fault = fn(&Rig, &mut Ledger) -> &'static str;
    let cases: Vec<Fault> = vec![
        // An unregistered path (lookup gave null).
        |_, ledger| {
            ledger.manifest.bindings[0].path = "/work/unregistered".into();
            "/work/unregistered: not a registered workspace"
        },
        // A copied checkout: the id is known, the path is another's.
        |_, ledger| {
            let mut ws = ledger.live[1].clone();
            ws.path = "/work/copy-of-1".into();
            ledger.manifest.bindings[1].path = ws.path.clone();
            ledger.live.push(ws);
            "/work/copy-of-1: its workspace row changed"
        },
        // A forgotten workspace.
        |rig, ledger| {
            rig.forget(&ledger.live[2].clone());
            "/work/looky-2: its workspace was forgotten"
        },
        // An existing pool, with any definition.
        |rig, _| {
            rig.set_ports("20000", "20999");
            "pool ports: already exists"
        },
        // An existing allocation for that range (from another pool).
        |rig, ledger| {
            rig.define(&block_pool("legacy-phones", "1000", "1999", 100, &[]));
            rig.ensure(
                &ledger.live[0],
                &[decl(PHONES, "legacy-phones", &["block"])],
            );
            "/work/looky-0: range stage-phones: the workspace already has an allocation for it"
        },
        // A pair that is not consecutive.
        |_, ledger| {
            ledger.manifest.bindings[1].ranges[0].slots[1].value = "12194".into();
            "/work/looky-1: range metro: the ports are not consecutive in slot order"
        },
        // A pair outside the burn set.
        |_, ledger| {
            ledger.manifest.bindings[1].ranges[0].slots =
                vec![slot("looky", "12500"), slot("pulse", "12501")];
            "/work/looky-1: range metro: port 12500 is not in the burn set"
        },
        // A value bound to another workspace.
        |_, ledger| {
            let other = ledger.manifest.bindings[0].ranges[0].slots.clone();
            ledger.manifest.bindings[1].ranges[0].slots = other;
            "/work/looky-1: range metro: port 12190 is bound to /work/looky-0 too"
        },
        // A block bound twice, and a misaligned block.
        |_, ledger| {
            let block = ledger.manifest.bindings[0].ranges[1].clone();
            ledger.manifest.bindings[3].ranges[1] = block;
            "/work/looky-3: range stage-phones: block +79996660000 is bound to /work/looky-0 too"
        },
        |_, ledger| {
            ledger.manifest.bindings[0].ranges[1].slots[0] = RangeSlotValue {
                slot: "block".into(),
                value: "+79996660050".into(),
                last: None,
            };
            "/work/looky-0: range stage-phones: +79996660050 is not the start of an aligned block"
        },
        // A block in the reserved run.
        |_, ledger| {
            ledger.manifest.bindings[0].ranges[1].slots[0] = RangeSlotValue {
                slot: "block".into(),
                value: "+79996669900".into(),
                last: None,
            };
            "/work/looky-0: range stage-phones: +79996669900 is inside a reserved run"
        },
        // A bad pool definition and a burn outside its pool.
        |_, ledger| {
            ledger.manifest.pools[1].size = Some(0);
            "pool looky-stage-phones: size must be at least 1"
        },
        |_, ledger| {
            ledger.manifest.burn.push(RangeBurnRun {
                pool: PORTS_POOL.into(),
                from: "13000".into(),
                to: "13001".into(),
            });
            "burn ports 13000..13001: outside the pool 12100-12999"
        },
    ];
    for (index, fault) in cases.into_iter().enumerate() {
        let rig = Rig::new();
        let mut ledger = ledger(&rig);
        let expected = fault(&rig, &mut ledger);
        let before = rig.snapshot();
        let e = rig
            .engine
            .import(&ledger.manifest, &identities(&ledger.live))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeConflict, "case {index}: {e:?}");
        assert!(
            problems(&e).iter().any(|p| p.starts_with(expected)),
            "case {index}: {expected:?} not in {:?}",
            problems(&e)
        );
        assert_eq!(e.message, "the import is refused; nothing was changed");
        assert_eq!(rig.snapshot(), before, "case {index}");
    }
}

#[test]
fn a_crash_mid_transaction_leaves_nothing() {
    let rig = Rig::new();
    let ledger = ledger(&rig);
    let before = rig.snapshot();
    // The last write of the import fails: pools, burns and allocations were already written
    // inside the transaction.
    rig.raw()
        .execute_batch(
            "CREATE TRIGGER crash BEFORE INSERT ON range_imports \
             BEGIN SELECT RAISE(ABORT, 'injected crash'); END;",
        )
        .unwrap();
    let e = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Internal);
    assert!(e.message.contains("injected crash"), "{}", e.message);
    assert_eq!(rig.snapshot(), before);
    // The same for an undo, and for an ensure.
    rig.raw().execute_batch("DROP TRIGGER crash;").unwrap();
    let record = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    rig.raw()
        .execute_batch(
            "CREATE TRIGGER crash BEFORE UPDATE ON range_imports \
             BEGIN SELECT RAISE(ABORT, 'injected crash'); END; \
             CREATE TRIGGER crash2 BEFORE INSERT ON range_allocations \
             BEGIN SELECT RAISE(ABORT, 'injected crash'); END;",
        )
        .unwrap();
    let before = rig.snapshot();
    assert_eq!(
        rig.engine.import_undo(&record.id).unwrap_err().code,
        ErrorCode::Internal
    );
    assert_eq!(
        rig.ensure_err(&ledger.live[19], &[metro()]).code,
        ErrorCode::Internal
    );
    assert_eq!(rig.snapshot(), before);
}

// ---------------------------------------------------------------------------------------------
// Undo

#[test]
fn undo_removes_exactly_what_the_import_made_and_keeps_every_burned_value() {
    let rig = Rig::new();
    let ledger = ledger(&rig);
    // Rows the import did not make, which undo must leave alone.
    rig.define(&block_pool("other", "1000", "1999", 100, &[]));
    rig.ensure(&ledger.live[0], &[decl("other", "other", &["block"])]);
    // Claims and reservations of an imported workspace do not block undo.
    let conn = rig.raw();
    for (id, kind) in [("claim-1", "reservation"), ("claim-2", "lease")] {
        conn.execute(
            "INSERT INTO claims (id, resource, kind, workspace_id, granted_at_ms) \
             VALUES (?1, 'device:emulator-avd', ?2, ?3, 1)",
            [id, kind, &ledger.live[0].id],
        )
        .unwrap();
    }
    let before = rig.snapshot();
    let record = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    let burned = rig.issued(PORTS_POOL);

    let undone = rig.engine.import_undo(&record.id).unwrap();
    assert!(undone.undone_at_ms.is_some());
    assert_eq!(undone.allocations, record.allocations);
    // Everything is as before, except the burned values and the import's own row.
    let after: Vec<String> = rig
        .snapshot()
        .into_iter()
        .filter(|row| !row.starts_with("range_issued:") && !row.starts_with("range_imports:"))
        .collect();
    let before: Vec<String> = before
        .into_iter()
        .filter(|row| !row.starts_with("range_issued:"))
        .collect();
    assert_eq!(after, before);
    assert_eq!(rig.issued(PORTS_POOL), burned);
    assert_eq!(rig.claims(), 2);
    // An undone import answers its record again.
    assert_eq!(rig.engine.import_undo(&record.id).unwrap(), undone);
    let e = rig.engine.import_undo("no-such-import").unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);

    // A re-import after the undo succeeds: the values are already burned, and only an import
    // binds them.
    let again = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    assert!(!again.already_imported);
    assert_ne!(again.id, record.id);
    assert_eq!(again.allocations.len(), record.allocations.len());
    assert_eq!(rig.issued(PORTS_POOL), burned);
    assert_eq!(
        rig.engine.list().unwrap().len(),
        record.allocations.len() + 1
    );
}

#[test]
fn undo_refuses_naming_each_changed_row() {
    type Change = fn(&Rig, &Ledger) -> String;
    let cases: Vec<Change> = vec![
        // A reassign.
        |rig, ledger| {
            let ws = &ledger.live[0];
            rig.engine.reassign(&ws.id, &ws.path, &metro()).unwrap();
            "allocation metro of /work/looky-0 (ws-looky-0): reassigned (generation 2)".into()
        },
        // A `workspace forget` of an imported workspace.
        |rig, ledger| {
            rig.forget(&ledger.live[1]);
            "allocation metro of /work/looky-1 (ws-looky-1): missing (its workspace was forgotten)"
                .into()
        },
        // A `pool set` of the imported ports pool.
        |rig, _| {
            rig.set_ports("12100", "13999");
            "pool ports: its definition changed since the import (now ports (ports) 12100-13999)"
                .into()
        },
        // A `pool define` of the imported block pool.
        |rig, ledger| {
            let mut changed = ledger.manifest.pools[1].clone();
            changed.reserved.clear();
            rig.define(&changed);
            "pool looky-stage-phones: its definition changed since the import".into()
        },
        // A non-import allocation in an imported pool.
        |rig, ledger| {
            rig.ensure(&ledger.live[19], &[metro()]);
            "pool ports: holds an allocation the import did not create: range metro of \
             /work/looky-19 (ws-looky-19)"
                .into()
        },
    ];
    for (index, change) in cases.into_iter().enumerate() {
        let rig = Rig::new();
        let ledger = ledger(&rig);
        let record = rig
            .engine
            .import(&ledger.manifest, &identities(&ledger.live))
            .unwrap();
        let expected = change(&rig, &ledger);
        let before = rig.snapshot();
        let e = rig.engine.import_undo(&record.id).unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeConflict, "case {index}");
        assert!(
            problems(&e).iter().any(|p| p.starts_with(&expected)),
            "case {index}: {expected:?} not in {:?}",
            problems(&e)
        );
        assert!(e.message.contains("cannot be undone"), "{}", e.message);
        assert_eq!(rig.snapshot(), before, "case {index}");
    }
}

// ---------------------------------------------------------------------------------------------
// The wire records the engine's answers become (contract 9 after H1a's fix round 1)

#[test]
fn wire_requests_drive_the_engine_and_its_answers_are_the_wire_records() {
    use hostler::contract::ranges::{RangesEnsure, RangesReassign};
    use serde_json::json;

    let rig = Rig::new();
    rig.set_ports("12100", "12999");
    let a = rig.workspace("a");

    // `ranges.ensure` as the wire carries it, and its `RangesView` answer.
    let ensure: RangesEnsure = serde_json::from_value(json!({
        "workspace_id": "ws-a",
        "path": "/work/a",
        "declared": [{"name": "metro", "pool": "ports", "slots": ["looky", "pulse"]}]
    }))
    .unwrap();
    let view = rig
        .engine
        .ensure(&ensure.workspace_id, &ensure.path, &ensure.declared)
        .unwrap();
    let mut wire = serde_json::to_value(&view).unwrap();
    let at = wire["allocations"][0]["allocated_at_ms"].clone();
    assert!(at.is_i64(), "{wire}");
    wire["allocations"][0]["allocated_at_ms"] = json!(0);
    assert_eq!(
        wire,
        json!({
            "workspace_id": "ws-a",
            "allocations": [{
                "workspace_id": "ws-a",
                "workspace_path": "/work/a",
                "range": "metro",
                "pool": "ports",
                "slots": [
                    {"slot": "looky", "value": "12100", "last": null},
                    {"slot": "pulse", "value": "12101", "last": null}
                ],
                "generation": 1,
                "allocated_at_ms": 0,
                "import_id": null
            }],
            "missing": [],
            "pools": [{
                "definition": {
                    "name": "ports", "kind": "ports", "from": "12100", "to": "12999",
                    "size": null, "reserved": []
                },
                "high_water": "12102",
                "defined_by": "person",
                "import_id": null
            }]
        })
    );

    // `ranges.reassign` carries the checkout's whole declaration (H1a-1): a new slot set.
    let reassign: RangesReassign = serde_json::from_value(json!({
        "workspace_id": "ws-a",
        "path": "/work/a",
        "range": {"name": "metro", "pool": "ports", "slots": ["looky", "pulse", "admin"]}
    }))
    .unwrap();
    let outcome = rig
        .engine
        .reassign(&reassign.workspace_id, &reassign.path, &reassign.range)
        .unwrap();
    let wire = serde_json::to_value(&outcome).unwrap();
    assert_eq!(
        wire["allocation"]["slots"],
        json!([
            {"slot": "looky", "value": "12102", "last": null},
            {"slot": "pulse", "value": "12103", "last": null},
            {"slot": "admin", "value": "12104", "last": null}
        ])
    );
    assert_eq!(wire["allocation"]["generation"], json!(2));
    assert_eq!(
        wire["retired"],
        json!([
            {"slot": "looky", "value": "12100", "last": null},
            {"slot": "pulse", "value": "12101", "last": null}
        ])
    );

    // `workspace.list` rows: `WorkspaceListItem::new(info, its allocations)` from
    // `by_workspace`, `[]` for a workspace without one.
    use hostler::contract::claims::{WorkspaceInfo, WorkspaceListItem, WorkspaceOutcome};
    let b = rig.workspace("b");
    let mut grouped = rig.engine.by_workspace().unwrap();
    let rows: Vec<WorkspaceListItem> = [&a, &b]
        .into_iter()
        .map(|ws| {
            let info = WorkspaceInfo {
                id: ws.id.clone(),
                project_id: "project-1".into(),
                path: ws.path.clone(),
                outcome: WorkspaceOutcome::Known,
                project_repointed: false,
                note: None,
                last_seen_ms: 1,
            };
            WorkspaceListItem::new(info, grouped.remove(&ws.id).unwrap_or_default())
        })
        .collect();
    let wire = serde_json::to_value(&rows).unwrap();
    assert_eq!(wire[0]["allocations"][0]["range"], json!("metro"));
    assert_eq!(wire[0]["allocations"][0]["generation"], json!(2));
    assert_eq!(wire[1]["allocations"], json!([]));
}

#[test]
fn the_import_record_carries_this_calls_warnings_only() {
    use serde_json::json;

    // The probe cannot be read: the import defines the ports pool with the warning.
    let rig = Rig::with_probe(Err("sysctl failed".into()));
    let ledger = ledger(&rig);
    let record = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    assert_eq!(record.warnings, [EPHEMERAL_UNREAD]);
    let wire = serde_json::to_value(&record).unwrap();
    assert_eq!(wire["warnings"], json!([EPHEMERAL_UNREAD]));
    assert_eq!(wire["already_imported"], json!(false));
    assert_eq!(wire["burned"], json!(180));
    assert_eq!(wire["undone_at_ms"], json!(null));
    // Warnings are not stored: the same manifest again, and the undo, answer none.
    let again = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    assert!(again.already_imported);
    assert!(again.warnings.is_empty());
    assert_eq!(
        RangeImportRecordLite::of(&again),
        RangeImportRecordLite::of(&record)
    );
    let undone = rig.engine.import_undo(&record.id).unwrap();
    assert!(undone.warnings.is_empty());
    assert_eq!(undone.allocations, record.allocations);
    assert_eq!(undone.pools, record.pools);
}

/// An import record without the per-call fields (`already_imported`, `warnings`).
#[derive(Debug, PartialEq)]
struct RangeImportRecordLite {
    id: String,
    sha: String,
    pools: Vec<RangePoolDefinition>,
    allocations: Vec<RangeAllocation>,
    burned: u64,
}

impl RangeImportRecordLite {
    fn of(record: &hostler::contract::ranges::RangeImportRecord) -> Self {
        RangeImportRecordLite {
            id: record.id.clone(),
            sha: record.manifest_sha256.clone(),
            pools: record.pools.clone(),
            allocations: record.allocations.clone(),
            burned: record.burned,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Fix round 1 (review h1b-r1)

/// H1b-1: an evict path is resolved against every registered workspace; a path of two ids is
/// refused naming both, and changes nothing, whichever of them holds blocks.
#[test]
fn an_evict_path_must_name_exactly_one_workspace() {
    let rig = Rig::new();
    rig.define(&phones_pool());
    let a = rig.workspace_at("ws-a", "/work/app");
    rig.ensure(&a, &[phones()]);
    // A fresh B registered at the old path of A (A moved and was never resolved again).
    let b = rig.workspace_at("ws-b", "/work/app");
    let mut resized = phones_pool();
    resized.size = Some(150);
    resized.reserved.clear();
    let evict = ["/work/app".to_string()];
    let expected = "/work/app: the path of several workspaces (ws-a, ws-b); evict only by a \
                    path that names one: forget the stale one first (hostler workspace forget \
                    <id>)";
    for holders in ["only A holds a block", "both hold a block"] {
        if holders == "both hold a block" {
            rig.ensure(&b, &[phones()]);
        }
        let before = rig.snapshot();
        let e = rig.engine.pool_define(&resized, &evict).unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeConflict, "{holders}");
        assert!(
            problems(&e).contains(&expected.to_string()),
            "{holders}: {:?}",
            problems(&e)
        );
        assert_eq!(rig.snapshot(), before, "{holders}");
    }

    // The valid case: one id at the path, holding two ranges in the pool, both freed once,
    // even when the path is given twice.
    let rig = Rig::new();
    rig.define(&phones_pool());
    let c = rig.workspace("c");
    let other = rig.workspace("other");
    rig.ensure(&c, &[phones(), decl("spare", PHONES, &["block"])]);
    rig.ensure(&other, &[phones()]);
    let mut wider = phones_pool();
    wider.size = Some(50);
    wider.reserved.clear();
    let e = rig
        .engine
        .pool_define(&wider, &[c.path.clone(), c.path.clone()])
        .unwrap_err();
    // `other`'s block (200..299) is two aligned blocks of 50: still a conflict, named alone.
    assert_eq!(
        problems(&e),
        [
            "range stage-phones of /work/other (ws-other): +79990000200 would be not an aligned \
          block of the pool"
        ]
    );
    let outcome = rig
        .engine
        .pool_define(
            &wider,
            &[c.path.clone(), c.path.clone(), other.path.clone()],
        )
        .unwrap();
    let freed: Vec<(String, String)> = outcome
        .evicted
        .iter()
        .map(|a| (a.workspace_id.clone(), a.range.clone()))
        .collect();
    assert_eq!(
        freed,
        [
            ("ws-c".to_string(), "spare".to_string()),
            ("ws-c".to_string(), PHONES.to_string()),
            ("ws-other".to_string(), PHONES.to_string())
        ]
    );
    assert!(rig.engine.list().unwrap().is_empty());
}

/// H1b-2: a block `pool set` reads the definition inside its transaction. B holds a pending
/// change; A's bounds update waits for it and keeps what B committed, or refuses changing
/// nothing.
#[test]
fn a_bounds_update_keeps_a_concurrent_definition_change() {
    let run = |pending: &str| -> (
        Rig,
        Result<hostler::contract::ranges::RangePoolOutcome, hostler::contract::HostlerError>,
        Vec<String>,
    ) {
        let rig = Rig::new();
        rig.define(&block_pool("ids", "1000", "1999", 100, &[]));
        let b = rig.raw();
        b.execute_batch(&format!("BEGIN IMMEDIATE; {pending}"))
            .unwrap();
        let db = rig.db.clone();
        let a = std::thread::spawn(move || {
            engine_on(&db, Ok(EPHEMERAL)).pool_set("ids", "1000", "2999", &[])
        });
        // A has read (outside any lock, as before the fix) and waits for the writer lock.
        std::thread::sleep(std::time::Duration::from_millis(400));
        b.execute_batch("COMMIT").unwrap();
        let after_b = rig.snapshot();
        let outcome = a.join().unwrap();
        (rig, outcome, after_b)
    };

    // B reserves the first block; A widens the pool and must keep the reservation.
    let (rig, outcome, _) = run(
        "UPDATE range_pools SET reserved_json = '[{\"from\":\"1000\",\"to\":\"1099\"}]' \
         WHERE name = 'ids';",
    );
    let pool = outcome.unwrap().pool;
    assert_eq!(
        pool.definition,
        block_pool("ids", "1000", "2999", 100, &[("1000", "1099")])
    );
    let a = rig.workspace("a");
    assert_eq!(
        values(&rig.ensure(&a, &[decl("ids", "ids", &["block"])])[0]),
        ["block=1100..1199"]
    );

    // B removes the pool (an undo); A's bounds update refuses and never recreates it.
    let (rig, outcome, after_b) = run("DELETE FROM range_pools WHERE name = 'ids';");
    assert_eq!(outcome.unwrap_err().code, ErrorCode::RangePoolMissing);
    assert_eq!(rig.snapshot(), after_b);
}

fn small_ports_manifest(to: &str, burn: (&str, &str)) -> RangeImportManifest {
    RangeImportManifest {
        pools: vec![ports_pool("12100", to)],
        burn: vec![RangeBurnRun {
            pool: PORTS_POOL.into(),
            from: burn.0.into(),
            to: burn.1.into(),
        }],
        bindings: Vec::new(),
    }
}

/// H1b-3: after an undo, a burned port stays; an import may not define a ports pool that ends
/// below it, as `pool set` may not.
#[test]
fn an_import_never_ends_the_ports_pool_below_an_earlier_burn() {
    let rig = Rig::new();
    let first = small_ports_manifest("12999", ("12999", "12999"));
    let record = rig.engine.import(&first, &BTreeMap::new()).unwrap();
    rig.engine.import_undo(&record.id).unwrap();

    // Across a reopen of the store.
    let engine = engine_on(&rig.db, Ok(EPHEMERAL));
    let narrower = small_ports_manifest("12200", ("12100", "12101"));
    let before = rig.snapshot();
    let e = engine.import(&narrower, &BTreeMap::new()).unwrap_err();
    assert_eq!(e.code, ErrorCode::RangeConflict);
    assert_eq!(
        problems(&e),
        [
            "pool ports: 12200 is below 12999, a port already issued or burned: ports are never \
          reissued, so the pool may only end at or above it"
        ]
    );
    assert_eq!(rig.snapshot(), before);
    // The same rule as `pool set`.
    assert_eq!(
        engine
            .pool_set(PORTS_POOL, "12100", "12200", &[])
            .unwrap_err()
            .code,
        ErrorCode::RangeConflict
    );
    // The original manifest imports again.
    let again = engine.import(&first, &BTreeMap::new()).unwrap();
    assert!(!again.already_imported);
    assert_ne!(again.id, record.id);
}

/// H1b-4: a block pool reserved up to `u64::MAX` is exhausted, never a hang.
#[test]
fn a_whole_width_block_pool_is_exhausted_or_gives_its_last_value() {
    let rig = Rig::new();
    let zero = "00000000000000000000";
    rig.define(&block_pool(
        "all",
        zero,
        "18446744073709551615",
        1,
        &[(zero, "18446744073709551615")],
    ));
    rig.define(&block_pool(
        "last",
        zero,
        "18446744073709551615",
        1,
        &[(zero, "18446744073709551614")],
    ));
    let a = rig.workspace("a");
    let e = rig.ensure_err(&a, &[decl("all", "all", &["v"])]);
    assert_eq!(e.code, ErrorCode::RangeExhausted);
    assert_eq!(
        values(&rig.ensure(&a, &[decl("last", "last", &["v"])])[0]),
        ["v=18446744073709551615..18446744073709551615"]
    );
}

/// H1b-5: the import's limits refuse before anything is written; a normal import still answers
/// its id on a retry.
#[test]
fn an_import_over_its_limits_changes_nothing() {
    let rig = Rig::new();
    let ledger = ledger(&rig);
    let ids = identities(&ledger.live);
    let refuse = |manifest: &RangeImportManifest, ids: &BTreeMap<String, IdentifiedWorkspace>| {
        let before = rig.snapshot();
        let e = rig.engine.import(manifest, ids).unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeConflict);
        assert_eq!(rig.snapshot(), before);
        problems(&e)
    };

    // 17 ranges in one binding.
    let mut many = ledger.manifest.clone();
    let template = many.bindings[0].ranges[0].clone();
    many.bindings[0].ranges = (0..17)
        .map(|n| RangeImportValues {
            range: format!("r{n}"),
            ..template.clone()
        })
        .collect();
    assert_eq!(
        refuse(&many, &ids),
        ["bindings[0]: at most 16 ranges per binding"]
    );

    // 1040 allocations in all.
    let mut wide = ledger.manifest.clone();
    wide.bindings = (0..65)
        .map(|n| RangeImportBinding {
            path: format!("/work/wide-{n}"),
            ranges: (0..16)
                .map(|r| RangeImportValues {
                    range: format!("r{r}"),
                    ..template.clone()
                })
                .collect(),
        })
        .collect();
    assert_eq!(
        refuse(&wide, &ids),
        ["1040 allocations; at most 1024 in one import"]
    );

    // Within the counts, but a record above the reply budget: 64 checkouts with long paths,
    // 16 ranges of 16 ports each.
    let long: Vec<Ws> = (0..64)
        .map(|n| {
            rig.workspace_at(
                &format!("ws-long-{n}"),
                &format!("/work/{}{n}", "p".repeat(4000)),
            )
        })
        .collect();
    let mut next = 12100u64;
    let bindings = long
        .iter()
        .map(|ws| RangeImportBinding {
            path: ws.path.clone(),
            ranges: (0..16)
                .map(|r| RangeImportValues {
                    range: format!("r{r}"),
                    pool: PORTS_POOL.into(),
                    slots: (0..16)
                        .map(|s| {
                            next += 1;
                            slot(&format!("s{s}"), &(next - 1).to_string())
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    let big = RangeImportManifest {
        pools: vec![ports_pool("12100", "28483")],
        burn: vec![RangeBurnRun {
            pool: PORTS_POOL.into(),
            from: "12100".into(),
            to: "28483".into(),
        }],
        bindings,
    };
    let found = refuse(&big, &identities(&long));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("the import record would be ")
            && found[0].ends_with(
                " bytes, above the 4194304-byte budget of one reply; do not split the manifest (each pool's burns and bindings import together): stop the cut-over and ask the operator"
            ),
        "{found:?}"
    );

    // A normal import, and its retry answering its id.
    let record = rig.engine.import(&ledger.manifest, &ids).unwrap();
    let again = rig.engine.import(&ledger.manifest, &ids).unwrap();
    assert!(again.already_imported);
    assert_eq!(again.id, record.id);
}

/// H1b-6: undo names each changed field of a generation-1 row, a pool whose provenance alone
/// changed, and a definition edited under the import's tag; all of them together.
#[test]
fn undo_names_each_changed_field() {
    type Change = fn(&Rig) -> Vec<String>;
    let cases: Vec<(&str, Change)> = vec![
        ("slots", |rig| {
            rig.raw()
                .execute(
                    "UPDATE range_allocations SET slots_json = \
                     '[{\"slot\":\"looky\",\"value\":\"12191\",\"last\":null},\
                       {\"slot\":\"pulse\",\"value\":\"12190\",\"last\":null}]' \
                     WHERE workspace_id = 'ws-looky-0' AND range_name = 'metro'",
                    [],
                )
                .unwrap();
            vec!["allocation metro of /work/looky-0 (ws-looky-0): altered (slots)".into()]
        }),
        ("pool", |rig| {
            rig.raw()
                .execute(
                    "UPDATE range_allocations SET pool = 'elsewhere' \
                     WHERE workspace_id = 'ws-looky-1' AND range_name = 'metro'",
                    [],
                )
                .unwrap();
            vec!["allocation metro of /work/looky-1 (ws-looky-1): altered (pool)".into()]
        }),
        ("import id", |rig| {
            rig.raw()
                .execute(
                    "UPDATE range_allocations SET import_id = NULL \
                     WHERE workspace_id = 'ws-looky-2' AND range_name = 'metro'",
                    [],
                )
                .unwrap();
            vec!["allocation metro of /work/looky-2 (ws-looky-2): altered (import id)".into()]
        }),
        ("provenance only", |rig| {
            // Changed and restored through the engine: the same definition, now a person's.
            rig.set_ports("12100", "13999");
            rig.set_ports("12100", "12999");
            vec!["pool ports: no longer the import's (defined by a person)".into()]
        }),
        ("definition only", |rig| {
            rig.raw()
                .execute(
                    "UPDATE range_pools SET reserved_json = '[]' WHERE name = 'looky-stage-phones'",
                    [],
                )
                .unwrap();
            vec![
                "pool looky-stage-phones: its definition changed since the import (now \
                 looky-stage-phones (block) +79996660000-+79996669999, size 100)"
                    .into(),
            ]
        }),
    ];
    let mut all: Vec<String> = Vec::new();
    for (name, change) in &cases {
        let rig = Rig::new();
        let ledger = ledger(&rig);
        let record = rig
            .engine
            .import(&ledger.manifest, &identities(&ledger.live))
            .unwrap();
        let expected = change(&rig);
        let before = rig.snapshot();
        let e = rig.engine.import_undo(&record.id).unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeConflict, "{name}");
        assert_eq!(problems(&e), expected, "{name}");
        assert_eq!(rig.snapshot(), before, "{name}");
        all.extend(expected);
    }

    // Every change at once: each differing row is named.
    let rig = Rig::new();
    let ledger = ledger(&rig);
    let record = rig
        .engine
        .import(&ledger.manifest, &identities(&ledger.live))
        .unwrap();
    for (_, change) in &cases {
        change(&rig);
    }
    let before = rig.snapshot();
    let e = rig.engine.import_undo(&record.id).unwrap_err();
    let mut found = problems(&e);
    found.sort();
    all.sort();
    assert_eq!(found, all);
    assert_eq!(rig.snapshot(), before);
}

/// H1b-8: a ports declaration wider than the whole pool is `config_invalid`; one that fits the
/// pool but not what is left is `range_exhausted`. Neither touches the old allocation.
#[test]
fn a_declaration_that_can_never_fit_is_config_invalid() {
    let rig = Rig::new();
    rig.set_ports("12100", "12100");
    let (a, b) = (rig.workspace("a"), rig.workspace("b"));
    let before = rig.snapshot();
    let e = rig.ensure_err(&a, &[metro()]);
    assert_eq!(e.code, ErrorCode::ConfigInvalid);
    assert_eq!(
        problems(&e),
        ["ranges.metro: 2 slots can never fit the pool ports (12100-12100, 1 ports in all)"]
    );
    assert_eq!(rig.snapshot(), before);

    rig.set_ports("12100", "12102");
    rig.ensure(&a, &[metro()]); // 12100, 12101: one port left
    let before = rig.snapshot();
    assert_eq!(
        rig.ensure_err(&b, &[metro()]).code,
        ErrorCode::RangeExhausted
    );
    let e = rig.engine.reassign(&a.id, &a.path, &metro()).unwrap_err();
    assert_eq!(e.code, ErrorCode::RangeExhausted);
    let four = decl("metro", PORTS_POOL, &["a", "b", "c", "d"]);
    let e = rig.engine.reassign(&a.id, &a.path, &four).unwrap_err();
    assert_eq!(e.code, ErrorCode::ConfigInvalid);
    assert_eq!(rig.snapshot(), before);
}

// ---------------------------------------------------------------------------------------------
// HR fixes (release clean read)

fn pair_manifest(path: &str, burn_to: &str, pair: (&str, &str)) -> RangeImportManifest {
    RangeImportManifest {
        pools: vec![ports_pool("12100", "12999")],
        burn: vec![RangeBurnRun {
            pool: PORTS_POOL.into(),
            from: "12100".into(),
            to: burn_to.into(),
        }],
        bindings: vec![RangeImportBinding {
            path: path.into(),
            ranges: vec![RangeImportValues {
                range: "metro".into(),
                pool: PORTS_POOL.into(),
                slots: vec![slot("looky", pair.0), slot("pulse", pair.1)],
            }],
        }],
    }
}

/// HR-1: after an undo, an issued port binds again only as an earlier import bound it: the
/// same workspace id, range and slot. A changed owner, a formerly unbound burn and the same path
/// under a new id are refused; an exact replay passes.
#[test]
fn an_issued_port_binds_again_only_as_an_exact_replay() {
    let rig = Rig::new();
    let (a, b) = (rig.workspace("a"), rig.workspace("b"));
    let ids = identities(&[a.clone(), b.clone()]);
    let first = pair_manifest(&a.path, "12103", ("12100", "12101"));
    let record = rig.engine.import(&first, &ids).unwrap();
    rig.engine.import_undo(&record.id).unwrap();

    let refused = |manifest: &RangeImportManifest, ids: &BTreeMap<String, IdentifiedWorkspace>| {
        let before = rig.snapshot();
        let e = rig.engine.import(manifest, ids).unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeConflict);
        assert_eq!(rig.snapshot(), before);
        problems(&e)
    };
    let issued = |path: &str, port: u64, slot: &str| {
        format!(
            "{path}: range metro: port {port} was issued before; only an exact replay of an \
             earlier import's binding (this workspace, range metro, slot {slot}) may bind it again"
        )
    };
    // The pair moved to B.
    assert_eq!(
        refused(&pair_manifest(&b.path, "12103", ("12100", "12101")), &ids),
        [
            issued("/work/b", 12100, "looky"),
            issued("/work/b", 12101, "pulse")
        ]
    );
    // Burns the first import never bound, now bound to A.
    assert_eq!(
        refused(&pair_manifest(&a.path, "12103", ("12102", "12103")), &ids),
        [
            issued("/work/a", 12102, "looky"),
            issued("/work/a", 12103, "pulse")
        ]
    );
    // The slots swapped: the same ports, other slots.
    let mut swapped = pair_manifest(&a.path, "12103", ("12100", "12101"));
    swapped.bindings[0].ranges[0].slots = vec![slot("pulse", "12100"), slot("looky", "12101")];
    assert_eq!(refused(&swapped, &ids).len(), 2);

    // The exact replay passes.
    let replay = rig.engine.import(&first, &ids).unwrap();
    assert!(!replay.already_imported);
    assert_eq!(
        values(&replay.allocations[0]),
        ["looky=12100", "pulse=12101"]
    );

    // The same path under a new workspace id (A forgotten, a new checkout there) is refused.
    rig.engine.import_undo(&replay.id).unwrap();
    rig.forget(&a);
    let a2 = rig.workspace_at("ws-a2", &a.path);
    assert_eq!(
        refused(&first, &identities(&[a2])),
        [
            issued("/work/a", 12100, "looky"),
            issued("/work/a", 12101, "pulse")
        ]
    );
}

/// HR-2: undo compares every stored field of the pools and allocations it made, the pools'
/// high-water mark included.
#[test]
fn undo_compares_every_stored_field() {
    type Change = fn(&Rig, &Ledger) -> Vec<String>;
    let cases: Vec<(&str, Change)> = vec![
        ("ensure then forget", |rig, ledger| {
            let late = &ledger.live[19];
            rig.ensure(late, &[metro()]);
            rig.forget(late);
            vec![
                "pool ports: its high-water mark moved from 12280 to 12282 (ports were issued \
                 after the import)"
                    .into(),
            ]
        }),
        ("high water", |rig, _| {
            rig.raw()
                .execute(
                    "UPDATE range_pools SET high_water = 13000 WHERE name = 'ports'",
                    [],
                )
                .unwrap();
            vec![
                "pool ports: its high-water mark moved from 12280 to 13000 (ports were issued \
                 after the import)"
                    .into(),
            ]
        }),
        ("defined by", |rig, _| {
            rig.raw()
                .execute(
                    "UPDATE range_pools SET defined_by = 'person' WHERE name = 'ports'",
                    [],
                )
                .unwrap();
            vec!["pool ports: no longer the import's (defined by a person)".into()]
        }),
        ("allocated at", |rig, _| {
            rig.raw()
                .execute(
                    "UPDATE range_allocations SET allocated_at_ms = 5 \
                     WHERE workspace_id = 'ws-looky-0' AND range_name = 'metro'",
                    [],
                )
                .unwrap();
            vec!["allocation metro of /work/looky-0 (ws-looky-0): altered (allocated at)".into()]
        }),
    ];
    for (name, change) in &cases {
        let rig = Rig::new();
        let ledger = ledger(&rig);
        let record = rig
            .engine
            .import(&ledger.manifest, &identities(&ledger.live))
            .unwrap();
        let expected = change(&rig, &ledger);
        let before = rig.snapshot();
        let e = rig.engine.import_undo(&record.id).unwrap_err();
        assert_eq!(e.code, ErrorCode::RangeConflict, "{name}");
        assert_eq!(problems(&e), expected, "{name}");
        assert_eq!(rig.snapshot(), before, "{name}");
    }
}

/// HR-9: oversized names, lists and paths are refused before any per-item diagnostic is built;
/// each refusal stays small.
#[test]
fn oversized_input_is_refused_before_any_diagnostic() {
    let rig = Rig::new();
    let huge = "x".repeat(16 * 1024);
    let small = |e: &hostler::contract::HostlerError| {
        let bytes = serde_json::to_vec(e).unwrap().len();
        assert!(bytes < 2048, "{bytes} bytes: {}", e.message);
    };
    let mut definition = block_pool(&huge, "1000", "1999", 100, &[]);
    definition.reserved = (0..1000)
        .map(|_| RangeRun {
            from: huge.clone(),
            to: huge.clone(),
        })
        .collect();
    let before = rig.snapshot();
    let e = rig.engine.pool_define(&definition, &[]).unwrap_err();
    assert_eq!(e.code, ErrorCode::BadRequest);
    small(&e);
    definition.name = "named".into();
    let e = rig.engine.pool_define(&definition, &[]).unwrap_err();
    assert_eq!(problems(&e), ["at most 64 reserved runs"]);
    definition.reserved.truncate(1);
    let e = rig.engine.pool_define(&definition, &[]).unwrap_err();
    assert_eq!(
        problems(&e),
        ["a value has at most 20 digits after an optional +"]
    );
    let e = rig.engine.pool_set(&huge, "1000", "1999", &[]).unwrap_err();
    small(&e);
    let e = rig
        .engine
        .pool_define(&phones_pool(), &vec![huge.clone(); 1000])
        .unwrap_err();
    assert_eq!(e.message, "at most 256 evict paths");
    let e = rig
        .engine
        .pool_define(&phones_pool(), std::slice::from_ref(&huge))
        .unwrap_err();
    assert_eq!(e.message, "an evict path has at most 4096 bytes");

    // Declarations over the wire.
    let a = rig.workspace("a");
    // Duplicates: without the size check first, each would be its own problem.
    let many: Vec<RangeDecl> = (0..1000).map(|_| metro()).collect();
    assert_eq!(problems(&rig.ensure_err(&a, &many)), ["at most 16 ranges"]);
    let slots: Vec<String> = (0..100_000)
        .map(|n| format!("{huge}{n}"))
        .take(2000)
        .collect();
    let wide = RangeDecl {
        name: "metro".into(),
        pool: PORTS_POOL.into(),
        slots,
    };
    assert_eq!(
        problems(&rig.ensure_err(&a, &[wide])),
        ["ranges.metro: 1 to 16 slots"]
    );

    // The import: index labels, never the text.
    let mut manifest = pair_manifest(&a.path, "12101", ("12100", "12101"));
    manifest.pools.push(definition_with(&huge, 1000, &huge));
    manifest.bindings.push(RangeImportBinding {
        path: huge.clone(),
        ranges: vec![RangeImportValues {
            range: huge.clone(),
            pool: PORTS_POOL.into(),
            slots: (0..2000).map(|_| slot(&huge, &huge)).collect(),
        }],
    });
    let e = rig.engine.import(&manifest, &identities(&[a])).unwrap_err();
    small(&e);
    assert_eq!(
        problems(&e),
        [
            "pools[1]: a name has at most 32 bytes",
            "pools[1]: at most 64 reserved runs",
            "bindings[1]: a path has at most 4096 bytes",
            "bindings[1].ranges[0]: a name has at most 32 bytes",
            "bindings[1].ranges[0]: at most 16 slots",
        ]
    );
    assert_eq!(rig.snapshot()[..before.len()], before[..]);
}

fn definition_with(name: &str, runs: usize, value: &str) -> RangePoolDefinition {
    let mut definition = block_pool(name, "1000", "1999", 100, &[]);
    definition.reserved = (0..runs)
        .map(|_| RangeRun {
            from: value.into(),
            to: value.into(),
        })
        .collect();
    definition
}

/// HR-9: a refusal keeps its problems within the engine's budget and counts the rest.
#[test]
fn the_diagnostic_budget_bounds_a_refusal() {
    let rig = Rig::new();
    let ledger = ledger(&rig);
    let engine = engine_on(&rig.db, Ok(EPHEMERAL)).with_diagnostic_budget(300);
    let before = rig.snapshot();
    // No checkout identified: 19 "not a registered workspace" problems, about 110 bytes each.
    let e = engine
        .import(&ledger.manifest, &BTreeMap::new())
        .unwrap_err();
    let found = problems(&e);
    assert_eq!(found.len(), 3, "{found:?}");
    assert_eq!(found[2], "17 more problems omitted");
    assert!(found[..2].iter().map(String::len).sum::<usize>() <= 300);
    assert!(found[0].starts_with("/work/looky-0: not a registered workspace"));
    assert_eq!(rig.snapshot(), before);
}
