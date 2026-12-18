//! Workspace rows and project identity resolution (plan P3a, Task 3; L15, L19, L21).

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, params};

use super::Store;
use crate::contract::projects::ProjectDecl;
use crate::contract::ranges::RangeAllocation;
use crate::contract::secrets::ProjectInfo;

/// A checkout as the store records it; claims belong to workspaces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRow {
    pub id: String,
    pub project_id: String,
    pub path: String,
    pub git_dir: String,
    pub created_at_ms: i64,
    pub last_seen_ms: i64,
    /// The checkout root's device (`st_dev`, Unix) when it was last resolved (T5-R4).
    pub root_dev: Option<u64>,
}

/// What `resolve_project` decided (L15, L21).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectResolution {
    /// The row at the common dir, or a row re-pointed to it.
    Existing,
    /// A new, unapproved project.
    Created,
    /// A project followed its directory here; approval and group are kept.
    Repointed { from_path: String },
    /// The row at this path belonged to another repository and now waits elsewhere; this path
    /// got a new project.
    MovedAway { old_id: String },
}

const WORKSPACE_COLUMNS: &str =
    "SELECT id, project_id, path, git_dir, created_at_ms, last_seen_ms, root_dev FROM workspaces";

impl Store {
    /// Records a checkout and refreshes when it was last seen. A workspace keeps its id.
    pub fn upsert_workspace(
        &self,
        id: &str,
        project_id: &str,
        path: &str,
        git_dir: &str,
        now_ms: i64,
    ) -> anyhow::Result<()> {
        self.conn
            .execute(
                "INSERT INTO workspaces (id, project_id, path, git_dir, created_at_ms, \
                 last_seen_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?5) \
                 ON CONFLICT(id) DO UPDATE SET project_id = excluded.project_id, \
                 path = excluded.path, git_dir = excluded.git_dir, \
                 last_seen_ms = excluded.last_seen_ms",
                params![id, project_id, path, git_dir, now_ms],
            )
            .context("cannot record the workspace")?;
        Ok(())
    }

    /// The checkout root's device as of this resolve (T5-R4); `None` where there is none.
    pub fn set_workspace_root_dev(&self, id: &str, dev: Option<u64>) -> anyhow::Result<()> {
        self.conn
            .execute(
                "UPDATE workspaces SET root_dev = ?1 WHERE id = ?2",
                params![dev.map(|d| d as i64), id],
            )
            .context("cannot record the workspace's device")?;
        Ok(())
    }

    /// Deletes a workspace row nothing refers to (no claim, request or history needs it).
    pub fn remove_unused_workspace(&self, id: &str) -> anyhow::Result<bool> {
        let removed = self.conn.execute(
            "DELETE FROM workspaces WHERE id = ?1 \
             AND NOT EXISTS (SELECT 1 FROM claims WHERE workspace_id = ?1) \
             AND NOT EXISTS (SELECT 1 FROM claim_requests WHERE workspace_id = ?1)",
            [id],
        )?;
        Ok(removed > 0)
    }

    pub fn workspace(&self, id: &str) -> anyhow::Result<Option<WorkspaceRow>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{WORKSPACE_COLUMNS} WHERE id = ?1"))?;
        let mut rows = stmt.query([id])?;
        match rows.next()? {
            Some(row) => Ok(Some(workspace_from_row(row)?)),
            None => Ok(None),
        }
    }

    pub fn workspaces(&self) -> anyhow::Result<Vec<WorkspaceRow>> {
        let mut stmt = self
            .conn
            .prepare(&format!("{WORKSPACE_COLUMNS} ORDER BY path, id"))?;
        let mut rows = stmt.query([])?;
        let mut workspaces = Vec::new();
        while let Some(row) = rows.next()? {
            workspaces.push(workspace_from_row(row)?);
        }
        Ok(workspaces)
    }

    /// P5: stores `decl` as the project's declaration when it differs from the stored one, in
    /// one immediate transaction; `true` when it changed. Compared as values, not as text.
    pub fn set_declared(
        &self,
        project_id: &str,
        decl: &ProjectDecl,
        now_ms: i64,
    ) -> anyhow::Result<bool> {
        let json = serde_json::to_string(decl).context("cannot encode the declaration")?;
        let tx = self.immediate_tx()?;
        let stored: Option<String> = tx
            .query_row(
                "SELECT json FROM project_declared WHERE project_id = ?1",
                [project_id],
                |row| row.get(0),
            )
            .optional()?;
        if stored
            .as_deref()
            .and_then(|s| serde_json::from_str::<ProjectDecl>(s).ok())
            .as_ref()
            == Some(decl)
        {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO project_declared (project_id, json, updated_at_ms) VALUES (?1, ?2, ?3) \
             ON CONFLICT(project_id) DO UPDATE SET json = excluded.json, \
             updated_at_ms = excluded.updated_at_ms",
            params![project_id, json, now_ms],
        )
        .context("cannot store the declaration")?;
        tx.commit()?;
        Ok(true)
    }

    /// Every stored declaration with its time, by project id. A row that no longer decodes is
    /// skipped (logged): the next resolve from a valid `hostler.toml` writes it again.
    pub fn declarations(
        &self,
    ) -> anyhow::Result<std::collections::HashMap<String, (ProjectDecl, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT project_id, json, updated_at_ms FROM project_declared")?;
        let mut rows = stmt.query([])?;
        let mut out = std::collections::HashMap::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let json: String = row.get(1)?;
            match serde_json::from_str::<ProjectDecl>(&json) {
                Ok(decl) => {
                    out.insert(id, (decl, row.get(2)?));
                }
                Err(e) => tracing::warn!("skipping the unreadable declaration of {id}: {e}"),
            }
        }
        Ok(out)
    }

    /// Moves a project to `new_common_dir` in one transaction; false and no change when the
    /// target path already holds a project that is not fresh (approved, has a group, a
    /// workspace, a request or a share). A fresh duplicate is deleted. Approval and the KeePass
    /// group link stay with `project_id` (L15).
    pub fn repoint_project(&self, project_id: &str, new_common_dir: &str) -> anyhow::Result<bool> {
        let tx = self.immediate_tx()?;
        let Some(project) = self.project(project_id)? else {
            tx.commit()?;
            return Ok(false);
        };
        if project.common_dir == new_common_dir {
            tx.commit()?;
            return Ok(true);
        }
        if let Some(duplicate) = self.project_by_dir(new_common_dir)? {
            if !is_fresh(&self.conn, &duplicate.id)? {
                tx.commit()?;
                return Ok(false);
            }
            tx.execute("DELETE FROM projects WHERE id = ?1", [&duplicate.id])?;
        }
        // The identity of the new place is unknown here; the next resolve records it, so the
        // stale identity is cleared rather than left to move the row away again.
        tx.execute(
            "UPDATE projects SET common_dir = ?1, dir_identity = NULL WHERE id = ?2",
            params![new_common_dir, project_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// L21: records a project for `common_dir`, guarding it with the filesystem identity of that
    /// directory. A different repository at a reused path gets a new, unapproved project and the
    /// old row waits at `moved-away:<id>:<old path>`; the same directory at a new path is
    /// re-pointed, keeping approval and the KeePass group.
    ///
    /// `dir_identity_now` returns the identity of a directory now, or `None` when it cannot be
    /// read (missing or unreadable); `identity` is the identity of `common_dir`.
    pub fn resolve_project(
        &self,
        common_dir: &str,
        name: &str,
        identity: Option<&str>,
        dir_identity_now: &dyn Fn(&str) -> Option<String>,
        now_ms: i64,
    ) -> anyhow::Result<(ProjectInfo, ProjectResolution)> {
        let tx = self.immediate_tx()?;
        let mut moved_away = None;

        if let Some(row) = self.project_by_dir(common_dir)? {
            let stored = project_identity(&self.conn, &row.id)?;
            match (stored.as_deref(), identity) {
                (Some(stored_id), Some(now_id)) if !same_dir_identity(stored_id, now_id) => {
                    move_away(&self.conn, &row.id, &row.common_dir)?;
                    moved_away = Some(row.id.clone());
                }
                (stored_id, Some(now_id)) => {
                    if stored_id != Some(now_id) {
                        tx.execute(
                            "UPDATE projects SET dir_identity = ?1 WHERE id = ?2",
                            params![now_id, row.id],
                        )?;
                    }
                    let row = self
                        .project(&row.id)?
                        .context("the project just resolved is missing")?;
                    tx.commit()?;
                    return Ok((row, ProjectResolution::Existing));
                }
                // The identity is unknown: the path decides, as in P2.
                (_, None) => {
                    tx.commit()?;
                    return Ok((row, ProjectResolution::Existing));
                }
            }
        }

        if let Some(now_id) = identity {
            for id in self.project_ids_with_identity(now_id)? {
                let Some(row) = self.project(&id)? else {
                    continue;
                };
                let eligible = is_moved_away(&row.common_dir, &row.id)
                    || match dir_identity_now(&row.common_dir) {
                        None => true,
                        Some(at_path) => !same_dir_identity(now_id, &at_path),
                    };
                if eligible {
                    let from_path = row.common_dir.clone();
                    tx.execute(
                        "UPDATE projects SET common_dir = ?1, dir_identity = ?2 WHERE id = ?3",
                        params![common_dir, now_id, row.id],
                    )?;
                    let row = self
                        .project(&row.id)?
                        .context("the re-pointed project is missing")?;
                    tx.commit()?;
                    return Ok((row, ProjectResolution::Repointed { from_path }));
                }
            }
        }

        tx.execute(
            "INSERT INTO projects (id, common_dir, name, created_at_ms, approved_at_ms, \
             group_uuid, dir_identity) VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5)",
            params![
                uuid::Uuid::new_v4().to_string(),
                common_dir,
                name,
                now_ms,
                identity
            ],
        )
        .context("cannot record the project")?;
        let row = self
            .project_by_dir(common_dir)?
            .context("the project just recorded is missing")?;
        tx.commit()?;

        let resolution = match moved_away {
            Some(old_id) => ProjectResolution::MovedAway { old_id },
            None => ProjectResolution::Created,
        };
        Ok((row, resolution))
    }

    /// Whether `id` was forgotten (P8a, P-20): a forgotten id never names a workspace again.
    pub fn is_forgotten(&self, id: &str) -> anyhow::Result<bool> {
        is_forgotten(&self.conn, id)
    }

    /// The project registered at `common_dir` for `workspace.lookup`, which writes nothing: `None`
    /// when no project is there, or when the directory there is another one than the project
    /// recorded (L21: `resolve_project` would move that project away). An unknown identity, on
    /// either side, lets the path decide, as `resolve_project` does.
    pub fn project_for_lookup(
        &self,
        common_dir: &str,
        identity_now: Option<&str>,
    ) -> anyhow::Result<Option<ProjectInfo>> {
        let Some(project) = self.project_by_dir(common_dir)? else {
            return Ok(None);
        };
        let stored = project_identity(&self.conn, &project.id)?;
        Ok(match (stored.as_deref(), identity_now) {
            (Some(stored), Some(now)) if !same_dir_identity(stored, now) => None,
            _ => Some(project),
        })
    }

    /// The directory identity recorded for a project (L21), `None` when none is: a new row, or
    /// one re-pointed by a moved checkout's id and not resolved at its new place since. A
    /// destructive prune needs it (H2-2-2).
    pub fn project_dir_identity(&self, project_id: &str) -> anyhow::Result<Option<String>> {
        project_identity(&self.conn, project_id)
    }

    /// The workspaces recorded under `project_id`, by path then id (`workspace.prune`).
    pub fn workspaces_of_project(&self, project_id: &str) -> anyhow::Result<Vec<WorkspaceRow>> {
        let mut stmt = self.conn.prepare(&format!(
            "{WORKSPACE_COLUMNS} WHERE project_id = ?1 ORDER BY path, id"
        ))?;
        let mut rows = stmt.query([project_id])?;
        let mut workspaces = Vec::new();
        while let Some(row) = rows.next()? {
            workspaces.push(workspace_from_row(row)?);
        }
        Ok(workspaces)
    }

    /// `workspace.forget`'s store step (P8a, plan "Design / Workspaces"): ONE immediate
    /// transaction that, in order,
    /// 1. re-reads the row by id and checks its path, git dir and project against what the caller
    ///    read (`Changed` otherwise, or when the id was forgotten meanwhile);
    /// 2. refuses (`Live`) while the workspace has a claim or a waiting request other than the
    ///    reservations listed in `drop_reservations`;
    /// 3. moves those reservations to history (`released`, detail `workspace forgotten`);
    /// 4. releases its ranges (H1b's `store::ranges::release_workspace_ranges`: ports retired,
    ///    blocks freed), while the workspace row is still there for its read;
    /// 5. runs `final_check` with the row and the released allocations, as late as possible and
    ///    with the row still registered: the caller's last filesystem probe, its session and
    ///    freshness checks and its answer budget (H2-3, H2-8). `Some(refusal)` rolls everything
    ///    back and answers it;
    /// 6. records the id in `forgotten_workspaces` and deletes the workspace row. History rows
    ///    keep the workspace's path, so history stays.
    ///
    /// With `dry_run` it answers what it would do and changes nothing (the transaction is rolled
    /// back).
    pub fn forget_workspace(
        &self,
        c: &ForgetCommit<'_>,
        final_check: &ForgetFinalCheck<'_>,
    ) -> anyhow::Result<ForgetStored> {
        let tx = self.immediate_tx()?;
        let row = {
            let mut stmt = tx.prepare(&format!("{WORKSPACE_COLUMNS} WHERE id = ?1"))?;
            let mut rows = stmt.query([c.id])?;
            match rows.next()? {
                Some(row) => Some(workspace_from_row(row)?),
                None => None,
            }
        };
        let Some(row) = row else {
            return Ok(ForgetStored::Changed);
        };
        if row.path != c.path
            || row.git_dir != c.git_dir
            || row.project_id != c.project_id
            || is_forgotten(&tx, c.id)?
        {
            return Ok(ForgetStored::Changed);
        }

        let claims: Vec<(String, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, kind, resource FROM claims WHERE workspace_id = ?1 ORDER BY id",
            )?;
            stmt.query_map([c.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<Result<_, _>>()?
        };
        let requests: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT id FROM claim_requests WHERE workspace_id = ?1 ORDER BY id")?;
            stmt.query_map([c.id], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        let mut live: Vec<String> = claims
            .iter()
            .filter(|(id, kind, _)| {
                !(kind == "reservation" && c.drop_reservations.iter().any(|d| d == id))
            })
            .map(|(id, kind, resource)| format!("a {kind} on {resource} (claim {id})"))
            .collect();
        live.extend(
            requests
                .iter()
                .map(|id| format!("a waiting request (request {id})")),
        );
        if !live.is_empty() {
            return Ok(ForgetStored::Live(live));
        }

        let mut dropped = Vec::new();
        for (id, _, _) in &claims {
            tx.execute(
                "INSERT INTO claim_history (id, resource, kind, workspace_path, command, \
                 granted_at_ms, ended_at_ms, reason, exit_code, detail, resource_id) \
                 SELECT c.id, c.resource, c.kind, ?1, c.command, c.granted_at_ms, ?2, \
                 'released', NULL, 'workspace forgotten', c.resource FROM claims c WHERE c.id = ?3",
                params![row.path, c.now_ms, id],
            )
            .context("cannot record a dropped reservation")?;
            tx.execute("DELETE FROM claims WHERE id = ?1", [id])?;
            dropped.push(id.clone());
        }
        // H1b's ranges call, in this transaction and before the row is deleted (its read joins
        // the workspace row for the path).
        let released = super::release_workspace_ranges(&tx, &row.id)?;
        if let Some(refusal) = final_check(&row, &released)? {
            return Ok(refusal);
        }
        tx.execute(
            "INSERT INTO forgotten_workspaces (id, at_ms) VALUES (?1, ?2)",
            params![c.id, c.now_ms],
        )
        .context("cannot record the forgotten workspace")?;
        tx.execute("DELETE FROM workspaces WHERE id = ?1", [c.id])?;
        if !c.dry_run {
            tx.commit()?;
        }
        Ok(ForgetStored::Forgotten {
            row,
            dropped,
            released,
        })
    }

    fn project_ids_with_identity(&self, identity: &str) -> anyhow::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM projects WHERE dir_identity = ?1 ORDER BY created_at_ms, id",
        )?;
        let ids = stmt
            .query_map([identity], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(ids)
    }
}

/// `Store::forget_workspace`'s last check, run inside the transaction with the row and the
/// allocations it would release; `Some(refusal)` rolls the forget back.
pub type ForgetFinalCheck<'a> =
    dyn Fn(&WorkspaceRow, &[RangeAllocation]) -> anyhow::Result<Option<ForgetStored>> + 'a;

/// What `Store::forget_workspace` checks and does.
#[derive(Clone, Debug)]
pub struct ForgetCommit<'a> {
    pub id: &'a str,
    /// The row's path and git dir as the caller read them before its off-lock checks.
    pub path: &'a str,
    pub git_dir: &'a str,
    /// The project the caller selected the row under (prune's directory-identity check, H2-6).
    pub project_id: &'a str,
    /// The reservations (claim ids) the caller drops; any other claim refuses the forget.
    pub drop_reservations: &'a [String],
    pub dry_run: bool,
    pub now_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForgetStored {
    /// Done (or, with `dry_run`, what would be done).
    Forgotten {
        row: WorkspaceRow,
        /// The claim ids of the dropped reservations.
        dropped: Vec<String>,
        released: Vec<RangeAllocation>,
    },
    /// The row is gone, was forgotten, or its path, git dir or project changed since the caller
    /// read it.
    Changed,
    /// The final check: an agent's path is no longer known to be gone.
    NotGone,
    /// The final check: the answer would take more than the caller's budget (bytes).
    TooLarge(usize),
    /// The final check: the caller's deadline passed (a prune's, HR-10).
    TooLate,
    /// Claims or waiting requests the caller did not list (a last-resort text: the claims engine
    /// names its live items with their displays before it gets here), or the live items the
    /// final check found.
    Live(Vec<String>),
}

fn is_forgotten(conn: &Connection, id: &str) -> anyhow::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM forgotten_workspaces WHERE id = ?1)",
        [id],
        |row| row.get(0),
    )
    .context("cannot read the forgotten workspaces")
}

/// `Connection` behind the current transaction; reads see its uncommitted writes.
fn project_identity(conn: &Connection, id: &str) -> anyhow::Result<Option<String>> {
    conn.query_row(
        "SELECT dir_identity FROM projects WHERE id = ?1",
        [id],
        |row| row.get::<_, Option<String>>(0),
    )
    .optional()
    .context("cannot read the project identity")
    .map(Option::flatten)
}

fn move_away(conn: &Connection, id: &str, common_dir: &str) -> anyhow::Result<()> {
    let marker = format!("moved-away:{id}:{common_dir}");
    conn.execute(
        "UPDATE projects SET common_dir = ?1 WHERE id = ?2",
        params![marker, id],
    )?;
    Ok(())
}

fn is_moved_away(common_dir: &str, id: &str) -> bool {
    common_dir
        .strip_prefix("moved-away:")
        .and_then(|rest| rest.split_once(':'))
        .is_some_and(|(project, _)| project == id)
}

/// A project row no one has used: unapproved, no group, no workspaces, requests or shares.
fn is_fresh(conn: &Connection, id: &str) -> anyhow::Result<bool> {
    let fresh = conn.query_row(
        "SELECT approved_at_ms IS NULL AND group_uuid IS NULL \
         AND NOT EXISTS (SELECT 1 FROM workspaces WHERE project_id = ?1) \
         AND NOT EXISTS (SELECT 1 FROM secret_requests WHERE project_id = ?1) \
         AND NOT EXISTS (SELECT 1 FROM secret_shares WHERE source_project = ?1 \
         OR target_project = ?1) FROM projects WHERE id = ?1",
        [id],
        |row| row.get(0),
    )?;
    Ok(fresh)
}

/// `unix:<dev>:<ino>:<btime>`; the birth time is `-` on filesystems that do not record it.
fn unix_parts(identity: &str) -> Option<(&str, &str, &str)> {
    let rest = identity.strip_prefix("unix:")?;
    let mut parts = rest.split(':');
    let dev = parts.next()?;
    let ino = parts.next()?;
    let btime = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    Some((dev, ino, btime))
}

/// Device renumbering keeps a project: the same inode and birth time on another device is the
/// same directory. Without a recorded birth time (`-`, so inode reuse cannot be detected) the
/// inode number alone must not carry another project's approval across a device change (T3-2).
fn same_dir_identity(stored: &str, now: &str) -> bool {
    if stored == now {
        return true;
    }
    match (unix_parts(stored), unix_parts(now)) {
        (Some((_, ino_stored, btime_stored)), Some((_, ino_now, btime_now))) => {
            ino_stored == ino_now && btime_stored == btime_now && btime_stored != "-"
        }
        _ => false,
    }
}

fn workspace_from_row(row: &rusqlite::Row<'_>) -> anyhow::Result<WorkspaceRow> {
    Ok(WorkspaceRow {
        id: row.get(0)?,
        project_id: row.get(1)?,
        path: row.get(2)?,
        git_dir: row.get(3)?,
        created_at_ms: row.get(4)?,
        last_seen_ms: row.get(5)?,
        root_dev: row.get::<_, Option<i64>>(6)?.map(|d| d as u64),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A fake filesystem: path → identity for the paths that exist.
    #[derive(Default)]
    struct Fs(BTreeMap<String, String>);

    impl Fs {
        fn set(&mut self, path: &str, identity: &str) {
            self.0.insert(path.into(), identity.into());
        }

        fn identity(&self, path: &str) -> Option<String> {
            self.0.get(path).cloned()
        }
    }

    fn resolve(
        store: &Store,
        fs: &Fs,
        common_dir: &str,
        now: i64,
    ) -> (ProjectInfo, ProjectResolution) {
        let identity = fs.identity(common_dir);
        store
            .resolve_project(
                common_dir,
                "app",
                identity.as_deref(),
                &|path| fs.identity(path),
                now,
            )
            .unwrap()
    }

    fn identity_at(store: &Store, id: &str) -> Option<String> {
        project_identity(&store.conn, id).unwrap()
    }

    #[test]
    fn reused_path_with_another_repo_is_a_new_project() {
        let store = Store::open_in_memory().unwrap();
        let mut fs = Fs::default();
        fs.set("/work/x/.git", "unix:1:10:100");

        let (old, resolution) = resolve(&store, &fs, "/work/x/.git", 1);
        assert_eq!(resolution, ProjectResolution::Created);
        store.approve_project(&old.id, 2).unwrap();
        store.set_project_group(&old.id, Some("group-1")).unwrap();

        // mv x y; git clone other x
        fs.set("/work/y/.git", "unix:1:10:100");
        fs.set("/work/x/.git", "unix:1:11:200");

        let (new_at_x, resolution) = resolve(&store, &fs, "/work/x/.git", 3);
        assert_eq!(
            resolution,
            ProjectResolution::MovedAway {
                old_id: old.id.clone()
            }
        );
        assert_ne!(new_at_x.id, old.id);
        assert!(!new_at_x.approved);
        assert_eq!(new_at_x.common_dir, "/work/x/.git");

        let (moved, resolution) = resolve(&store, &fs, "/work/y/.git", 4);
        assert_eq!(
            resolution,
            ProjectResolution::Repointed {
                from_path: format!("moved-away:{}:/work/x/.git", old.id)
            }
        );
        assert_eq!(moved.id, old.id);
        assert!(moved.approved);
        assert_eq!(moved.group_uuid.as_deref(), Some("group-1"));
        assert_eq!(moved.common_dir, "/work/y/.git");
        assert_eq!(store.projects().unwrap().len(), 2);
    }

    #[test]
    fn reused_path_resolved_after_the_move_repoints_before_creating() {
        let store = Store::open_in_memory().unwrap();
        let mut fs = Fs::default();
        fs.set("/work/x/.git", "unix:1:10:100");
        let (old, _) = resolve(&store, &fs, "/work/x/.git", 1);
        store.approve_project(&old.id, 2).unwrap();
        store.set_project_group(&old.id, Some("group-1")).unwrap();

        fs.set("/work/y/.git", "unix:1:10:100");
        fs.set("/work/x/.git", "unix:1:11:200");

        // The moved directory resolves first: the old project follows the identity.
        let (moved, resolution) = resolve(&store, &fs, "/work/y/.git", 3);
        assert_eq!(
            resolution,
            ProjectResolution::Repointed {
                from_path: "/work/x/.git".into()
            }
        );
        assert_eq!(moved.id, old.id);
        assert!(moved.approved);

        let (new_at_x, resolution) = resolve(&store, &fs, "/work/x/.git", 4);
        assert_eq!(resolution, ProjectResolution::Created);
        assert_ne!(new_at_x.id, old.id);
        assert!(!new_at_x.approved);
        assert_eq!(
            identity_at(&store, &new_at_x.id).as_deref(),
            Some("unix:1:11:200")
        );
    }

    #[test]
    fn missing_identity_is_filled_at_the_next_resolve() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/x/.git", "app", 1).unwrap();
        assert_eq!(identity_at(&store, &project.id), None);

        let mut fs = Fs::default();
        fs.set("/work/x/.git", "unix:1:10:100");
        let (row, resolution) = resolve(&store, &fs, "/work/x/.git", 2);
        assert_eq!(resolution, ProjectResolution::Existing);
        assert_eq!(row.id, project.id);
        assert_eq!(
            identity_at(&store, &project.id).as_deref(),
            Some("unix:1:10:100")
        );
    }

    #[test]
    fn device_renumbering_keeps_the_project() {
        let store = Store::open_in_memory().unwrap();
        let mut fs = Fs::default();
        fs.set("/work/x/.git", "unix:10:20:30");
        let (project, _) = resolve(&store, &fs, "/work/x/.git", 1);

        fs.set("/work/x/.git", "unix:99:20:30");
        let (same, resolution) = resolve(&store, &fs, "/work/x/.git", 2);
        assert_eq!(resolution, ProjectResolution::Existing);
        assert_eq!(same.id, project.id);
        assert_eq!(
            identity_at(&store, &project.id).as_deref(),
            Some("unix:99:20:30"),
            "the recorded device number follows the renumbering"
        );

        // Same inode number, another birth time: a different directory.
        fs.set("/work/x/.git", "unix:99:20:31");
        let (other, resolution) = resolve(&store, &fs, "/work/x/.git", 3);
        assert_eq!(
            resolution,
            ProjectResolution::MovedAway {
                old_id: project.id.clone()
            }
        );
        assert_ne!(other.id, project.id);
    }

    #[test]
    fn device_renumbering_without_a_birth_time_is_a_different_directory() {
        let store = Store::open_in_memory().unwrap();
        let mut fs = Fs::default();
        fs.set("/work/x/.git", "unix:10:20:-");
        let (project, _) = resolve(&store, &fs, "/work/x/.git", 1);
        store.approve_project(&project.id, 2).unwrap();
        store
            .set_project_group(&project.id, Some("group-1"))
            .unwrap();

        // Same inode number, no birth time anywhere: another device at this path must not
        // inherit the old project's approval (T3-2).
        fs.set("/work/x/.git", "unix:99:20:-");
        let (other, resolution) = resolve(&store, &fs, "/work/x/.git", 3);
        assert_eq!(
            resolution,
            ProjectResolution::MovedAway {
                old_id: project.id.clone()
            }
        );
        assert_ne!(other.id, project.id);
        assert!(!other.approved);
        assert_eq!(other.group_uuid, None);
    }

    #[test]
    fn identity_unknown_falls_back_to_the_path() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/x/.git", "app", 1).unwrap();
        let fs = Fs::default();

        let (row, resolution) = resolve(&store, &fs, "/work/x/.git", 2);
        assert_eq!(resolution, ProjectResolution::Existing);
        assert_eq!(row.id, project.id);
        assert_eq!(identity_at(&store, &project.id), None);

        let (created, resolution) = resolve(&store, &fs, "/work/y/.git", 3);
        assert_eq!(resolution, ProjectResolution::Created);
        assert!(!created.approved);
        assert_eq!(identity_at(&store, &created.id), None);
    }

    #[test]
    fn repoint_project_keeps_approval_and_group() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/x/.git", "app", 1).unwrap();
        store.approve_project(&project.id, 2).unwrap();
        store
            .set_project_group(&project.id, Some("group-1"))
            .unwrap();

        assert!(store.repoint_project(&project.id, "/work/y/.git").unwrap());
        let moved = store.project(&project.id).unwrap().unwrap();
        assert_eq!(moved.common_dir, "/work/y/.git");
        assert!(moved.approved);
        assert_eq!(moved.group_uuid.as_deref(), Some("group-1"));
        assert_eq!(moved.created_at_ms, 1);
        assert_eq!(identity_at(&store, &project.id), None);
        assert_eq!(store.project_by_dir("/work/x/.git").unwrap(), None);
        assert!(!store.repoint_project("missing", "/work/z/.git").unwrap());
    }

    #[test]
    fn repoint_project_deletes_a_fresh_duplicate() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/x/.git", "app", 1).unwrap();
        let duplicate = store.upsert_project("/work/y/.git", "app", 2).unwrap();
        assert!(!duplicate.approved);

        assert!(store.repoint_project(&project.id, "/work/y/.git").unwrap());
        assert_eq!(
            store.project(&project.id).unwrap().unwrap().common_dir,
            "/work/y/.git"
        );
        assert_eq!(store.project(&duplicate.id).unwrap(), None);
        assert_eq!(store.projects().unwrap().len(), 1);
    }

    #[test]
    fn repoint_project_refuses_a_used_duplicate() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/x/.git", "app", 1).unwrap();
        let duplicate = store.upsert_project("/work/y/.git", "other", 2).unwrap();
        store.approve_project(&duplicate.id, 3).unwrap();

        assert!(!store.repoint_project(&project.id, "/work/y/.git").unwrap());
        assert_eq!(
            store.project(&project.id).unwrap().unwrap().common_dir,
            "/work/x/.git"
        );
        assert_eq!(
            store.project(&duplicate.id).unwrap().unwrap().common_dir,
            "/work/y/.git"
        );
    }

    #[test]
    fn repoint_project_target_already_its_own_path_changes_nothing() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/x/.git", "app", 1).unwrap();
        assert!(store.repoint_project(&project.id, "/work/x/.git").unwrap());
        assert_eq!(store.projects().unwrap(), vec![project]);
    }

    #[test]
    fn workspace_upsert_keeps_created_time() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/app/.git", "app", 1).unwrap();
        store
            .upsert_workspace("w1", &project.id, "/work/app", "/work/app/.git", 10)
            .unwrap();
        let row = store.workspace("w1").unwrap().unwrap();
        assert_eq!(
            row,
            WorkspaceRow {
                id: "w1".into(),
                project_id: project.id.clone(),
                path: "/work/app".into(),
                git_dir: "/work/app/.git".into(),
                created_at_ms: 10,
                last_seen_ms: 10,
                root_dev: None,
            }
        );

        store
            .upsert_workspace("w1", &project.id, "/work/moved", "/work/moved/.git", 20)
            .unwrap();
        let row = store.workspace("w1").unwrap().unwrap();
        assert_eq!(row.created_at_ms, 10);
        assert_eq!(row.last_seen_ms, 20);
        assert_eq!(row.path, "/work/moved");
        assert_eq!(store.workspaces().unwrap().len(), 1);
        assert_eq!(store.workspace("missing").unwrap(), None);
    }

    /// P5: a declaration is stored once per change, compared as a value, and read back.
    #[test]
    fn declared_is_stored_when_it_changes() {
        let store = Store::open_in_memory().unwrap();
        let project = store.upsert_project("/work/x/.git", "app", 1).unwrap();
        let decl = crate::contract::projects::fixtures::decl();
        assert!(store.declarations().unwrap().is_empty());
        assert!(store.set_declared(&project.id, &decl, 10).unwrap());
        assert!(!store.set_declared(&project.id, &decl, 20).unwrap());
        assert_eq!(
            store.declarations().unwrap()[&project.id],
            (decl.clone(), 10)
        );
        let mut changed = decl;
        changed.apps.ios.clear();
        assert!(store.set_declared(&project.id, &changed, 30).unwrap());
        assert_eq!(store.declarations().unwrap()[&project.id], (changed, 30));
    }
}
