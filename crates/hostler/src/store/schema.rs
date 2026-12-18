//! Schema migrations driven by `PRAGMA user_version` (plan Task 5, P3a Task 3, P3b Task 1).

use anyhow::Context;
use rusqlite::Connection;

pub(crate) const SCHEMA_VERSION: i64 = 7;

pub(crate) const MIGRATION_V1: &str = "
CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE heavy_entries (id TEXT PRIMARY KEY, ticket INTEGER NOT NULL UNIQUE, kind TEXT NOT NULL,
  command TEXT NOT NULL, cwd TEXT NOT NULL, workspace_root TEXT, holder_json TEXT NOT NULL,
  child_json TEXT, group_json TEXT, state TEXT NOT NULL CHECK (state IN ('waiting','running')),
  enqueued_at_ms INTEGER NOT NULL, granted_at_ms INTEGER);
CREATE TABLE heavy_history (id TEXT PRIMARY KEY, ticket INTEGER NOT NULL, kind TEXT NOT NULL,
  command TEXT NOT NULL, cwd TEXT NOT NULL, workspace_root TEXT, enqueued_at_ms INTEGER NOT NULL,
  granted_at_ms INTEGER, finished_at_ms INTEGER NOT NULL, exit_code INTEGER, outcome TEXT NOT NULL);
CREATE INDEX heavy_history_finished ON heavy_history (finished_at_ms);
";

const MIGRATION_V2: &str = "
CREATE TABLE projects (id TEXT PRIMARY KEY, common_dir TEXT NOT NULL UNIQUE, name TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL, approved_at_ms INTEGER, group_uuid TEXT);
CREATE TABLE secret_shares (source_project TEXT NOT NULL REFERENCES projects(id),
  name TEXT NOT NULL, target_project TEXT NOT NULL REFERENCES projects(id),
  created_at_ms INTEGER NOT NULL, PRIMARY KEY (target_project, name));
CREATE TABLE secret_requests (id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id),
  name TEXT NOT NULL, reason TEXT NOT NULL, requester_json TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('pending','stored','declined','withdrawn','timed_out')),
  created_at_ms INTEGER NOT NULL, answered_at_ms INTEGER);
CREATE INDEX secret_requests_pending ON secret_requests (state, project_id, name);
CREATE TABLE secret_materializations (run_id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
  names_json TEXT NOT NULL, workspace TEXT NOT NULL, command TEXT NOT NULL, at_ms INTEGER NOT NULL);
CREATE INDEX secret_materializations_at ON secret_materializations (at_ms);
";

const MIGRATION_V3: &str = "
CREATE TABLE workspaces (id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id),
  path TEXT NOT NULL, git_dir TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
  last_seen_ms INTEGER NOT NULL, root_dev INTEGER);
CREATE INDEX workspaces_path ON workspaces (path);
CREATE TABLE claims (id TEXT PRIMARY KEY, resource TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('lease','hold','reservation')),
  parent TEXT, workspace_id TEXT NOT NULL REFERENCES workspaces(id), holder_json TEXT,
  child_json TEXT, group_json TEXT, binding_json TEXT, command TEXT,
  granted_at_ms INTEGER NOT NULL, nested_in TEXT);
CREATE INDEX claims_resource ON claims (resource);
CREATE INDEX claims_parent ON claims (parent);
CREATE TABLE claim_requests (id TEXT PRIMARY KEY, ticket INTEGER NOT NULL UNIQUE,
  selector_json TEXT NOT NULL, workspace_id TEXT NOT NULL REFERENCES workspaces(id),
  requester_json TEXT NOT NULL, purpose_json TEXT NOT NULL, created_at_ms INTEGER NOT NULL,
  nested_in TEXT);
CREATE TABLE claim_history (id TEXT PRIMARY KEY, resource TEXT NOT NULL, kind TEXT NOT NULL,
  workspace_path TEXT NOT NULL, command TEXT, granted_at_ms INTEGER, ended_at_ms INTEGER NOT NULL,
  reason TEXT NOT NULL, exit_code INTEGER, detail TEXT);
CREATE INDEX claim_history_ended ON claim_history (ended_at_ms);
CREATE TABLE seizures (id TEXT PRIMARY KEY, resource TEXT NOT NULL,
  from_workspace_path TEXT NOT NULL, from_kind TEXT NOT NULL, from_pid INTEGER,
  by_workspace_path TEXT NOT NULL, by_pid INTEGER NOT NULL, at_ms INTEGER NOT NULL,
  stranded INTEGER NOT NULL, forced INTEGER NOT NULL DEFAULT 0);
ALTER TABLE projects ADD COLUMN dir_identity TEXT;
ALTER TABLE heavy_entries ADD COLUMN nested_in TEXT;
CREATE INDEX projects_dir_identity ON projects (dir_identity);
";

/// P3b: devices, their apps and install history, boots, claim windows, the last good
/// agent-device read (L51), the record of `forget-sessions` (L54), and a seizure's source
/// (P2-12). `claim_windows.head_commit`: `commit` is an SQL keyword (P-11).
const MIGRATION_V4: &str = "
CREATE TABLE devices (resource TEXT PRIMARY KEY, platform TEXT NOT NULL, kind TEXT NOT NULL,
  alias TEXT UNIQUE COLLATE NOCASE, alias_by_person INTEGER NOT NULL DEFAULT 0, model TEXT NOT NULL,
  name TEXT, os_version TEXT, note TEXT, coredevice_id TEXT, serials_json TEXT NOT NULL DEFAULT '[]',
  first_seen_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL, registered_at_ms INTEGER);
CREATE TABLE device_apps (resource TEXT NOT NULL, app_id TEXT NOT NULL, version_name TEXT,
  version_code TEXT, installed_json TEXT, updated_json TEXT, first_seen_ms INTEGER NOT NULL,
  last_seen_ms INTEGER NOT NULL, PRIMARY KEY (resource, app_id));
CREATE TABLE device_snapshots (resource TEXT PRIMARY KEY, at_ms INTEGER NOT NULL, ok INTEGER NOT NULL);
CREATE TABLE device_installs (id TEXT PRIMARY KEY, resource TEXT NOT NULL, app_id TEXT NOT NULL,
  change TEXT NOT NULL, version_name TEXT, version_code TEXT, when_json TEXT NOT NULL,
  source_json TEXT NOT NULL, recorded_at_ms INTEGER NOT NULL);
CREATE INDEX device_installs_at ON device_installs (recorded_at_ms);
CREATE INDEX device_installs_device ON device_installs (resource, recorded_at_ms);
CREATE TABLE device_boots (resource TEXT PRIMARY KEY, booted_at_ms INTEGER NOT NULL,
  identity_json TEXT NOT NULL, claim_id TEXT NOT NULL, idle_since_ms INTEGER);
CREATE TABLE claim_windows (claim_id TEXT PRIMARY KEY, resource TEXT NOT NULL, workspace_id TEXT NOT NULL,
  workspace_path TEXT NOT NULL, branch TEXT, head_commit TEXT, command TEXT,
  from_ms INTEGER NOT NULL, to_ms INTEGER);
CREATE INDEX claim_windows_device ON claim_windows (resource, from_ms);
CREATE TABLE agent_device_last (id INTEGER PRIMARY KEY CHECK (id = 1), claims_json TEXT NOT NULL,
  at_ms INTEGER NOT NULL);
ALTER TABLE seizures ADD COLUMN from_source TEXT;
CREATE TABLE device_session_forgets (id TEXT PRIMARY KEY, resource TEXT NOT NULL,
  sessions_json TEXT NOT NULL, by_workspace_path TEXT, by_pid INTEGER, reason TEXT NOT NULL,
  at_ms INTEGER NOT NULL);
";

/// P5: each project's declarations (names and purposes, from `workspace.resolve`), the
/// service-wide limit on password checks (spec §8.5; one row, Task 4), account requests (spec
/// §8.4; the fields are names only), and `heavy_entries` rebuilt so its CHECK admits `stopping`
/// (spec §11.1). SQLite cannot alter a CHECK: the table is created anew, copied, dropped and
/// renamed in this migration's transaction (its only index is `ticket`'s UNIQUE one, made with
/// the table).
const MIGRATION_V5: &str = "
CREATE TABLE project_declared (project_id TEXT PRIMARY KEY, json TEXT NOT NULL,
  updated_at_ms INTEGER NOT NULL);
CREATE TABLE password_limit (id INTEGER PRIMARY KEY CHECK (id = 1), failures INTEGER NOT NULL,
  last_failure_at_ms INTEGER);
CREATE TABLE account_requests (id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects(id),
  name TEXT NOT NULL, fields_json TEXT NOT NULL, reason TEXT NOT NULL,
  requester_json TEXT NOT NULL,
  state TEXT NOT NULL CHECK (state IN ('pending','stored','declined','withdrawn','timed_out')),
  created_at_ms INTEGER NOT NULL, answered_at_ms INTEGER);
CREATE INDEX account_requests_pending ON account_requests (state, project_id, name);
CREATE TABLE heavy_entries_v5 (id TEXT PRIMARY KEY, ticket INTEGER NOT NULL UNIQUE,
  kind TEXT NOT NULL, command TEXT NOT NULL, cwd TEXT NOT NULL, workspace_root TEXT,
  holder_json TEXT NOT NULL, child_json TEXT, group_json TEXT,
  state TEXT NOT NULL CHECK (state IN ('waiting','running','stopping')),
  enqueued_at_ms INTEGER NOT NULL, granted_at_ms INTEGER, nested_in TEXT);
INSERT INTO heavy_entries_v5 (id, ticket, kind, command, cwd, workspace_root, holder_json,
  child_json, group_json, state, enqueued_at_ms, granted_at_ms, nested_in)
  SELECT id, ticket, kind, command, cwd, workspace_root, holder_json, child_json, group_json,
  state, enqueued_at_ms, granted_at_ms, nested_in FROM heavy_entries;
DROP TABLE heavy_entries;
ALTER TABLE heavy_entries_v5 RENAME TO heavy_entries;
";

/// P5-L16: a claim history row carries its resource's stable id, so the app matches history by
/// id rather than by a display name a rename changes. Rows recorded before it read as `NULL`.
const MIGRATION_V6: &str = "
ALTER TABLE claim_history ADD COLUMN resource_id TEXT;
";

/// P8a (plan "Design / Ranges", "Design / Workspaces"): machine-wide range pools, the ports
/// ever issued or burned (never issued again), each workspace's allocations (one row per
/// declared range; the per-pool interval check runs inside each transaction), the one-time
/// imports with exactly what they created (`created_json`, compared by undo), the ids of
/// forgotten workspaces (they never come back), and a device's manufacturer. Values of block
/// pools are text (a leading `+` is kept); issued ports are integers. Only new tables and a
/// column: every existing row stays as it is.
const MIGRATION_V7: &str = "
CREATE TABLE range_pools (name TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('ports','block')), bounds_json TEXT NOT NULL, size INTEGER,
  reserved_json TEXT NOT NULL DEFAULT '[]', high_water INTEGER,
  defined_by TEXT NOT NULL CHECK (defined_by IN ('person','import')), import_id TEXT);
CREATE TABLE range_issued (pool TEXT NOT NULL, value INTEGER NOT NULL, import_id TEXT,
  PRIMARY KEY (pool, value));
CREATE TABLE range_allocations (workspace_id TEXT NOT NULL REFERENCES workspaces(id),
  range_name TEXT NOT NULL, pool TEXT NOT NULL, slots_json TEXT NOT NULL,
  generation INTEGER NOT NULL, allocated_at_ms INTEGER NOT NULL, import_id TEXT,
  PRIMARY KEY (workspace_id, range_name));
CREATE INDEX range_allocations_pool ON range_allocations (pool);
CREATE TABLE range_imports (id TEXT PRIMARY KEY, manifest_sha256 TEXT NOT NULL,
  created_json TEXT NOT NULL, at_ms INTEGER NOT NULL, undone_at_ms INTEGER);
CREATE INDEX range_imports_manifest ON range_imports (manifest_sha256);
CREATE TABLE forgotten_workspaces (id TEXT PRIMARY KEY, at_ms INTEGER NOT NULL);
ALTER TABLE devices ADD COLUMN manufacturer TEXT;
";

pub(crate) fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
    let mut version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .context("cannot read PRAGMA user_version")?;
    anyhow::ensure!(
        version <= SCHEMA_VERSION,
        "database schema version {version} is newer than schema version {SCHEMA_VERSION} \
         understood by this hostler build; upgrade hostler"
    );

    if version < 1 {
        migrate_to(conn, 1, MIGRATION_V1)?;
        version = 1;
    }
    if version < 2 {
        migrate_to(conn, 2, MIGRATION_V2)?;
        version = 2;
    }
    if version < 3 {
        migrate_to(conn, 3, MIGRATION_V3)?;
        version = 3;
    }
    // A released 0.0.2 database (v2) runs v3 above, commits, then v4 (P3b).
    if version < 4 {
        migrate_to(conn, 4, MIGRATION_V4)?;
        version = 4;
    }
    // L73: no compatibility before 1.0.0, but the framework still runs every step in order.
    if version < 5 {
        migrate_to(conn, 5, MIGRATION_V5)?;
        version = 5;
    }
    if version < 6 {
        migrate_to(conn, 6, MIGRATION_V6)?;
        version = 6;
    }
    if version < 7 {
        migrate_to(conn, 7, MIGRATION_V7)?;
    }
    Ok(())
}

fn migrate_to(conn: &mut Connection, version: i64, sql: &str) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(sql)
        .with_context(|| format!("cannot create schema version {version}"))?;
    tx.pragma_update(None, "user_version", version)
        .context("cannot record the schema version")?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use tempfile::tempdir;

    use super::*;
    use crate::contract::heavy::HistoryQuery;
    use crate::store::Store;

    /// A v2 file exactly as P2's migrations left it, with a row in every table.
    #[test]
    fn v2_database_migrates_to_v3_keeping_rows() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute(
                "INSERT INTO projects (id, common_dir, name, created_at_ms, approved_at_ms, \
                 group_uuid) VALUES ('p1', '/work/app/.git', 'app', 1, 2, 'group-1')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO heavy_history (id, ticket, kind, command, cwd, workspace_root, \
                 enqueued_at_ms, granted_at_ms, finished_at_ms, exit_code, outcome) \
                 VALUES ('h1', 1, 'gradle', './gradlew build', '/work/app', '/work/app', 1, 2, 3, \
                 0, 'ok')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO secret_requests (id, project_id, name, reason, requester_json, \
                 state, created_at_ms, answered_at_ms) VALUES ('r1', 'p1', 'API_KEY', \
                 'the tests need it', '{\"pid\":100,\"boot_id\":\"boot-1\",\"start_time\":500}', \
                 'pending', 4, NULL)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO secret_materializations (run_id, project_id, names_json, workspace, \
                 command, at_ms) VALUES ('m1', 'p1', '[\"API_KEY\"]', '/work/app', 'make test', 5)",
                [],
            )
            .unwrap();
        }

        let store = Store::open(&path).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);

        let projects = store.projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "p1");
        assert_eq!(projects[0].common_dir, "/work/app/.git");
        assert!(projects[0].approved);
        assert_eq!(projects[0].group_uuid.as_deref(), Some("group-1"));
        let identity: Option<String> = store
            .conn
            .query_row(
                "SELECT dir_identity FROM projects WHERE id = 'p1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(identity, None, "P2 rows keep an unknown identity");

        let history = store.history(&HistoryQuery::default()).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].id, "h1");
        let request = store.request("r1").unwrap().unwrap();
        assert_eq!(request.name, "API_KEY");
        assert_eq!(request.project_id, "p1");

        assert!(store.workspaces().unwrap().is_empty());
        assert!(store.claims().unwrap().is_empty());
        assert!(store.claim_requests().unwrap().is_empty());
        assert!(
            store
                .claim_history(&HistoryQuery::default())
                .unwrap()
                .is_empty()
        );
    }

    /// The tables V4 creates, all empty after a migration.
    const V4_TABLES: [&str; 8] = [
        "devices",
        "device_apps",
        "device_snapshots",
        "device_installs",
        "device_boots",
        "claim_windows",
        "agent_device_last",
        "device_session_forgets",
    ];

    fn user_version(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    }

    fn assert_v4_tables_empty(store: &Store) {
        for table in V4_TABLES {
            let rows: i64 = store
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(rows, 0, "{table}");
        }
    }

    /// A v3 file exactly as P3a's migrations left it, with a row in its claims tables.
    #[test]
    fn v3_database_migrates_to_v4_keeping_rows() {
        use crate::contract::claims::{ClaimKind, SeizedFrom};

        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.execute_batch(MIGRATION_V3).unwrap();
            conn.pragma_update(None, "user_version", 3).unwrap();
            conn.execute_batch(
                "INSERT INTO projects (id, common_dir, name, created_at_ms, approved_at_ms, \
                 group_uuid, dir_identity) VALUES ('p1', '/work/app/.git', 'app', 1, NULL, NULL, \
                 'dev:1:ino:2');
                 INSERT INTO workspaces (id, project_id, path, git_dir, created_at_ms, \
                 last_seen_ms, root_dev) VALUES ('ws-1', 'p1', '/work/app', '/work/app/.git', 1, \
                 2, 7);
                 INSERT INTO claims (id, resource, kind, parent, workspace_id, holder_json, \
                 child_json, group_json, binding_json, command, granted_at_ms, nested_in) VALUES \
                 ('c1', 'screen', 'hold', NULL, 'ws-1', NULL, NULL, NULL, NULL, NULL, 3, NULL);
                 INSERT INTO claim_history (id, resource, kind, workspace_path, command, \
                 granted_at_ms, ended_at_ms, reason, exit_code, detail) VALUES ('c0', 'screen', \
                 'lease', '/work/app', 'make test', 1, 2, 'released', 0, NULL);
                 INSERT INTO seizures (id, resource, from_workspace_path, from_kind, from_pid, \
                 by_workspace_path, by_pid, at_ms, stranded, forced) VALUES ('s1', 'screen', \
                 '/work/app', 'lease', 42, '/work/other', 77, 4, 0, 1);",
            )
            .unwrap();
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
        let workspaces = store.workspaces().unwrap();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].root_dev, Some(7));
        let claims = store.claims().unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(
            (claims[0].id.as_str(), claims[0].kind),
            ("c1", ClaimKind::Hold)
        );
        let history = store.claim_history(&HistoryQuery::default()).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].id, "c0");
        let seizures = store.seizures(&HistoryQuery::default()).unwrap();
        assert_eq!(seizures.len(), 1);
        assert_eq!(seizures[0].from_kind, SeizedFrom::Lease);
        assert_eq!(seizures[0].from_source, None, "P3a rows have no source");
        assert!(seizures[0].forced);
        assert_v4_tables_empty(&store);

        // Reopening a v4 database migrates nothing.
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
        assert_eq!(store.claims().unwrap().len(), 1);
    }

    /// The database a released 0.0.2 left (`tests/fixtures/store/README.md`): v3 commits, then
    /// v4, keeping its project, its heavy history and its settings.
    #[test]
    fn v2_database_from_0_0_2_migrates_to_v4() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/store/hostler-0.0.2.db");
        // Sanitized (P3bT1-3): no pid, boot id or home path left in its free pages either.
        let bytes = std::fs::read(&fixture).unwrap();
        for needle in [&b"boot_id"[..], b"\"pid\"", b"/Users/", b"/home/"] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle),
                "the fixture holds {:?}",
                String::from_utf8_lossy(needle)
            );
        }
        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        std::fs::copy(&fixture, &path).unwrap();
        assert_eq!(user_version(&Connection::open(&path).unwrap()), 2);

        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
        let projects = store.projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "app");
        assert_eq!(
            projects[0].common_dir,
            "/private/tmp/hostler-fixture/app/.git"
        );
        assert!(!projects[0].approved);
        let history = store.history(&HistoryQuery::default()).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].command, "echo heavy-ok");
        assert_eq!(history[0].kind, "other");
        assert_eq!(history[0].exit_code, Some(0));
        assert_eq!(
            store.setting("heavy.next_ticket").unwrap().as_deref(),
            Some("2")
        );
        assert!(store.workspaces().unwrap().is_empty());
        assert!(store.claims().unwrap().is_empty());
        assert!(store.seizures(&HistoryQuery::default()).unwrap().is_empty());
        assert_v4_tables_empty(&store);
    }

    /// One transaction per version: a v4 step that fails leaves a valid v3 database.
    #[test]
    fn a_failed_v4_step_leaves_the_v3_commit() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATION_V1).unwrap();
            conn.execute_batch(MIGRATION_V2).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            // Something V4 creates already exists: its CREATE TABLE fails.
            conn.execute_batch("CREATE TABLE devices (x TEXT);")
                .unwrap();
        }
        let err = match Store::open(&path) {
            Ok(_) => panic!("the v4 step must fail"),
            Err(err) => format!("{err:#}"),
        };
        assert!(err.contains("schema version 4"), "{err}");
        let conn = Connection::open(&path).unwrap();
        assert_eq!(user_version(&conn), 3);
        let workspaces: i64 = conn
            .query_row("SELECT count(*) FROM workspaces", [], |row| row.get(0))
            .unwrap();
        assert_eq!(workspaces, 0, "v3 committed");
        let seizure_columns: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('seizures')")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            !seizure_columns.iter().any(|c| c == "from_source"),
            "v4 rolled back"
        );
    }

    /// P5-L16: a v5 database gains `claim_history.resource_id`; a row recorded before it reads
    /// as `None` (its display name is not an id).
    #[test]
    fn v5_database_migrates_to_v6_keeping_history() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            for (v, sql) in [
                (1, MIGRATION_V1),
                (2, MIGRATION_V2),
                (3, MIGRATION_V3),
                (4, MIGRATION_V4),
                (5, MIGRATION_V5),
            ] {
                migrate_to(&mut conn, v, sql).unwrap();
            }
            conn.execute(
                "INSERT INTO claim_history (id, resource, kind, workspace_path, command, \
                 granted_at_ms, ended_at_ms, reason, exit_code, detail) VALUES ('c0', 'screen', \
                 'lease', '/work/app', 'make test', 1, 2, 'released', 0, NULL)",
                [],
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
        let history = store.claim_history(&HistoryQuery::default()).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].id, "c0");
        assert_eq!(history[0].resource, "screen");
        assert_eq!(history[0].resource_id, None, "an old row has no stable id");
    }

    /// Every table's rows, by the columns it has now: `(table, columns, rows)`.
    fn dump(conn: &Connection) -> Vec<(String, Vec<String>, Vec<Vec<rusqlite::types::Value>>)> {
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        tables
            .into_iter()
            .map(|table| {
                let columns: Vec<String> = conn
                    .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
                    .unwrap()
                    .query_map([], |row| row.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                let rows = rows_of(conn, &table, &columns);
                (table, columns, rows)
            })
            .collect()
    }

    fn rows_of(
        conn: &Connection,
        table: &str,
        columns: &[String],
    ) -> Vec<Vec<rusqlite::types::Value>> {
        let sql = format!("SELECT {} FROM {table} ORDER BY rowid", columns.join(", "));
        conn.prepare(&sql)
            .unwrap()
            .query_map([], |row| {
                (0..columns.len())
                    .map(|i| row.get::<_, rusqlite::types::Value>(i))
                    .collect()
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// P8a: a v6 database with live data (claims, devices, secrets and accounts rows, the heavy
    /// queue) migrates to v7 keeping every row of every table, column for column; the new
    /// tables exist and are empty, and `devices.manufacturer` reads `NULL` for every device.
    #[test]
    fn v6_database_with_live_data_migrates_to_v7_keeping_every_row() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        let before = {
            let mut conn = Connection::open(&path).unwrap();
            for (v, sql) in [
                (1, MIGRATION_V1),
                (2, MIGRATION_V2),
                (3, MIGRATION_V3),
                (4, MIGRATION_V4),
                (5, MIGRATION_V5),
                (6, MIGRATION_V6),
            ] {
                migrate_to(&mut conn, v, sql).unwrap();
            }
            conn.execute_batch(
                "INSERT INTO settings (key, value) VALUES ('heavy.capacity', '2');
                 INSERT INTO projects (id, common_dir, name, created_at_ms, approved_at_ms, \
                 group_uuid, dir_identity) VALUES ('p1', '/work/app/.git', 'app', 1, 2, 'g1', \
                 'dev:1:ino:2'), ('p2', '/work/lib/.git', 'lib', 1, NULL, NULL, NULL);
                 INSERT INTO workspaces (id, project_id, path, git_dir, created_at_ms, \
                 last_seen_ms, root_dev) VALUES ('ws-1', 'p1', '/work/app', '/work/app/.git', 1, \
                 2, 7), ('ws-2', 'p1', '/work/app2', '/work/app/.git/worktrees/app2', 1, 3, 7);
                 INSERT INTO claims (id, resource, kind, parent, workspace_id, holder_json, \
                 child_json, group_json, binding_json, command, granted_at_ms, nested_in) VALUES \
                 ('c1', 'device:android:SERIAL0001', 'hold', NULL, 'ws-1', \
                 '{\"pid\":42,\"boot_id\":\"b\",\"start_time\":1}', NULL, NULL, NULL, \
                 'make e2e', 3, NULL), ('c2', 'device:android:SERIAL0001', 'reservation', NULL, \
                 'ws-1', NULL, NULL, NULL, NULL, NULL, 2, NULL);
                 INSERT INTO claim_requests (id, ticket, selector_json, workspace_id, \
                 requester_json, purpose_json, created_at_ms, nested_in) VALUES ('r1', 1, \
                 '{}', 'ws-2', '{}', '{}', 4, NULL);
                 INSERT INTO claim_history (id, resource, kind, workspace_path, command, \
                 granted_at_ms, ended_at_ms, reason, exit_code, detail, resource_id) VALUES \
                 ('c0', 'screen', 'lease', '/work/app', 'make test', 1, 2, 'released', 0, NULL, \
                 'screen');
                 INSERT INTO devices (resource, platform, kind, alias, alias_by_person, model, \
                 name, os_version, note, coredevice_id, serials_json, first_seen_ms, \
                 last_seen_ms, registered_at_ms) VALUES ('device:android:SERIAL0001', 'android', \
                 'physical', 'pixel-9', 1, 'Pixel 9', NULL, '15', 'left', NULL, \
                 '[\"SERIAL0001\"]', 1, 5, 2);
                 INSERT INTO device_apps (resource, app_id, version_name, version_code, \
                 installed_json, updated_json, first_seen_ms, last_seen_ms) VALUES \
                 ('device:android:SERIAL0001', 'com.example.app', '1.0', '1', NULL, NULL, 1, 5);
                 INSERT INTO claim_windows (claim_id, resource, workspace_id, workspace_path, \
                 branch, head_commit, command, from_ms, to_ms) VALUES ('c1', \
                 'device:android:SERIAL0001', 'ws-1', '/work/app', 'main', 'abc', 'make e2e', 3, \
                 NULL);
                 INSERT INTO secret_shares (source_project, name, target_project, \
                 created_at_ms) VALUES ('p1', 'API_KEY', 'p2', 5);
                 INSERT INTO secret_requests (id, project_id, name, reason, requester_json, \
                 state, created_at_ms, answered_at_ms) VALUES ('sr1', 'p1', 'API_KEY', 'tests', \
                 '{}', 'pending', 4, NULL);
                 INSERT INTO account_requests (id, project_id, name, fields_json, reason, \
                 requester_json, state, created_at_ms, answered_at_ms) VALUES ('ar1', 'p1', \
                 'qa-user', '[\"session\"]', 'e2e', '{}', 'pending', 4, NULL);
                 INSERT INTO project_declared (project_id, json, updated_at_ms) VALUES ('p1', \
                 '{}', 4);
                 INSERT INTO password_limit (id, failures, last_failure_at_ms) VALUES (1, 2, 9);
                 INSERT INTO heavy_entries (id, ticket, kind, command, cwd, workspace_root, \
                 holder_json, state, enqueued_at_ms, nested_in) VALUES ('e1', 7, 'gradle', \
                 'make', '/work/app', NULL, '{}', 'running', 10, 'c1');",
            )
            .unwrap();
            dump(&conn)
        };
        let populated = before
            .iter()
            .filter(|(_, _, rows)| !rows.is_empty())
            .count();
        assert!(populated >= 15, "{populated} tables hold rows");

        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store.conn), 7);
        for (table, columns, rows) in &before {
            assert_eq!(&rows_of(&store.conn, table, columns), rows, "{table}");
        }
        assert_eq!(store.claims().unwrap().len(), 2);
        assert_eq!(store.workspaces().unwrap().len(), 2);
        let manufacturer: Option<String> = store
            .conn
            .query_row("SELECT manufacturer FROM devices", [], |r| r.get(0))
            .unwrap();
        assert_eq!(manufacturer, None);
        for table in [
            "range_pools",
            "range_issued",
            "range_allocations",
            "range_imports",
            "forgotten_workspaces",
        ] {
            let n: i64 = store
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table}");
        }
        // The new tables take their rows, with the keys and checks of the design.
        store
            .conn
            .execute_batch(
                "INSERT INTO range_pools (name, kind, bounds_json, size, reserved_json, \
                 high_water, defined_by, import_id) VALUES ('ports', 'ports', \
                 '{\"from\":\"12100\",\"to\":\"12999\"}', NULL, '[]', 12102, 'person', NULL);
                 INSERT INTO range_issued (pool, value, import_id) VALUES ('ports', 12100, NULL);
                 INSERT INTO range_allocations (workspace_id, range_name, pool, slots_json, \
                 generation, allocated_at_ms, import_id) VALUES ('ws-1', 'metro', 'ports', \
                 '[]', 1, 9, NULL);
                 INSERT INTO range_imports (id, manifest_sha256, created_json, at_ms, \
                 undone_at_ms) VALUES ('imp-1', 'abc', '{}', 9, NULL);
                 INSERT INTO forgotten_workspaces (id, at_ms) VALUES ('ws-0', 9);",
            )
            .unwrap();
        for duplicate in [
            "INSERT INTO range_issued (pool, value) VALUES ('ports', 12100)",
            "INSERT INTO range_allocations (workspace_id, range_name, pool, slots_json, \
             generation, allocated_at_ms) VALUES ('ws-1', 'metro', 'ports', '[]', 1, 9)",
            "INSERT INTO forgotten_workspaces (id, at_ms) VALUES ('ws-0', 10)",
            "INSERT INTO range_pools (name, kind, bounds_json, defined_by) VALUES ('x', \
             'stripes', '{}', 'person')",
            "INSERT INTO range_pools (name, kind, bounds_json, defined_by) VALUES ('y', \
             'block', '{}', 'branch')",
        ] {
            assert!(store.conn.execute(duplicate, []).is_err(), "{duplicate}");
        }

        // Reopening a v7 database migrates nothing.
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store.conn), 7);
        assert_eq!(store.claims().unwrap().len(), 2);
    }

    #[test]
    fn newer_user_version_refused() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        let err = match Store::open(&path) {
            Ok(_) => panic!("opening a newer database must fail"),
            Err(err) => format!("{err:#}"),
        };
        assert!(
            err.contains(&format!("version {}", SCHEMA_VERSION + 1))
                && err.contains(&format!("schema version {SCHEMA_VERSION}")),
            "{err}"
        );
        // Never rewritten: still newer, still not WAL.
        let conn = Connection::open(&path).unwrap();
        assert_eq!(user_version(&conn), SCHEMA_VERSION + 1);
        let mode: String = conn
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_ne!(mode, "wal");
    }

    /// P5: a v4 database with a live heavy entry migrates to v5: the entry is kept, the new
    /// tables exist and are empty, and `heavy_entries` admits `stopping` (and nothing else new).
    #[test]
    fn v4_database_migrates_to_v5_keeping_entries() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("hostler.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            for (v, sql) in [
                (1, MIGRATION_V1),
                (2, MIGRATION_V2),
                (3, MIGRATION_V3),
                (4, MIGRATION_V4),
            ] {
                migrate_to(&mut conn, v, sql).unwrap();
            }
            conn.execute(
                "INSERT INTO heavy_entries (id, ticket, kind, command, cwd, workspace_root, \
                 holder_json, state, enqueued_at_ms, nested_in) VALUES ('e1', 7, 'gradle', \
                 'make', '/w', NULL, '{\"pid\":1,\"boot_id\":\"b\",\"start_time\":2}', \
                 'running', 10, 'c0')",
                [],
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(user_version(&store.conn), SCHEMA_VERSION);
        let entries = store.entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "e1");
        assert_eq!(entries[0].ticket, 7);
        assert_eq!(
            entries[0].state,
            crate::contract::heavy::HeavyState::Running
        );
        for table in ["project_declared", "password_limit", "account_requests"] {
            let n: i64 = store
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table}");
        }
        let nested: Option<String> = store
            .conn
            .query_row(
                "SELECT nested_in FROM heavy_entries WHERE id = 'e1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(nested.as_deref(), Some("c0"));
        store
            .conn
            .execute(
                "UPDATE heavy_entries SET state = 'stopping' WHERE id = 'e1'",
                [],
            )
            .unwrap();
        assert!(
            store
                .conn
                .execute(
                    "UPDATE heavy_entries SET state = 'paused' WHERE id = 'e1'",
                    []
                )
                .is_err(),
            "the CHECK still refuses unknown states"
        );
        // `ticket` stays unique.
        assert!(
            store
                .conn
                .execute(
                    "INSERT INTO heavy_entries (id, ticket, kind, command, cwd, holder_json, \
                     state, enqueued_at_ms) VALUES ('e2', 7, 'k', 'c', '/w', '{}', 'waiting', 1)",
                    [],
                )
                .is_err()
        );
        assert!(
            store
                .conn
                .execute(
                    "INSERT INTO password_limit (id, failures) VALUES (2, 0)",
                    [],
                )
                .is_err(),
            "password_limit has one row at most"
        );
    }
}
