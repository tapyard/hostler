//! Workspaces at the engine and store level (P8a H2, plan "Design / Workspaces"):
//! `workspace.lookup`, `workspace.forget`, `workspace.prune` and forgotten ids.
//!
//! The claims engine runs on a store in a temp dir, with a fake process table, one fake
//! device catalog and one fake agent-device source. Checkouts are git layouts on disk without
//! git (as `tests/workspace_ids.rs` makes them). No service, no real device, no real home.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hostler::claims::engine::{
    AnswerLimits, ClaimsEngine, forget_workspace, lookup_workspace, no_heavy, prune_workspaces,
    prune_workspaces_by, resolve_workspace,
};
use hostler::claims::{ForeignClaimSource, ResourceCatalog, ScreenCatalog};
use hostler::contract::ErrorCode;
use hostler::contract::HostlerError;
use hostler::contract::claims::{
    ClaimOutcome, ClaimRelease, ClaimRequest, ForeignClaim, ForeignView, Freshness, Purpose,
    ResourceId, ResourceInfo, ResourceKind, SeizeBegin, SeizeCommit, Selector, WorkspaceForget,
    WorkspaceForgotten, WorkspaceInfo, WorkspaceLookupQuery, WorkspaceOutcome, WorkspacePrune,
    WorkspaceResolve,
};
use hostler::contract::secrets::ProjectRef;
use hostler::heavy::engine::Clock;
use hostler::procs::{ProcInfo, ProcessIdentity, ProcessTable, RunGroup};
use hostler::project::display_path;
use hostler::store::{ForgetCommit, ForgetStored, Store};
use hostler::workspace::{ID_FILE, IdFile, read_id_file, write_id_file};
use rusqlite::Connection;
use tempfile::TempDir;
use tokio::sync::Mutex as AsyncMutex;

const BOOT: &str = "boot-h2";

// ---------------------------------------------------------------------------------------------
// The world

#[derive(Default)]
struct Table(Mutex<HashMap<u32, u64>>);

impl ProcessTable for Table {
    fn boot_id(&self) -> String {
        BOOT.into()
    }

    fn info(&self, pid: u32) -> Option<ProcInfo> {
        let start = *self.0.lock().unwrap().get(&pid)?;
        Some(ProcInfo {
            pid,
            parent: None,
            start_time: Some(start),
            zombie: false,
        })
    }

    fn group_alive(&self, _group: &RunGroup) -> bool {
        false
    }

    fn process_name(&self, _pid: u32) -> Option<String> {
        None
    }

    fn exists(&self, pid: u32) -> Option<bool> {
        Some(self.0.lock().unwrap().contains_key(&pid))
    }
}

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Two test devices.
struct Devices;

impl ResourceCatalog for Devices {
    fn resources(&self) -> Vec<ResourceInfo> {
        (0..2)
            .map(|i| ResourceInfo {
                id: dev(i),
                kind: ResourceKind::Device,
                display: format!("fake-{i}"),
                attributes: BTreeMap::new(),
                available: true,
            })
            .collect()
    }
}

fn dev(i: u32) -> ResourceId {
    ResourceId(format!("device:test:{i}"))
}

/// A fake agent-device: its sessions, its read counter and whether it reads.
#[derive(Default)]
struct SourceState {
    sessions: Vec<ForeignClaim>,
    /// The last good read started after this many claim ends (`None`: not tracked).
    read: Option<u64>,
    unreadable: Option<String>,
    /// Tracking, with no good read yet since the start (`Freshness::NotYet`).
    first_read_pending: bool,
    /// How many times the engine collected it.
    collects: u64,
}

#[derive(Clone, Default)]
struct Source {
    state: Arc<Mutex<SourceState>>,
    ends: Arc<AtomicU64>,
}

impl ForeignClaimSource for Source {
    fn foreign(&self) -> Vec<ForeignClaim> {
        self.state.lock().unwrap().sessions.clone()
    }

    fn collect(&self) -> ForeignView {
        let mut state = self.state.lock().unwrap();
        state.collects += 1;
        ForeignView {
            claims: state.sessions.clone(),
            freshness: match (state.first_read_pending, state.read) {
                (true, _) => Freshness::NotYet,
                (false, read) => read.map_or(Freshness::NotTracked, Freshness::Since),
            },
            unreadable: state.unreadable.clone(),
        }
    }

    fn claim_ended(&self, _r: &ResourceId) -> u64 {
        self.ends.fetch_add(1, Ordering::SeqCst) + 1
    }
}

struct World {
    dir: TempDir,
    db: PathBuf,
    engine: AsyncMutex<ClaimsEngine>,
    table: Arc<Table>,
    source: Source,
    clock: Arc<TestClock>,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hostler.db");
        let table = Arc::new(Table::default());
        let source = Source::default();
        let clock = Arc::new(TestClock(AtomicI64::new(1_000_000)));
        let engine = ClaimsEngine::new(
            Store::open(&db).unwrap(),
            table.clone(),
            clock.clone(),
            vec![Box::new(ScreenCatalog), Box::new(Devices)],
            vec![Box::new(source.clone())],
            hostler::service::events::EventBus::new(256),
        );
        World {
            dir,
            db,
            engine: AsyncMutex::new(engine),
            table,
            source,
            clock,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    /// A second connection, for seeding the ranges tables and reading every row.
    fn sql(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn proc(&self, pid: u32) -> ProcessIdentity {
        self.table.0.lock().unwrap().insert(pid, u64::from(pid) * 7);
        ProcessIdentity {
            pid,
            boot_id: BOOT.into(),
            start_time: u64::from(pid) * 7,
        }
    }

    fn kill(&self, pid: u32) {
        self.table.0.lock().unwrap().remove(&pid);
    }

    async fn resolve(&self, root: &Path) -> WorkspaceInfo {
        self.try_resolve(root).await.unwrap()
    }

    async fn try_resolve(&self, root: &Path) -> Result<WorkspaceInfo, HostlerError> {
        resolve_workspace(
            &self.engine,
            WorkspaceResolve {
                project: project_ref(root),
                root: display_path(&fs::canonicalize(root).unwrap()),
                declared: None,
            },
        )
        .await
    }

    async fn lookup(&self, root: &Path) -> Option<WorkspaceInfo> {
        lookup_workspace(
            &self.engine,
            WorkspaceLookupQuery {
                project: project_ref(root),
                root: display_path(&fs::canonicalize(root).unwrap()),
            },
        )
        .await
        .unwrap()
        .workspace
    }

    async fn forget(
        &self,
        target: &str,
        id: &str,
        drop_reservations: bool,
        person: bool,
    ) -> Result<WorkspaceForgotten, HostlerError> {
        forget_workspace(
            &self.engine,
            WorkspaceForget {
                target: target.into(),
                expect_id: id.into(),
                drop_reservations,
                person,
            },
        )
        .await
    }

    async fn acquire(&self, ws: &str, purpose: Purpose, r: ResourceId) -> ClaimOutcome {
        let pid = match &purpose {
            Purpose::Lease { .. } => 4242,
            Purpose::Hold { .. } => 900,
        };
        let requester = self.proc(pid);
        self.engine
            .lock()
            .await
            .acquire(request(ws, requester, purpose, r), &no_heavy())
            .unwrap()
    }

    async fn reserve(&self, ws: &str, r: &ResourceId) {
        self.engine.lock().await.reserve(r, ws).unwrap();
    }

    /// Every row of every table, as text: "nothing was written" compares two of these.
    fn dump(&self) -> BTreeMap<String, Vec<String>> {
        let conn = self.sql();
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        tables
            .into_iter()
            .map(|t| {
                let mut stmt = conn.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
                let n = stmt.column_count();
                let mut rows: Vec<String> = stmt
                    .query_map([], |r| {
                        Ok((0..n)
                            .map(|i| {
                                format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap())
                            })
                            .collect::<Vec<_>>()
                            .join("|"))
                    })
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                rows.sort();
                (t, rows)
            })
            .collect()
    }

    fn count(&self, sql: &str, id: &str) -> i64 {
        self.sql().query_row(sql, [id], |r| r.get(0)).unwrap()
    }

    fn forgotten(&self, id: &str) -> bool {
        self.count(
            "SELECT COUNT(*) FROM forgotten_workspaces WHERE id = ?1",
            id,
        ) == 1
    }

    fn has_row(&self, id: &str) -> bool {
        self.count("SELECT COUNT(*) FROM workspaces WHERE id = ?1", id) == 1
    }
}

fn project_ref(root: &Path) -> ProjectRef {
    let common = common_dir_of(root);
    ProjectRef {
        common_dir: display_path(&fs::canonicalize(&common).unwrap()),
        name: "app".into(),
    }
}

/// The common dir of a main checkout (`<root>/.git`) or of a fake worktree (its `.git` file).
fn common_dir_of(root: &Path) -> PathBuf {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return dot_git;
    }
    let text = fs::read_to_string(&dot_git).unwrap();
    let git_dir = PathBuf::from(text.trim().strip_prefix("gitdir: ").unwrap());
    git_dir.parent().unwrap().parent().unwrap().to_path_buf()
}

fn request(ws: &str, requester: ProcessIdentity, purpose: Purpose, r: ResourceId) -> ClaimRequest {
    ClaimRequest {
        id: uuid::Uuid::new_v4().to_string(),
        selector: Selector::Exact { resource: r },
        workspace_id: ws.into(),
        requester,
        purpose,
        reentrant_tokens: Vec::new(),
        no_wait: false,
    }
}

fn lease() -> Purpose {
    Purpose::Lease {
        command: "make test".into(),
    }
}

fn hold() -> Purpose {
    Purpose::Hold {
        ttl_ms: Some(3_600_000),
        bound_to: None,
        distinct: false,
    }
}

/// A main checkout: `.git` with `HEAD`, enough for `find_checkout`.
fn make_checkout(root: &Path) {
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
}

/// A linked worktree `name` of the main checkout `repo`, next to it, as git lays it out.
fn make_worktree(repo: &Path, name: &str) -> PathBuf {
    make_worktree_at(repo, name, &repo.parent().unwrap().join(name))
}

/// A linked worktree `name` of `repo` at `worktree`.
fn make_worktree_at(repo: &Path, name: &str, worktree: &Path) -> PathBuf {
    let common = fs::canonicalize(repo.join(".git")).unwrap();
    let git_dir = common.join("worktrees").join(name);
    fs::create_dir_all(&git_dir).unwrap();
    fs::create_dir_all(worktree).unwrap();
    let worktree = fs::canonicalize(worktree).unwrap();
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    fs::write(git_dir.join("commondir"), "../..\n").unwrap();
    fs::write(
        git_dir.join("gitdir"),
        format!("{}\n", worktree.join(".git").display()),
    )
    .unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    worktree
}

/// Copies a directory tree (`cp -R`).
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn id_file_bytes(root: &Path) -> Option<Vec<u8>> {
    fs::read(root.join(".git").join(ID_FILE)).ok()
}

fn code(e: &HostlerError) -> ErrorCode {
    e.code
}

/// A ports pool and a block pool, with `ws` holding a pair and a block (as an ensure or the
/// import would leave them). `issued_pulse`: whether the pulse port is already in
/// `range_issued`.
fn seed_ranges(w: &World, ws: &str, issued_pulse: bool) {
    let conn = w.sql();
    conn.execute_batch(
        "INSERT INTO range_pools (name, kind, bounds_json, size, reserved_json, high_water, \
         defined_by, import_id) VALUES \
         ('ports', 'ports', '{\"from\":\"12100\",\"to\":\"12999\"}', NULL, '[]', 12101, 'person', NULL), \
         ('stage', 'block', '{\"from\":\"+79996660000\",\"to\":\"+79996669999\"}', 100, '[]', NULL, 'import', 'imp-1');
         INSERT INTO range_issued (pool, value, import_id) VALUES ('ports', 12100, NULL);
         INSERT INTO range_imports (id, manifest_sha256, created_json, at_ms, undone_at_ms) \
         VALUES ('imp-1', 'abc', '{}', 1, NULL);",
    )
    .unwrap();
    if issued_pulse {
        conn.execute(
            "INSERT INTO range_issued (pool, value, import_id) VALUES ('ports', 12101, NULL)",
            [],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO range_allocations (workspace_id, range_name, pool, slots_json, generation, \
         allocated_at_ms, import_id) VALUES \
         (?1, 'metro', 'ports', \
          '[{\"slot\":\"looky\",\"value\":\"12100\",\"last\":null},{\"slot\":\"pulse\",\"value\":\"12101\",\"last\":null}]', \
          2, 5, NULL), \
         (?1, 'stage-phones', 'stage', \
          '[{\"slot\":\"block\",\"value\":\"+79996660100\",\"last\":\"+79996660199\"}]', 1, 6, 'imp-1')",
        [ws],
    )
    .unwrap();
}

// ---------------------------------------------------------------------------------------------
// lookup

#[tokio::test]
async fn lookup_finds_a_registered_checkout_and_writes_nothing() {
    let w = World::new();
    let repo = w.path("repo");
    make_checkout(&repo);
    let info = w.resolve(&repo).await;
    // Time moves on: a write (a refreshed last-seen time, a rewritten id file) would show now.
    w.clock.0.fetch_add(60_000, Ordering::SeqCst);
    let watcher = w.sql();
    let version = |c: &Connection| -> i64 {
        c.query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap()
    };
    let version_before = version(&watcher);
    let id_file = repo.join(".git").join(ID_FILE);
    let file_before = file_identity(&id_file);
    let before = (w.dump(), id_file_bytes(&repo));

    let found = w.lookup(&repo).await.expect("registered");
    assert_eq!(found.id, info.id);
    assert_eq!(found.project_id, info.project_id);
    assert_eq!(found.path, info.path);
    assert_eq!(found.outcome, WorkspaceOutcome::Known);
    assert!(!found.project_repointed);
    assert_eq!(found.note, None);
    // The stored time, from the resolve, not the clock's now.
    assert_eq!(found.last_seen_ms, info.last_seen_ms);
    assert_eq!(
        w.count(
            "SELECT last_seen_ms FROM workspaces WHERE id = ?1",
            &info.id
        ),
        info.last_seen_ms
    );

    assert_eq!((w.dump(), id_file_bytes(&repo)), before);
    // No other connection committed anything, not even identical rows.
    assert_eq!(version(&watcher), version_before);
    // The id file is the same file (an atomic rewrite with the same bytes is a new one).
    assert_eq!(file_identity(&id_file), file_before);
}

/// A file's identity and modification time: an atomic replacement changes it.
fn file_identity(path: &Path) -> (u64, std::time::SystemTime) {
    let meta = fs::metadata(path).unwrap();
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0;
    (ino, meta.modified().unwrap())
}

#[tokio::test]
async fn lookup_of_an_unregistered_checkout_is_null_and_registers_nothing() {
    let w = World::new();
    let repo = w.path("repo");
    make_checkout(&repo);
    let before = w.dump();

    assert_eq!(w.lookup(&repo).await, None);

    // No project, no workspace row, no id file.
    assert_eq!(w.dump(), before);
    assert!(w.dump()["projects"].is_empty());
    assert_eq!(id_file_bytes(&repo), None);
}

#[tokio::test]
async fn lookup_of_a_copied_main_checkout_is_null() {
    let w = World::new();
    let repo = w.path("repo");
    make_checkout(&repo);
    let info = w.resolve(&repo).await;
    let copy = w.path("copy");
    copy_tree(&repo, &copy);
    let before = (w.dump(), id_file_bytes(&copy));

    // The copy carries the original's id file; the original still reads it.
    assert_eq!(
        read_id_file(&copy.join(".git")).map(|f| f.id),
        Some(info.id.clone())
    );
    assert_eq!(w.lookup(&copy).await, None);
    assert_eq!((w.dump(), id_file_bytes(&copy)), before);
    // The original still answers.
    assert_eq!(w.lookup(&repo).await.map(|i| i.id), Some(info.id));
}

#[tokio::test]
async fn lookup_of_a_copied_worktree_is_null() {
    let w = World::new();
    let repo = w.path("repo");
    make_checkout(&repo);
    w.resolve(&repo).await;
    let wt = make_worktree(&repo, "wt1");
    let wt_info = w.resolve(&wt).await;
    assert_eq!(w.lookup(&wt).await.map(|i| i.id), Some(wt_info.id));

    // A copy of the worktree shares its git dir; its back-pointer names the original.
    let copy = w.path("wt1-copy");
    copy_tree(&wt, &copy);
    let before = w.dump();
    assert_eq!(w.lookup(&copy).await, None);
    assert_eq!(w.dump(), before);
}

#[tokio::test]
async fn lookup_of_a_stale_checkout_is_null() {
    let w = World::new();
    let repo = w.path("repo");
    make_checkout(&repo);
    let info = w.resolve(&repo).await;

    // Moved and not resolved since: the row still has the old path.
    let moved = w.path("moved");
    fs::rename(&repo, &moved).unwrap();
    let before = (w.dump(), id_file_bytes(&moved));
    assert_eq!(w.lookup(&moved).await, None);
    assert_eq!((w.dump(), id_file_bytes(&moved)), before);

    // An id file naming an id the store does not know (a lost store, a hand edit).
    let other = w.path("other");
    make_checkout(&other);
    write_id_file(
        &other.join(".git"),
        &IdFile {
            id: uuid::Uuid::new_v4().to_string(),
            path: display_path(&other),
        },
    )
    .unwrap();
    assert_eq!(w.lookup(&other).await, None);

    // Once resolved, the moved checkout answers with its id.
    let again = w.resolve(&moved).await;
    assert_eq!(again.id, info.id);
    assert_eq!(again.outcome, WorkspaceOutcome::Moved);
    assert_eq!(w.lookup(&moved).await.map(|i| i.id), Some(info.id));
}

#[tokio::test]
async fn lookup_of_a_forgotten_checkout_is_null() {
    let w = World::new();
    let repo = w.path("repo");
    make_checkout(&repo);
    let info = w.resolve(&repo).await;
    let root = display_path(&fs::canonicalize(&repo).unwrap());
    w.forget(&root, &info.id, false, true).await.unwrap();

    let before = (w.dump(), id_file_bytes(&repo));
    assert_eq!(w.lookup(&repo).await, None);
    assert_eq!((w.dump(), id_file_bytes(&repo)), before);
}

// ---------------------------------------------------------------------------------------------
// forget: live items

/// A registered checkout at `rel` and its id.
async fn registered(w: &World, rel: &str) -> (PathBuf, String) {
    let root = w.path(rel);
    make_checkout(&root);
    let info = w.resolve(&root).await;
    (root, info.id)
}

fn live_of(e: &HostlerError) -> Vec<String> {
    e.details["live"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

async fn refused_with(w: &World, id: &str) -> Vec<String> {
    let before = w.dump();
    let e = w.forget(id, id, false, true).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::ResourceInUse, "{e:?}");
    assert!(
        e.message.contains("cannot be forgotten while it is in use"),
        "{}",
        e.message
    );
    assert_eq!(e.recovery.as_deref(), Some("hostler status"));
    // A refusal changes nothing.
    assert_eq!(w.dump(), before);
    live_of(&e)
}

#[tokio::test]
async fn forget_is_refused_by_a_lease_and_then_works() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    w.acquire(&a, lease(), dev(0)).await;
    assert_eq!(
        refused_with(&w, &a).await,
        vec!["a lease on fake-0 (pid 4242)".to_owned()]
    );

    // The holder ends; the tick reaps the lease; the forget goes through.
    w.kill(4242);
    w.engine.lock().await.tick(&no_heavy());
    let done = w.forget(&a, &a, false, true).await.unwrap();
    assert_eq!(done.workspace_id, a);
    assert!(w.forgotten(&a));
    assert!(!w.has_row(&a));
}

#[tokio::test]
async fn forget_is_refused_by_a_hold() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    w.acquire(&a, hold(), dev(1)).await;
    assert_eq!(
        refused_with(&w, &a).await,
        vec!["a hold on fake-1".to_owned()]
    );
}

#[tokio::test]
async fn forget_is_refused_by_a_waiting_request() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    let (_, b) = registered(&w, "b").await;
    w.acquire(&a, hold(), dev(0)).await;
    let queued = w.acquire(&b, hold(), dev(0)).await;
    assert!(matches!(queued, ClaimOutcome::Queued { .. }), "{queued:?}");
    assert_eq!(
        refused_with(&w, &b).await,
        vec!["a waiting request for fake-0".to_owned()]
    );
}

#[tokio::test]
async fn forget_is_refused_by_a_takeover_in_progress() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    let (_, b) = registered(&w, "b").await;
    w.acquire(&a, hold(), dev(0)).await;
    let taker = w.proc(77);
    w.engine
        .lock()
        .await
        .seize_begin(
            SeizeBegin {
                resource: dev(0),
                confirmation: "fake-0".into(),
                request: request(&b, taker, hold(), dev(0)),
            },
            &no_heavy(),
        )
        .unwrap();
    let live = refused_with(&w, &b).await;
    assert_eq!(live, vec!["a takeover of fake-0 in progress".to_owned()]);
}

#[tokio::test]
async fn forget_is_refused_by_a_mapped_agent_device_session() {
    let w = World::new();
    let (root, a) = registered(&w, "a").await;
    w.source.state.lock().unwrap().sessions = vec![ForeignClaim {
        resource: dev(1),
        source: "agent-device".into(),
        description: "session default".into(),
        workspace_path: Some(display_path(&fs::canonicalize(root.join(".")).unwrap())),
        since_ms: Some(1),
        stop: None,
        workspace_id: None,
    }];
    assert_eq!(
        refused_with(&w, &a).await,
        vec!["a session of agent-device on fake-1".to_owned()]
    );
    w.source.state.lock().unwrap().sessions.clear();
    w.forget(&a, &a, false, true).await.unwrap();
}

#[tokio::test]
async fn forget_is_refused_while_its_device_end_is_being_checked() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    // agent-device tracks claim ends; its last good read came after the start's end (seq 1),
    // before any claim end of this test.
    w.source.ends.store(1, Ordering::SeqCst);
    w.source.state.lock().unwrap().read = Some(1);
    let held = w.acquire(&a, hold(), dev(0)).await;
    let ClaimOutcome::Granted { claim } = held else {
        panic!("{held:?}")
    };
    w.engine
        .lock()
        .await
        .release(ClaimRelease {
            claim_id: claim.id,
            workspace_id: a.clone(),
            requester: w.proc(900),
            exit_code: None,
        })
        .unwrap();
    assert_eq!(
        refused_with(&w, &a).await,
        vec![
            "fake-0 is being checked: its last claim end waits for a fresh agent-device read"
                .to_owned()
        ]
    );
    // A good read after the end: nothing is checked any more.
    w.source.state.lock().unwrap().read = Some(w.source.ends.load(Ordering::SeqCst));
    w.forget(&a, &a, false, true).await.unwrap();
}

#[tokio::test]
async fn forget_is_refused_while_agent_device_cannot_be_read() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    w.source.state.lock().unwrap().unreadable = Some("status timed out".into());
    assert_eq!(
        refused_with(&w, &a).await,
        vec![
            "agent-device's sessions cannot be read now (status timed out), so this \
             workspace's sessions cannot be seen gone"
                .to_owned()
        ]
    );
}

#[tokio::test]
async fn forget_names_every_live_item_at_once() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    w.acquire(&a, lease(), dev(0)).await;
    w.acquire(&a, hold(), dev(1)).await;
    w.reserve(&a, &ResourceId::screen()).await;
    let live = refused_with(&w, &a).await;
    assert_eq!(
        live,
        vec![
            "a hold on fake-1".to_owned(),
            "a lease on fake-0 (pid 4242)".to_owned(),
            "a reservation of screen (a person may drop it with --drop-reservations)".to_owned(),
        ]
    );
}

// ---------------------------------------------------------------------------------------------
// forget: reservations

#[tokio::test]
async fn reservations_refuse_unless_dropped_and_each_dropped_one_is_named() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    w.reserve(&a, &dev(1)).await;
    w.reserve(&a, &dev(0)).await;
    assert_eq!(
        refused_with(&w, &a).await,
        vec![
            "a reservation of fake-0 (a person may drop it with --drop-reservations)".to_owned(),
            "a reservation of fake-1 (a person may drop it with --drop-reservations)".to_owned(),
        ]
    );

    let done = w.forget(&a, &a, true, true).await.unwrap();
    assert_eq!(done.dropped_reservations, vec![dev(0), dev(1)]);
    assert_eq!(
        w.count("SELECT COUNT(*) FROM claims WHERE workspace_id = ?1", &a),
        0
    );
    // History keeps them, with the workspace's path.
    let history: Vec<(String, String, String)> = w
        .sql()
        .prepare("SELECT kind, reason, detail FROM claim_history ORDER BY resource")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let dropped = (
        "reservation".to_owned(),
        "released".to_owned(),
        "workspace forgotten".to_owned(),
    );
    assert_eq!(history, vec![dropped.clone(), dropped]);
    assert_eq!(
        w.count(
            "SELECT COUNT(*) FROM claim_history WHERE workspace_path = ?1",
            &done.path
        ),
        2
    );
}

#[tokio::test]
async fn dropping_reservations_never_ends_a_lease() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    w.reserve(&a, &dev(1)).await;
    w.acquire(&a, lease(), dev(0)).await;
    let before = w.dump();
    let e = w.forget(&a, &a, true, true).await.unwrap_err();
    assert_eq!(live_of(&e), vec!["a lease on fake-0 (pid 4242)".to_owned()]);
    // The reservation stays: nothing changes on a refusal.
    assert_eq!(w.dump(), before);
}

// ---------------------------------------------------------------------------------------------
// forget: ranges

/// An allocation as a forget answers it: range, pool, values, generation, import.
type Released = (String, String, Vec<String>, u64, Option<String>);

#[tokio::test]
async fn forget_retires_the_ports_and_frees_the_block() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    seed_ranges(&w, &a, false);

    let done = w.forget(&a, &a, false, true).await.unwrap();
    let released: Vec<Released> = done
        .released
        .iter()
        .map(|r| {
            (
                r.range.clone(),
                r.pool.clone(),
                r.slots.iter().map(|s| s.value.clone()).collect(),
                r.generation,
                r.import_id.clone(),
            )
        })
        .collect();
    assert_eq!(
        released,
        vec![
            (
                "metro".to_owned(),
                "ports".to_owned(),
                vec!["12100".to_owned(), "12101".to_owned()],
                2,
                None
            ),
            (
                "stage-phones".to_owned(),
                "stage".to_owned(),
                vec!["+79996660100".to_owned()],
                1,
                Some("imp-1".to_owned())
            ),
        ]
    );
    assert!(done.released.iter().all(|r| r.workspace_id == a));

    let conn = w.sql();
    assert_eq!(
        w.count(
            "SELECT COUNT(*) FROM range_allocations WHERE workspace_id = ?1",
            &a
        ),
        0
    );
    // Both ports stay issued (retired): the one the ensure had not recorded is added, and the
    // mark is above it. The block pool records no value: its block is free again.
    let issued: Vec<(String, i64)> = conn
        .prepare("SELECT pool, value FROM range_issued ORDER BY pool, value")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        issued,
        vec![("ports".to_owned(), 12100), ("ports".to_owned(), 12101)]
    );
    let marks: Vec<(String, Option<i64>)> = conn
        .prepare("SELECT name, high_water FROM range_pools ORDER BY name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        marks,
        vec![
            ("ports".to_owned(), Some(12102)),
            ("stage".to_owned(), None)
        ]
    );
    // Pools and the import record stay; the import's undo now finds its allocation missing.
    assert_eq!(
        w.count("SELECT COUNT(*) FROM range_imports WHERE id = ?1", "imp-1"),
        1
    );
}

#[tokio::test]
async fn a_forget_that_fails_midway_changes_nothing() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    w.reserve(&a, &dev(0)).await;
    seed_ranges(&w, &a, true);
    // A second allocation whose port is not a number: the forget fails after it has dropped
    // the reservation and released the first range, inside its one transaction.
    w.sql()
        .execute(
            "INSERT INTO range_allocations (workspace_id, range_name, pool, slots_json, \
             generation, allocated_at_ms, import_id) VALUES (?1, 'zzz', 'ports', \
             '[{\"slot\":\"x\",\"value\":\"not-a-port\",\"last\":null}]', 1, 7, NULL)",
            [&a],
        )
        .unwrap();
    let before = w.dump();
    let e = w.forget(&a, &a, true, true).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::Internal, "{e:?}");
    assert_eq!(w.dump(), before);
    assert!(!w.forgotten(&a));
}

// ---------------------------------------------------------------------------------------------
// forget: who may run it

#[tokio::test]
async fn an_agent_forgets_a_gone_path_by_id() {
    let w = World::new();
    let (root, a) = registered(&w, "a").await;
    fs::remove_dir_all(&root).unwrap();
    let done = w.forget(&a, &a, false, false).await.unwrap();
    assert_eq!(done.workspace_id, a);
    assert!(w.forgotten(&a));
}

#[tokio::test]
async fn an_agent_forgets_a_gone_path_by_its_path() {
    let w = World::new();
    let (root, a) = registered(&w, "a").await;
    let shown = display_path(&fs::canonicalize(&root).unwrap());
    fs::remove_dir_all(&root).unwrap();
    w.forget(&shown, &a, false, false).await.unwrap();
    assert!(w.forgotten(&a));
}

#[tokio::test]
async fn a_present_path_needs_a_person() {
    let w = World::new();
    let (root, a) = registered(&w, "a").await;
    let before = w.dump();
    for target in [a.clone(), display_path(&fs::canonicalize(&root).unwrap())] {
        let e = w.forget(&target, &a, false, false).await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::PermissionDenied);
        let command = format!("workspace forget {target} --expect-id {a}");
        assert_eq!(
            e.message,
            format!(
                "`hostler {command}` needs a person at a terminal. A person runs this; an \
                 agent asks the operator."
            )
        );
        assert_eq!(e.recovery, Some(format!("hostler {command}")));
        assert_eq!(e.details["command"], command.as_str());
    }
    assert_eq!(w.dump(), before);
    w.forget(&a, &a, false, true).await.unwrap();
    assert!(w.forgotten(&a));
}

#[tokio::test]
async fn a_path_under_a_missing_parent_is_not_known_to_be_gone() {
    // An unmounted volume or an offline share: the parent is missing too.
    let w = World::new();
    let (root, a) = registered(&w, "vol/a").await;
    fs::rename(w.path("vol"), w.path("vol-offline")).unwrap();
    assert!(!root.exists());
    let e = w.forget(&a, &a, false, false).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::PermissionDenied);
    assert!(!w.forgotten(&a));
}

#[cfg(unix)]
#[tokio::test]
async fn an_unreadable_path_needs_a_person() {
    use std::os::unix::fs::PermissionsExt;

    let w = World::new();
    let (_, a) = registered(&w, "locked/a").await;
    let locked = w.path("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads anything: then the path is simply present, and the assertion still holds.
    let e = w.forget(&a, &a, false, false).await.unwrap_err();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(code(&e), ErrorCode::PermissionDenied);
    assert!(!w.forgotten(&a));
    w.forget(&a, &a, false, true).await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_dangling_symlink_at_the_path_is_not_known_to_be_gone() {
    // H1a-5: the shared rule (`probe_checkout`) sees a dangling leaf symlink as unknown.
    let w = World::new();
    let (root, a) = registered(&w, "a").await;
    fs::remove_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(w.path("nowhere"), &root).unwrap();
    let e = w.forget(&a, &a, false, false).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::PermissionDenied);
    assert!(!w.forgotten(&a));
}

#[tokio::test]
async fn forget_checks_its_target_and_id() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    let (b_root, _) = registered(&w, "b").await;
    let b_path = display_path(&fs::canonicalize(&b_root).unwrap());

    // Another workspace's path.
    let e = w.forget(&b_path, &a, false, true).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::BadRequest);
    assert!(
        e.message.contains("is not the path of workspace"),
        "{}",
        e.message
    );
    // An id other than --expect-id, and a relative path.
    for target in [uuid::Uuid::new_v4().to_string(), "a".into()] {
        let e = w.forget(&target, &a, false, true).await.unwrap_err();
        assert_eq!(code(&e), ErrorCode::BadRequest);
        assert!(e.message.contains("neither the workspace's absolute path"));
    }
    // An unknown id, and one forgotten already.
    let unknown = uuid::Uuid::new_v4().to_string();
    let e = w.forget(&unknown, &unknown, false, true).await.unwrap_err();
    assert!(e.message.starts_with("unknown workspace"), "{}", e.message);
    w.forget(&a, &a, false, true).await.unwrap();
    let e = w.forget(&a, &a, false, true).await.unwrap_err();
    assert_eq!(e.message, format!("workspace {a} was already forgotten"));
}

#[tokio::test]
async fn a_path_target_must_be_spelled_as_stored() {
    // H2-7: no case folding. On a case-insensitive volume another spelling is refused (the
    // caller gives the stored path or the id); on a case-sensitive one the other spelling is
    // another directory, and its path never forgets this row.
    let w = World::new();
    let (root, a) = registered(&w, "CaseRepo").await;
    let shown = display_path(&fs::canonicalize(&root).unwrap());
    let other_case = shown.replace("CaseRepo", "caserepo");
    let insensitive = Path::new(&other_case).exists();
    let other = if insensitive {
        None
    } else {
        Some(registered(&w, "caserepo").await)
    };
    let before = w.dump();
    let e = w.forget(&other_case, &a, false, true).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::BadRequest);
    assert_eq!(
        e.message,
        format!(
            "{other_case} is not the path of workspace {a} (its path is {shown}); give the path \
             as stored, or the id"
        )
    );
    // A trailing separator is the same spelling.
    let trailing = format!("{shown}/");
    assert_eq!(w.dump(), before);
    if let Some((_, b)) = other {
        // The other directory's id with this one's path: refused too.
        let e = w.forget(&shown, &b, false, true).await.unwrap_err();
        assert!(
            e.message.contains("is not the path of workspace"),
            "{}",
            e.message
        );
        assert!(!w.forgotten(&b));
    }
    w.forget(&trailing, &a, false, true).await.unwrap();
    assert!(w.forgotten(&a));
}

// ---------------------------------------------------------------------------------------------
// forgotten ids never come back

#[tokio::test]
async fn a_moved_checkout_whose_id_was_forgotten_gets_a_new_id() {
    let w = World::new();
    let (root, a) = registered(&w, "a").await;
    let moved = w.path("moved");
    fs::rename(&root, &moved).unwrap();
    w.forget(&a, &a, false, false).await.unwrap();

    let info = w.resolve(&moved).await;
    assert_ne!(info.id, a);
    assert_eq!(info.outcome, WorkspaceOutcome::Reidentified);
    assert_eq!(
        info.note,
        Some(format!(
            "its old workspace id {a} was forgotten; it has a new id"
        ))
    );
    // The id file is rewritten with the new id; the old id has no row.
    assert_eq!(
        read_id_file(&moved.join(".git")).map(|f| f.id),
        Some(info.id.clone())
    );
    assert!(!w.has_row(&a));
    assert!(w.forgotten(&a));
    // Known from now on, under the new id.
    assert_eq!(w.resolve(&moved).await.id, info.id);
    assert_eq!(w.lookup(&moved).await.map(|i| i.id), Some(info.id));
}

#[tokio::test]
async fn a_recreated_checkout_with_the_forgotten_id_file_gets_a_new_id() {
    let w = World::new();
    let (root, a) = registered(&w, "a").await;
    let saved = w.path("saved");
    copy_tree(&root, &saved);
    fs::remove_dir_all(&root).unwrap();
    w.forget(&a, &a, false, false).await.unwrap();

    // The same path again, with the old id file.
    copy_tree(&saved, &root);
    assert_eq!(
        read_id_file(&root.join(".git")).map(|f| f.id),
        Some(a.clone())
    );
    let info = w.resolve(&root).await;
    assert_ne!(info.id, a);
    assert_eq!(info.outcome, WorkspaceOutcome::Reidentified);
    assert_eq!(
        read_id_file(&root.join(".git")).map(|f| f.id),
        Some(info.id)
    );
}

#[tokio::test]
async fn an_offline_checkout_forgotten_by_a_person_comes_back_with_a_new_id() {
    let w = World::new();
    let (root, a) = registered(&w, "share/a").await;
    let shown = display_path(&fs::canonicalize(&root).unwrap());
    fs::rename(w.path("share"), w.path("share-offline")).unwrap();
    w.forget(&shown, &a, false, true).await.unwrap();

    fs::rename(w.path("share-offline"), w.path("share")).unwrap();
    let info = w.resolve(&root).await;
    assert_ne!(info.id, a);
    assert_eq!(info.outcome, WorkspaceOutcome::Reidentified);
}

#[tokio::test]
async fn a_forgotten_worktree_comes_back_with_a_new_id() {
    let w = World::new();
    let (repo, _) = registered(&w, "repo").await;
    let wt = make_worktree(&repo, "wt1");
    let old = w.resolve(&wt).await.id;
    let shown = display_path(&wt);
    w.forget(&shown, &old, false, true).await.unwrap();
    let info = w.resolve(&wt).await;
    assert_ne!(info.id, old);
    assert_eq!(info.outcome, WorkspaceOutcome::Reidentified);
    let git_dir = fs::canonicalize(&repo)
        .unwrap()
        .join(".git")
        .join("worktrees")
        .join("wt1");
    assert_eq!(read_id_file(&git_dir).map(|f| f.id), Some(info.id));
}

// ---------------------------------------------------------------------------------------------
// prune

fn worktree_ids(w: &World) -> Vec<String> {
    let mut ids: Vec<String> = w
        .sql()
        .prepare("SELECT id FROM workspaces")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    ids.sort();
    ids
}

#[tokio::test]
async fn prune_forgets_only_gone_checkouts_of_one_project_and_lists_refusals() {
    let w = World::new();
    let (repo, main_id) = registered(&w, "p/repo").await;
    // Four worktrees of the project: gone, gone but held, present, and under a missing parent.
    let gone = make_worktree(&repo, "gone");
    let gone_id = w.resolve(&gone).await.id;
    let held = make_worktree(&repo, "held");
    let held_id = w.resolve(&held).await.id;
    w.acquire(&held_id, hold(), dev(0)).await;
    let present = make_worktree(&repo, "present");
    let present_id = w.resolve(&present).await.id;
    let offline = make_worktree_at(&repo, "offline", &w.path("p/vol/offline"));
    let offline_id = w.resolve(&offline).await.id;
    // Another project's gone checkout.
    let (other, other_id) = registered(&w, "q/other").await;

    fs::remove_dir_all(&gone).unwrap();
    fs::remove_dir_all(&held).unwrap();
    fs::remove_dir_all(&other).unwrap();
    fs::rename(w.path("p/vol"), w.path("p/vol-away")).unwrap();

    let prune = |dry_run| WorkspacePrune {
        project: ProjectRef {
            common_dir: display_path(&fs::canonicalize(repo.join(".git")).unwrap()),
            name: "app".into(),
        },
        dry_run,
    };

    // The preview lists, and changes nothing.
    let before = w.dump();
    let preview = prune_workspaces(&w.engine, prune(true)).await.unwrap();
    assert!(preview.dry_run);
    assert_eq!(
        preview
            .forgotten
            .iter()
            .map(|f| f.workspace_id.clone())
            .collect::<Vec<_>>(),
        vec![gone_id.clone()]
    );
    assert_eq!(preview.refused.len(), 1);
    assert_eq!(preview.refused[0].workspace_id, held_id);
    assert_eq!(preview.refused[0].reason, "a hold on fake-0");
    assert_eq!(w.dump(), before);

    let done = prune_workspaces(&w.engine, prune(false)).await.unwrap();
    assert!(!done.dry_run);
    assert_eq!(done.forgotten, preview.forgotten);
    assert_eq!(done.refused, preview.refused);
    assert!(w.forgotten(&gone_id));
    let mut left = vec![main_id, held_id, present_id, offline_id, other_id];
    left.sort();
    assert_eq!(worktree_ids(&w), left);
}

#[cfg(unix)]
#[tokio::test]
async fn prune_skips_an_unreadable_path() {
    use std::os::unix::fs::PermissionsExt;

    let w = World::new();
    let (repo, _) = registered(&w, "p/repo").await;
    let wt = make_worktree_at(&repo, "wt", &w.path("p/locked/wt"));
    let wt_id = w.resolve(&wt).await.id;
    let locked = w.path("p/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let done = prune_workspaces(
        &w.engine,
        WorkspacePrune {
            project: ProjectRef {
                common_dir: display_path(&fs::canonicalize(repo.join(".git")).unwrap()),
                name: "app".into(),
            },
            dry_run: false,
        },
    )
    .await;
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let done = done.unwrap();
    assert!(done.forgotten.is_empty(), "{done:?}");
    assert!(done.refused.is_empty(), "{done:?}");
    assert!(w.has_row(&wt_id));
}

#[tokio::test]
async fn prune_of_an_unregistered_project_is_refused() {
    let w = World::new();
    let repo = w.path("repo");
    make_checkout(&repo);
    let e = prune_workspaces(
        &w.engine,
        WorkspacePrune {
            project: project_ref(&repo),
            dry_run: true,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), ErrorCode::BadRequest);
    assert!(
        e.message.starts_with("no project is registered at"),
        "{}",
        e.message
    );
}

// ---------------------------------------------------------------------------------------------
// Both engines: H1b's ranges engine, and the claims engine's forget (merge with H1b)

#[tokio::test]
async fn forget_between_ensures_and_an_import_retires_ports_frees_the_block_and_blocks_undo() {
    use hostler::contract::ranges::{
        PORTS_POOL, RangeAllocation, RangeBurnRun, RangeDecl, RangeImportBinding,
        RangeImportManifest, RangeImportValues, RangePoolDefinition, RangePoolKind, RangeSlotValue,
    };
    use hostler::ranges::{FixedEphemeral, IdentifiedWorkspace, RangesEngine};

    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    let (_, b) = registered(&w, "b").await;
    let ranges = RangesEngine::new(
        Store::open(&w.db).unwrap(),
        Arc::new(TestClock(AtomicI64::new(2_000_000))),
        Arc::new(FixedEphemeral(Ok((49152, 65535)))),
    );
    let row = |id: &str| -> (String, String) {
        w.sql()
            .query_row(
                "SELECT path, git_dir FROM workspaces WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    let (a_path, a_git_dir) = row(&a);
    let (b_path, _) = row(&b);
    let metro = RangeDecl {
        name: "metro".into(),
        pool: PORTS_POOL.into(),
        slots: vec!["looky".into(), "pulse".into()],
    };
    let phones = RangeDecl {
        name: "phones".into(),
        pool: "phones".into(),
        slots: vec!["block".into()],
    };
    let port = |slot: &str, value: &str| RangeSlotValue {
        slot: slot.into(),
        value: value.into(),
        last: None,
    };

    // The one-time import defines both pools, burns 12100-12101 and binds A to them and to the
    // first block.
    let manifest = RangeImportManifest {
        pools: vec![
            RangePoolDefinition {
                name: PORTS_POOL.into(),
                kind: RangePoolKind::Ports,
                from: "12100".into(),
                to: "12199".into(),
                size: None,
                reserved: Vec::new(),
            },
            RangePoolDefinition {
                name: "phones".into(),
                kind: RangePoolKind::Block,
                from: "+79990000000".into(),
                to: "+79990000999".into(),
                size: Some(100),
                reserved: Vec::new(),
            },
        ],
        burn: vec![RangeBurnRun {
            pool: PORTS_POOL.into(),
            from: "12100".into(),
            to: "12101".into(),
        }],
        bindings: vec![RangeImportBinding {
            path: a_path.clone(),
            ranges: vec![
                RangeImportValues {
                    range: "metro".into(),
                    pool: PORTS_POOL.into(),
                    slots: vec![port("looky", "12100"), port("pulse", "12101")],
                },
                RangeImportValues {
                    range: "phones".into(),
                    pool: "phones".into(),
                    slots: vec![RangeSlotValue {
                        slot: "block".into(),
                        value: "+79990000000".into(),
                        last: Some("+79990000099".into()),
                    }],
                },
            ],
        }],
    };
    let identified = BTreeMap::from([(
        a_path.clone(),
        IdentifiedWorkspace {
            id: a.clone(),
            git_dir: a_git_dir,
        },
    )]);
    let import = ranges.import(&manifest, &identified).unwrap();

    // Both workspaces ensure their declared set: A's is the import's (a no-op), B gets new
    // values above the burn set and the next block.
    let values = |allocations: &[RangeAllocation]| -> Vec<(String, Vec<String>)> {
        allocations
            .iter()
            .map(|r| {
                (
                    r.range.clone(),
                    r.slots.iter().map(|s| s.value.clone()).collect(),
                )
            })
            .collect()
    };
    let decls = [metro.clone(), phones.clone()];
    let a_view = ranges.ensure(&a, &a_path, &decls).unwrap();
    assert_eq!(
        values(&a_view.allocations),
        vec![
            (
                "metro".to_owned(),
                vec!["12100".to_owned(), "12101".to_owned()]
            ),
            ("phones".to_owned(), vec!["+79990000000".to_owned()]),
        ]
    );
    let b_before = ranges.ensure(&b, &b_path, &decls).unwrap().allocations;
    assert_eq!(
        values(&b_before),
        vec![
            (
                "metro".to_owned(),
                vec!["12102".to_owned(), "12103".to_owned()]
            ),
            ("phones".to_owned(), vec!["+79990000100".to_owned()]),
        ]
    );

    // The claims engine forgets A (its path exists: a person's forget). The burned and issued
    // rows stay exactly as they were, import provenance included (no retagging).
    let issued_rows = || -> Vec<(String, i64, Option<String>)> {
        w.sql()
            .prepare("SELECT pool, value, import_id FROM range_issued ORDER BY pool, value")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let issued_before = issued_rows();
    let forgotten = w.forget(&a, &a, false, true).await.unwrap();
    assert_eq!(issued_rows(), issued_before);
    assert_eq!(values(&forgotten.released), values(&a_view.allocations));
    assert!(w.forgotten(&a));

    // The import's undo refuses, naming A's missing allocations, and changes nothing.
    let before = w.dump();
    let e = ranges.import_undo(&import.id).unwrap_err();
    assert_eq!(code(&e), ErrorCode::RangeConflict);
    let problems: Vec<String> = e.details["problems"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    for range in ["metro", "phones"] {
        let missing =
            format!("allocation {range} of {a_path} ({a}): missing (its workspace was forgotten)");
        assert!(
            problems.iter().any(|p| p.starts_with(&missing)),
            "{missing:?} not in {problems:?}"
        );
    }
    assert_eq!(w.dump(), before);

    // A new workspace never gets A's ports again, and gets A's block back (lowest first).
    let (_, c) = registered(&w, "c").await;
    let (c_path, _) = row(&c);
    let c_view = ranges.ensure(&c, &c_path, &decls).unwrap();
    assert_eq!(
        values(&c_view.allocations),
        vec![
            (
                "metro".to_owned(),
                vec!["12104".to_owned(), "12105".to_owned()]
            ),
            ("phones".to_owned(), vec!["+79990000000".to_owned()]),
        ]
    );
    // B keeps its values.
    assert_eq!(
        ranges.ensure(&b, &b_path, &decls).unwrap().allocations,
        b_before
    );
    let issued: Vec<i64> = w
        .sql()
        .prepare("SELECT value FROM range_issued WHERE pool = 'ports' ORDER BY value")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(issued, vec![12100, 12101, 12102, 12103, 12104, 12105]);
}

// ---------------------------------------------------------------------------------------------
// Fix round 1 (review h2-r1)

/// Waits until the engine has collected the sources more than `above` times.
async fn collected_past(w: &World, above: u64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while w.source.state.lock().unwrap().collects <= above {
        assert!(
            std::time::Instant::now() < deadline,
            "the forget never collected"
        );
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
}

fn collects(w: &World) -> u64 {
    w.source.state.lock().unwrap().collects
}

fn session_at(path: String, device: u32) -> ForeignClaim {
    ForeignClaim {
        resource: dev(device),
        source: "agent-device".into(),
        description: "session default".into(),
        workspace_path: Some(path),
        since_ms: Some(1),
        stop: None,
        workspace_id: None,
    }
}

fn shown(path: &Path) -> String {
    display_path(&fs::canonicalize(path).unwrap())
}

/// H2-1: until agent-device's first good read, nothing is forgotten or pruned.
#[tokio::test]
async fn forget_and_prune_wait_for_the_first_session_read() {
    let w = World::new();
    let (repo, a) = registered(&w, "p/repo").await;
    let wt = make_worktree(&repo, "wt");
    let wt_id = w.resolve(&wt).await.id;
    fs::remove_dir_all(&wt).unwrap();
    w.source.state.lock().unwrap().first_read_pending = true;
    let first_read = "agent-device has not finished its first read since the service started, \
                      so this workspace's sessions cannot be seen gone yet";

    assert_eq!(refused_with(&w, &a).await, vec![first_read.to_owned()]);
    let before = w.dump();
    let pruned = prune_workspaces(
        &w.engine,
        WorkspacePrune {
            project: project_ref(&repo),
            dry_run: false,
        },
    )
    .await
    .unwrap();
    assert!(pruned.forgotten.is_empty());
    assert_eq!(pruned.refused.len(), 1);
    assert_eq!(pruned.refused[0].workspace_id, wt_id);
    assert_eq!(pruned.refused[0].reason, first_read);
    assert_eq!(w.dump(), before);

    // The first read finds A's session: refused for it.
    {
        let mut state = w.source.state.lock().unwrap();
        state.first_read_pending = false;
        state.read = Some(0);
        state.sessions = vec![session_at(format!("{}/src", shown(&repo)), 1)];
    }
    assert_eq!(
        refused_with(&w, &a).await,
        vec!["a session of agent-device on fake-1".to_owned()]
    );
    // A good empty read: forgotten.
    w.source.state.lock().unwrap().sessions.clear();
    w.forget(&a, &a, false, true).await.unwrap();
}

/// H2-2, a forced release: the end's workspace is unknown until a read, so forget refuses.
#[tokio::test]
async fn a_forced_release_keeps_the_victim_unforgettable_until_checked() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    let (_, b) = registered(&w, "b").await;
    w.source.ends.store(1, Ordering::SeqCst);
    w.source.state.lock().unwrap().read = Some(1);
    let ClaimOutcome::Granted { claim } = w.acquire(&a, hold(), dev(0)).await else {
        panic!("not granted")
    };
    let forcer = w.proc(55);
    w.engine
        .lock()
        .await
        .force_release(&claim.id, "fake-0", &b, &forcer)
        .unwrap();
    let unknown = "fake-0 is being checked: its last claim end (a takeover or a forced release) \
                   waits for a fresh agent-device read, and until then whose session it is \
                   cannot be told";
    assert_eq!(refused_with(&w, &a).await, vec![unknown.to_owned()]);
    // A person's explicit override (`devices forget-sessions`) clears the end.
    w.engine.lock().await.forget_device_end(&dev(0)).unwrap();
    w.forget(&a, &a, false, true).await.unwrap();
}

/// H2-2, a takeover whose taker released before a read: the same, until the read.
#[tokio::test]
async fn a_takeover_released_before_a_read_keeps_the_victim_unforgettable_until_the_read() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    let (_, b) = registered(&w, "b").await;
    w.source.ends.store(1, Ordering::SeqCst);
    w.source.state.lock().unwrap().read = Some(1);
    w.acquire(&a, hold(), dev(0)).await;
    let taker = w.proc(500);
    let wanted = request(&b, taker.clone(), lease(), dev(0));
    let plan = w
        .engine
        .lock()
        .await
        .seize_begin(
            SeizeBegin {
                resource: dev(0),
                confirmation: "fake-0".into(),
                request: wanted,
            },
            &no_heavy(),
        )
        .unwrap();
    let outcome = w
        .engine
        .lock()
        .await
        .seize_commit(
            SeizeCommit {
                plan_id: plan.plan_id,
                requester: taker.clone(),
                evidence: Vec::new(),
            },
            &no_heavy(),
        )
        .unwrap();
    let ClaimOutcome::Granted { claim } = outcome.outcome else {
        panic!("not granted")
    };
    w.engine
        .lock()
        .await
        .release(ClaimRelease {
            claim_id: claim.id,
            workspace_id: b.clone(),
            requester: taker,
            exit_code: Some(0),
        })
        .unwrap();
    let live = refused_with(&w, &a).await;
    assert_eq!(live.len(), 1, "{live:?}");
    assert!(live[0].starts_with("fake-0 is being checked: its last claim end (a takeover"));
    // The read after the ends: forgotten.
    w.source.state.lock().unwrap().read = Some(w.source.ends.load(Ordering::SeqCst));
    w.forget(&a, &a, false, true).await.unwrap();
}

/// H2-3: a session (or an unreadable source) published while the forget waits for the store's
/// writer is seen by the checks inside the transaction, and the forget is rolled back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_published_while_forget_waits_for_the_writer_refuses_it() {
    for unreadable in [false, true] {
        let w = Arc::new(World::new());
        let (root, a) = registered(&w, "a").await;
        w.source.state.lock().unwrap().read = Some(0);
        let before = w.dump();
        let writer = w.sql();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let seen = collects(&w);
        let forget = tokio::spawn({
            let (w, a) = (w.clone(), a.clone());
            async move { w.forget(&a, &a, false, true).await }
        });
        // The forget's first checks are done (empty, readable); it now waits for the writer.
        collected_past(&w, seen).await;
        {
            let mut state = w.source.state.lock().unwrap();
            if unreadable {
                state.unreadable = Some("status timed out".into());
            } else {
                state.sessions = vec![session_at(shown(&root), 1)];
            }
        }
        writer.execute_batch("COMMIT").unwrap();
        let e = forget.await.unwrap().unwrap_err();
        assert_eq!(code(&e), ErrorCode::ResourceInUse, "{e:?}");
        let expected = if unreadable {
            "agent-device's sessions cannot be read now (status timed out), so this \
             workspace's sessions cannot be seen gone"
        } else {
            "a session of agent-device on fake-1"
        };
        assert_eq!(live_of(&e), vec![expected.to_owned()]);
        assert_eq!(w.dump(), before);
    }
}

/// H2-4: two rows at one path. Whichever id sorts last, a session there refuses the forget of
/// either; a path target naming both is refused; a nested worktree's longer prefix wins alone.
#[tokio::test]
async fn rows_tied_at_one_path_both_count_as_a_sessions_owner() {
    for other in [
        "00000000-0000-4000-8000-000000000000",
        "ffffffff-ffff-4fff-bfff-ffffffffffff",
    ] {
        let w = World::new();
        let (root, b) = registered(&w, "p").await;
        let path = shown(&root);
        let project: String = w
            .sql()
            .query_row(
                "SELECT project_id FROM workspaces WHERE id = ?1",
                [&b],
                |r| r.get(0),
            )
            .unwrap();
        // An older row at the same path (its checkout moved away, not resolved since).
        w.sql()
            .execute(
                "INSERT INTO workspaces (id, project_id, path, git_dir, created_at_ms, \
                 last_seen_ms) VALUES (?1, ?2, ?3, '/moved/.git', 1, 1)",
                rusqlite::params![other, project, path],
            )
            .unwrap();
        w.source.state.lock().unwrap().sessions = vec![session_at(format!("{path}/src"), 1)];
        let tied = "a session of agent-device on fake-1 (its checkout cannot be told apart from \
                    1 other registered workspace(s) at the same path)";
        for id in [b.as_str(), other] {
            assert_eq!(refused_with(&w, id).await, vec![tied.to_owned()], "{id}");
        }
        let before = w.dump();
        for id in [b.as_str(), other] {
            let e = w.forget(&path, id, false, true).await.unwrap_err();
            assert_eq!(code(&e), ErrorCode::BadRequest);
            assert!(
                e.message.starts_with(&format!(
                    "2 workspaces are registered at {path}; name the one"
                )),
                "{}",
                e.message
            );
        }
        assert_eq!(w.dump(), before);

        // A nested worktree: its session belongs to it alone.
        let inner = make_worktree_at(&root, "inner", &root.join("inner"));
        let inner_id = w.resolve(&inner).await.id;
        w.source.state.lock().unwrap().sessions =
            vec![session_at(format!("{}/e2e", shown(&inner)), 1)];
        assert_eq!(
            refused_with(&w, &inner_id).await,
            vec!["a session of agent-device on fake-1".to_owned()]
        );
        // So the tied row may go, by its id.
        w.forget(other, other, false, true).await.unwrap();
        assert!(w.forgotten(other));
    }
}

/// H2-5: a checkout whose real path is not UTF-8, reached through a UTF-8 link, is refused by
/// the service as by the CLI; nothing is recorded.
#[cfg(unix)]
#[tokio::test]
async fn a_checkout_path_that_is_not_utf8_is_refused_through_a_utf8_alias() {
    use std::os::unix::ffi::OsStrExt;

    let w = World::new();
    let real = w.dir.path().join(std::ffi::OsStr::from_bytes(b"repo-\xff"));
    // macOS (APFS) refuses such a name; Linux takes it.
    if fs::create_dir(&real).is_err() {
        return;
    }
    make_checkout(&real);
    let alias = w.path("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let before = w.dump();
    let project = ProjectRef {
        common_dir: display_path(&alias.join(".git")),
        name: "app".into(),
    };
    let e = resolve_workspace(
        &w.engine,
        WorkspaceResolve {
            project: project.clone(),
            root: display_path(&alias),
            declared: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotInProject);
    assert!(e.message.contains("is not valid UTF-8"), "{}", e.message);
    let e = lookup_workspace(
        &w.engine,
        WorkspaceLookupQuery {
            project,
            root: display_path(&alias),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), ErrorCode::NotInProject);
    assert_eq!(w.dump(), before);
    assert_eq!(read_id_file(&real.join(".git")), None);
}

/// H2-6: a new repository at the old project's path selects nothing; the commit also checks the
/// row's project.
#[tokio::test]
async fn prune_never_selects_the_old_project_at_a_reused_path() {
    let w = World::new();
    let (repo, _) = registered(&w, "p/repo").await;
    let wt = make_worktree(&repo, "wt");
    let wt_id = w.resolve(&wt).await.id;
    fs::remove_dir_all(&wt).unwrap();
    // The old checkout moves away (still on disk); another repository takes its place.
    fs::rename(&repo, w.path("p/repo-moved")).unwrap();
    make_checkout(&repo);
    let before = w.dump();
    for dry_run in [true, false] {
        let e = prune_workspaces(
            &w.engine,
            WorkspacePrune {
                project: project_ref(&repo),
                dry_run,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(code(&e), ErrorCode::BadRequest);
        assert!(
            e.message.starts_with("no project is registered at"),
            "{}",
            e.message
        );
    }
    assert_eq!(w.dump(), before);
    assert!(w.has_row(&wt_id));
}

#[tokio::test]
async fn the_commit_refuses_a_row_whose_project_changed() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    let (path, git_dir, project): (String, String, String) = w
        .sql()
        .query_row(
            "SELECT path, git_dir, project_id FROM workspaces WHERE id = ?1",
            [&a],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let store = Store::open(&w.db).unwrap();
    let commit = |project_id: &str| {
        store
            .forget_workspace(
                &ForgetCommit {
                    id: &a,
                    path: &path,
                    git_dir: &git_dir,
                    project_id,
                    drop_reservations: &[],
                    dry_run: false,
                    now_ms: 5,
                },
                &|_, _| Ok(None),
            )
            .unwrap()
    };
    let before = w.dump();
    assert_eq!(commit("another-project"), ForgetStored::Changed);
    assert_eq!(w.dump(), before);
    assert!(matches!(commit(&project), ForgetStored::Forgotten { .. }));
    assert!(w.forgotten(&a));
}

/// Allocations for the size tests: a ports pool (once) and one single-port range per name.
fn seed_ports(w: &World, ws: &str, ranges: &[(&str, u32)]) {
    let conn = w.sql();
    conn.execute(
        "INSERT OR IGNORE INTO range_pools (name, kind, bounds_json, size, reserved_json, \
         high_water, defined_by, import_id) VALUES ('ports', 'ports', \
         '{\"from\":\"12100\",\"to\":\"12999\"}', NULL, '[]', NULL, 'person', NULL)",
        [],
    )
    .unwrap();
    for (range, port) in ranges {
        conn.execute(
            "INSERT INTO range_issued (pool, value, import_id) VALUES ('ports', ?1, NULL)",
            [port],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO range_allocations (workspace_id, range_name, pool, slots_json, \
             generation, allocated_at_ms, import_id) VALUES (?1, ?2, 'ports', ?3, 1, 5, NULL)",
            rusqlite::params![
                ws,
                range,
                format!("[{{\"slot\":\"a\",\"value\":\"{port}\",\"last\":null}}]")
            ],
        )
        .unwrap();
    }
}

/// H2-8: more gone checkouts than one prune handles is refused, changing nothing.
#[tokio::test]
async fn prune_refuses_more_rows_than_its_cap_and_changes_nothing() {
    let w = World::new();
    let (repo, _) = registered(&w, "p/repo").await;
    let mut ids = Vec::new();
    for (i, name) in ["g0", "g1", "g2"].iter().enumerate() {
        let wt = make_worktree(&repo, name);
        let id = w.resolve(&wt).await.id;
        let base = 12100 + 10 * i as u32;
        seed_ports(&w, &id, &[("m1", base), ("m2", base + 1), ("m3", base + 2)]);
        fs::remove_dir_all(&wt).unwrap();
        ids.push(id);
    }
    let prune = |dry_run| WorkspacePrune {
        project: project_ref(&repo),
        dry_run,
    };
    let before = w.dump();
    w.engine.lock().await.set_answer_limits(AnswerLimits {
        bytes: 4 * 1024 * 1024,
        prune_rows: 2,
    });
    for dry_run in [true, false] {
        let e = prune_workspaces(&w.engine, prune(dry_run))
            .await
            .unwrap_err();
        assert!(
            e.message
                .starts_with("3 checkouts of this project are gone; one prune forgets at most 2"),
            "{}",
            e.message
        );
        assert!(e.message.contains("nothing was changed"));
    }
    assert_eq!(w.dump(), before);

    w.engine
        .lock()
        .await
        .set_answer_limits(AnswerLimits::default());
    let done = prune_workspaces(&w.engine, prune(false)).await.unwrap();
    assert_eq!(done.forgotten.len(), 3);
    assert!(ids.iter().all(|id| w.forgotten(id)));
}

#[tokio::test]
async fn a_forget_whose_answer_is_too_large_changes_nothing() {
    let w = World::new();
    let (_, a) = registered(&w, "a").await;
    seed_ports(&w, &a, &[("m1", 12100), ("m2", 12101)]);
    w.engine.lock().await.set_answer_limits(AnswerLimits {
        bytes: 200,
        prune_rows: 256,
    });
    let before = w.dump();
    let e = w.forget(&a, &a, false, true).await.unwrap_err();
    assert_eq!(code(&e), ErrorCode::BadRequest);
    assert!(
        e.message.starts_with(&format!(
            "the answer to forgetting workspace {a} would take"
        )),
        "{}",
        e.message
    );
    assert!(
        e.message
            .ends_with("more than the 200 one answer may carry; nothing was changed")
    );
    assert_eq!(w.dump(), before);
}

/// H2-9: the path comes back while an agent's forget waits for the writer: the probe inside the
/// transaction refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_path_back_before_the_transaction_refuses_an_agents_forget() {
    let w = Arc::new(World::new());
    let (root, a) = registered(&w, "a").await;
    fs::remove_dir_all(&root).unwrap();
    let before = w.dump();
    let writer = w.sql();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let seen = collects(&w);
    let forget = tokio::spawn({
        let (w, a) = (w.clone(), a.clone());
        async move { w.forget(&a, &a, false, false).await }
    });
    // The first probe saw it gone and the first checks are done.
    collected_past(&w, seen).await;
    make_checkout(&root);
    writer.execute_batch("COMMIT").unwrap();
    let e = forget.await.unwrap().unwrap_err();
    assert_eq!(code(&e), ErrorCode::PermissionDenied, "{e:?}");
    assert_eq!(w.dump(), before);
}

/// H2-9: the row changes while a person's forget waits for the writer: refused, unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_changed_before_the_transaction_refuses_the_forget() {
    for column in ["path", "git_dir"] {
        let w = Arc::new(World::new());
        let (_, a) = registered(&w, "a").await;
        let writer = w.sql();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let seen = collects(&w);
        let forget = tokio::spawn({
            let (w, a) = (w.clone(), a.clone());
            async move { w.forget(&a, &a, false, true).await }
        });
        collected_past(&w, seen).await;
        writer
            .execute(
                &format!("UPDATE workspaces SET {column} = {column} || '-moved' WHERE id = ?1"),
                [&a],
            )
            .unwrap();
        writer.execute_batch("COMMIT").unwrap();
        let before = w.dump();
        let e = forget.await.unwrap().unwrap_err();
        assert_eq!(code(&e), ErrorCode::BadRequest, "{e:?}");
        assert!(
            e.message.contains("changed while it was checked"),
            "{}",
            e.message
        );
        assert_eq!(w.dump(), before);
        assert!(!w.forgotten(&a));
    }
}

// ---------------------------------------------------------------------------------------------
// Fix round 2 (review h2-r2)

/// Registered linked worktrees of `repo` at `places`, removed (gone); their ids in order.
async fn gone_worktrees(w: &World, repo: &Path, places: &[PathBuf]) -> Vec<String> {
    let mut ids = Vec::new();
    for (i, place) in places.iter().enumerate() {
        let wt = make_worktree_at(repo, &format!("w{i}"), place);
        ids.push(w.resolve(&wt).await.id);
        fs::remove_dir_all(&wt).unwrap();
    }
    ids
}

/// The ids in `forgotten_workspaces`, sorted.
fn tombstones(w: &World) -> Vec<String> {
    let mut ids: Vec<String> = w
        .sql()
        .prepare("SELECT id FROM forgotten_workspaces")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    ids.sort();
    ids
}

fn forgotten_ids(outcome: &hostler::contract::claims::WorkspacePruneOutcome) -> Vec<String> {
    let mut ids: Vec<String> = outcome
        .forgotten
        .iter()
        .map(|f| f.workspace_id.clone())
        .collect();
    ids.sort();
    ids
}

fn encoded(outcome: &hostler::contract::claims::WorkspacePruneOutcome) -> usize {
    serde_json::to_vec(outcome).unwrap().len()
}

/// The trailer an answer ends with when it could not list everything.
fn trailer_of(outcome: &hostler::contract::claims::WorkspacePruneOutcome) -> Option<String> {
    outcome
        .refused
        .iter()
        .find(|r| r.workspace_id.is_empty())
        .map(|r| r.reason.clone())
}

/// After a real prune under `budget`: the answer fits, what is committed is exactly what is
/// reported, and the trailer counts the gone rows neither forgotten nor listed.
fn assert_bounded(
    w: &World,
    outcome: &hostler::contract::claims::WorkspacePruneOutcome,
    gone: usize,
    budget: usize,
) {
    assert!(
        encoded(outcome) <= budget,
        "{} > {budget}",
        encoded(outcome)
    );
    assert_eq!(tombstones(w), forgotten_ids(outcome));
    let listed = outcome.forgotten.len()
        + outcome
            .refused
            .iter()
            .filter(|r| !r.workspace_id.is_empty())
            .count();
    match gone - listed {
        0 => assert_eq!(trailer_of(outcome), None),
        rest => assert_eq!(
            trailer_of(outcome),
            Some(format!(
                "{rest} more gone checkouts were not pruned; run prune again"
            ))
        ),
    }
}

/// H2-2-1, the review's exact boundary: 20 gone rows and a budget of exactly the full
/// preview's size. The answer bounds itself; an unchanged preview agrees with the real pass.
#[tokio::test]
async fn prune_bounds_its_answer_at_the_exact_boundary() {
    let w = World::new();
    let (repo, _) = registered(&w, "p/repo").await;
    let places: Vec<PathBuf> = (0..20).map(|i| w.path(&format!("p/{i:02}"))).collect();
    gone_worktrees(&w, &repo, &places).await;
    let prune = |dry_run| WorkspacePrune {
        project: project_ref(&repo),
        dry_run,
    };
    let full = prune_workspaces(&w.engine, prune(true)).await.unwrap();
    assert_eq!(full.forgotten.len(), 20);
    let budget = encoded(&full);
    w.engine.lock().await.set_answer_limits(AnswerLimits {
        bytes: budget,
        prune_rows: 256,
    });
    let preview = prune_workspaces(&w.engine, prune(true)).await.unwrap();
    assert!(encoded(&preview) <= budget);
    assert!(
        preview.forgotten.len() < 20,
        "the trailer's room is reserved"
    );
    assert!(tombstones(&w).is_empty());

    let real = prune_workspaces(&w.engine, prune(false)).await.unwrap();
    assert_bounded(&w, &real, 20, budget);
    assert_eq!(forgotten_ids(&real), forgotten_ids(&preview));
    assert_eq!(real.refused, preview.refused);

    // The rest on the next prune.
    w.engine
        .lock()
        .await
        .set_answer_limits(AnswerLimits::default());
    let rest = prune_workspaces(&w.engine, prune(false)).await.unwrap();
    assert_eq!(rest.forgotten.len() + real.forgotten.len(), 20);
    assert_eq!(trailer_of(&rest), None);
}

/// H2-2-1: paths whose control bytes take six bytes each in JSON are counted as encoded.
#[tokio::test]
async fn prune_counts_escaped_paths_as_encoded() {
    let w = World::new();
    let (repo, _) = registered(&w, "p/repo").await;
    let escaped = "\u{1}".repeat(40);
    let places: Vec<PathBuf> = (0..6).map(|i| w.path(&format!("p/{escaped}{i}"))).collect();
    if fs::create_dir_all(&places[0]).is_err() {
        return; // a filesystem that refuses control bytes in names
    }
    fs::remove_dir(&places[0]).unwrap();
    gone_worktrees(&w, &repo, &places).await;
    let prune = |dry_run| WorkspacePrune {
        project: project_ref(&repo),
        dry_run,
    };
    let full = prune_workspaces(&w.engine, prune(true)).await.unwrap();
    assert_eq!(full.forgotten.len(), 6);
    // Half the full answer: by raw lengths far more would seem to fit.
    let budget = encoded(&full) / 2;
    w.engine.lock().await.set_answer_limits(AnswerLimits {
        bytes: budget,
        prune_rows: 256,
    });
    let real = prune_workspaces(&w.engine, prune(false)).await.unwrap();
    assert!(!real.forgotten.is_empty());
    assert_bounded(&w, &real, 6, budget);
}

/// H2-2-1: rows that were not gone at the preview (their parent away, so unknown) are gone at
/// the real run. The real pass bounds itself, whatever the preview saw.
#[tokio::test]
async fn prune_bounds_a_newly_gone_suffix() {
    let w = World::new();
    let (repo, _) = registered(&w, "p/repo").await;
    let mut places: Vec<PathBuf> = (0..5).map(|i| w.path(&format!("p/a/w{i}"))).collect();
    places.extend((5..12).map(|i| w.path(&format!("p/z/w{i}"))));
    gone_worktrees(&w, &repo, &places).await;
    let prune = |dry_run| WorkspacePrune {
        project: project_ref(&repo),
        dry_run,
    };
    fs::rename(w.path("p/z"), w.path("p/z-away")).unwrap();
    let preview = prune_workspaces(&w.engine, prune(true)).await.unwrap();
    assert_eq!(preview.forgotten.len(), 5);
    let budget = encoded(&preview);
    w.engine.lock().await.set_answer_limits(AnswerLimits {
        bytes: budget,
        prune_rows: 256,
    });
    fs::rename(w.path("p/z-away"), w.path("p/z")).unwrap();
    let real = prune_workspaces(&w.engine, prune(false)).await.unwrap();
    assert_bounded(&w, &real, 12, budget);
    assert!(trailer_of(&real).is_some());
}

/// H2-2-2: a project re-pointed by a moved checkout's id has no recorded identity until it is
/// resolved at its new place; a prune from another repository there selects nothing, dry or
/// real, and the old project's allocation stays.
#[tokio::test]
async fn prune_needs_both_directory_identities() {
    let w = World::new();
    let (repo, _) = registered(&w, "p/repo").await;
    let wt = make_worktree(&repo, "wt");
    let wt_id = w.resolve(&wt).await.id;
    seed_ports(&w, &wt_id, &[("metro", 12100)]);
    fs::remove_dir_all(&wt).unwrap();
    // Moved by a copy (a new inode, the id file kept) and resolved once: re-pointed by its id.
    let copy = w.path("p/repo2");
    copy_tree(&repo, &copy);
    fs::remove_dir_all(&repo).unwrap();
    let moved = w.resolve(&copy).await;
    assert_eq!(moved.outcome, WorkspaceOutcome::Moved);
    assert!(moved.project_repointed);
    // Moved away again; another repository takes the place.
    fs::rename(&copy, w.path("p/repo3")).unwrap();
    make_checkout(&copy);
    let before = w.dump();
    for dry_run in [true, false] {
        let e = prune_workspaces(
            &w.engine,
            WorkspacePrune {
                project: project_ref(&copy),
                dry_run,
            },
        )
        .await
        .unwrap_err();
        assert_eq!(code(&e), ErrorCode::BadRequest);
        assert!(
            e.message
                .contains("cannot be confirmed as the directory of project"),
            "{}",
            e.message
        );
        assert!(e.message.contains("nothing was changed"));
    }
    assert_eq!(w.dump(), before);
    assert_eq!(
        w.count(
            "SELECT COUNT(*) FROM range_allocations WHERE workspace_id = ?1",
            &wt_id
        ),
        1
    );
}

// ---------------------------------------------------------------------------------------------
// HR-10: prune's deadline

/// The deadline passes while the first forget waits for the store's writer: its transaction
/// rolls back at the last check before commit, nothing more is tried, and the trailer counts
/// every gone checkout.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_stops_at_its_deadline_before_any_commit() {
    let w = Arc::new(World::new());
    let (repo, _) = registered(&w, "p/repo").await;
    let places: Vec<PathBuf> = (0..3).map(|i| w.path(&format!("p/g{i}"))).collect();
    gone_worktrees(&w, &repo, &places).await;
    let before = w.dump();
    let writer = w.sql();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_millis(1500);
    let prune = tokio::spawn({
        let (w, project) = (w.clone(), project_ref(&repo));
        async move {
            prune_workspaces_by(
                &w.engine,
                WorkspacePrune {
                    project,
                    dry_run: false,
                },
                deadline,
            )
            .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    writer.execute_batch("COMMIT").unwrap();
    let outcome = prune.await.unwrap().unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(6));
    assert!(outcome.forgotten.is_empty(), "{outcome:?}");
    assert_eq!(
        trailer_of(&outcome),
        Some("3 more gone checkouts were not pruned; run prune again".into())
    );
    assert_eq!(outcome.refused.len(), 1);
    assert_eq!(w.dump(), before);
}

/// HR2-6: the clock starts before the claims lock is taken. Held past the deadline by another
/// request, the lock is released with a gone checkout present: prune commits nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prune_waiting_for_the_claims_lock_past_its_deadline_commits_nothing() {
    let w = Arc::new(World::new());
    let (repo, _) = registered(&w, "p/repo").await;
    gone_worktrees(&w, &repo, &[w.path("p/gone")]).await;
    let before = w.dump();
    let held = w.engine.lock().await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let prune = tokio::spawn({
        let (w, project) = (w.clone(), project_ref(&repo));
        async move {
            prune_workspaces_by(
                &w.engine,
                WorkspacePrune {
                    project,
                    dry_run: false,
                },
                deadline,
            )
            .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    drop(held);
    let outcome = prune.await.unwrap().unwrap();
    assert!(outcome.forgotten.is_empty(), "{outcome:?}");
    assert_eq!(outcome.refused.len(), 1);
    assert_eq!(
        outcome.refused[0].reason,
        "prune ran out of time before it could look at the checkouts; nothing was pruned; run \
         prune again"
    );
    assert_eq!(w.dump(), before);
}
