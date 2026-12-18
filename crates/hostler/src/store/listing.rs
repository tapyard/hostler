//! `workspace.list`'s read (P8a H1c-6): the workspace rows and their range allocations from one
//! read transaction on one connection, so a move or a forget committed meanwhile is seen either
//! wholly (after) or not at all (before), never half.

use anyhow::Context;

use super::{Store, WorkspaceRow};
use crate::contract::ranges::RangeAllocation;

impl Store {
    /// Every workspace row, with its own allocations (`[]` when it has none), as of one moment.
    pub fn workspace_list(&self) -> anyhow::Result<Vec<(WorkspaceRow, Vec<RangeAllocation>)>> {
        self.workspace_list_with(|| {})
    }

    /// `workspace_list`, running `between` after the rows are read and before the allocations
    /// are (the tests' writer barrier).
    pub(crate) fn workspace_list_with(
        &self,
        between: impl FnOnce(),
    ) -> anyhow::Result<Vec<(WorkspaceRow, Vec<RangeAllocation>)>> {
        let tx = self
            .conn
            .unchecked_transaction()
            .context("cannot begin the workspace list's read")?;
        // A deferred transaction: its snapshot is taken by this first read and kept to the end.
        let rows = self.workspaces()?;
        between();
        let mut allocations =
            super::range_allocations_in(&tx, None).map_err(|e| anyhow::anyhow!("{}", e.message))?;
        tx.commit()
            .context("cannot end the workspace list's read")?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let own = allocations
                    .extract_if(.., |a| a.workspace_id == row.id)
                    .collect();
                (row, own)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded(path: &std::path::Path) -> Store {
        let store = Store::open(path).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO projects (id, common_dir, name, created_at_ms) \
                 VALUES ('project-1', '/work/project/.git', 'project', 1)",
                [],
            )
            .unwrap();
        store
            .upsert_workspace("ws-a", "project-1", "/work/a", "/work/a/.git", 1)
            .unwrap();
        store
            .upsert_workspace("ws-b", "project-1", "/work/b", "/work/b/.git", 1)
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO range_allocations (workspace_id, range_name, pool, slots_json, \
                 generation, allocated_at_ms, import_id) VALUES ('ws-a', 'metro', 'ports', \
                 '[{\"slot\":\"app\",\"value\":\"12100\",\"last\":null}]', 1, 1, NULL)",
                [],
            )
            .unwrap();
        store
    }

    /// The writer barrier: a move of `ws-a`, then a forget of it, each committed on another
    /// connection between the two reads, is not seen; the next list sees each whole.
    #[test]
    fn rows_and_allocations_are_one_moment() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("hostler.db");
        let store = seeded(&db);
        let writer = Store::open(&db).unwrap();

        let move_a = || {
            writer
                .conn
                .execute(
                    "UPDATE workspaces SET path = '/work/a-moved' WHERE id = 'ws-a'",
                    [],
                )
                .unwrap();
        };
        let listed = store.workspace_list_with(move_a).unwrap();
        let (row, own) = listed.iter().find(|(r, _)| r.id == "ws-a").unwrap();
        assert_eq!(row.path, "/work/a");
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].workspace_path, "/work/a", "the before view, whole");
        let listed = store.workspace_list().unwrap();
        let (row, own) = listed.iter().find(|(r, _)| r.id == "ws-a").unwrap();
        assert_eq!(row.path, "/work/a-moved");
        assert_eq!(
            own[0].workspace_path, "/work/a-moved",
            "the after view, whole"
        );

        let forget_a = || {
            writer
                .conn
                .execute_batch(
                    "BEGIN IMMEDIATE; \
                     DELETE FROM range_allocations WHERE workspace_id = 'ws-a'; \
                     DELETE FROM workspaces WHERE id = 'ws-a'; \
                     COMMIT;",
                )
                .unwrap();
        };
        let listed = store.workspace_list_with(forget_a).unwrap();
        let (_, own) = listed.iter().find(|(r, _)| r.id == "ws-a").unwrap();
        assert_eq!(own.len(), 1, "a listed workspace keeps its allocation");
        let listed = store.workspace_list().unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|(r, _)| r.id.as_str())
                .collect::<Vec<_>>(),
            ["ws-b"]
        );
        assert!(listed[0].1.is_empty());
    }
}
