//! HR-10: `workspace.prune` keeps one deadline through its probes and commits, in a real
//! service: several checkout paths whose probes hang (the debug hook
//! `HOSTLER_TEST_PATH_PROBE_BLOCK`, like a dead network mount) and one gone checkout. The prune
//! answers within its deadline (`HOSTLER_TEST_PRUNE_DEADLINE_MS`), having forgotten the gone one
//! and left the unknown ones. Debug builds only (the hooks).
#![cfg(debug_assertions)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Home, stderr};
use hostler::contract::claims::{WorkspacePrune, WorkspacePruneOutcome};
use hostler::contract::wire::Request;

/// A linked worktree `name` of the checkout `repo`, at `place`, as git lays it out.
fn worktree(repo: &Path, name: &str, place: &Path) -> PathBuf {
    let common = fs::canonicalize(repo.join(".git")).unwrap();
    let git_dir = common.join("worktrees").join(name);
    fs::create_dir_all(&git_dir).unwrap();
    fs::create_dir_all(place).unwrap();
    let place = fs::canonicalize(place).unwrap();
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/wt\n").unwrap();
    fs::write(git_dir.join("commondir"), "../..\n").unwrap();
    fs::write(
        git_dir.join("gitdir"),
        format!("{}\n", place.join(".git").display()),
    )
    .unwrap();
    fs::write(
        place.join(".git"),
        format!("gitdir: {}\n", git_dir.display()),
    )
    .unwrap();
    place
}

#[test]
fn prune_answers_within_its_deadline_past_blocked_probes() {
    let home = Home::new();
    let out = home
        .hostler()
        .env("HOSTLER_TEST_PATH_PROBE_BLOCK", "stuck-mount")
        .env("HOSTLER_TEST_PRUNE_DEADLINE_MS", "3000")
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "service start: {}", stderr(&out));
    let repo = home.make_repo("app");
    home.workspace(&repo).unwrap();
    let mut blocked = Vec::new();
    for i in 0..4 {
        let place = home.dir.path().join(format!("stuck-mount-{i}"));
        let wt = worktree(&repo, &format!("stuck{i}"), &place);
        blocked.push(home.workspace(&wt).unwrap().id);
    }
    let gone_place = home.dir.path().join("gone");
    let gone = worktree(&repo, "gone", &gone_place);
    let gone_id = home.workspace(&gone).unwrap().id;
    fs::remove_dir_all(&gone).unwrap();

    let started = Instant::now();
    let answer = home
        .call(Request::WorkspacePrune(WorkspacePrune {
            project: hostler::project::current(&repo).unwrap().project,
            dry_run: false,
        }))
        .unwrap();
    let elapsed = started.elapsed();
    // The deadline (3 s) plus at least 2 s of slack; a probe alone may wait 10 s.
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
    let outcome: WorkspacePruneOutcome = serde_json::from_value(answer).unwrap();
    let forgotten: Vec<&str> = outcome
        .forgotten
        .iter()
        .map(|f| f.workspace_id.as_str())
        .collect();
    assert_eq!(forgotten, vec![gone_id.as_str()]);
    assert!(outcome.refused.is_empty(), "{outcome:?}");
    let listed: Vec<String> = home
        .call(Request::WorkspaceList)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap().to_owned())
        .collect();
    for id in &blocked {
        assert!(listed.contains(id), "{id} was kept");
    }
    assert!(!listed.contains(&gone_id));
}
