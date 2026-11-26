//! P6 F-7 (P6-L19): every client call that identifies a workspace registers a new worktree under
//! its project, the way `hostler workspace` does: a heavy-only run, a claim run and a hold.
//! Before, a worktree that only ran heavy builds was missing from the app's Projects list.
//!
//! The worktrees are laid out as git lays them out (`.git/worktrees/<name>/{HEAD,commondir,
//! gitdir}` and a gitfile), so no `git` binary is needed.

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use common::{BIN, Home, stderr};
use hostler::contract::projects::ProjectsSnapshot;
use hostler::contract::wire::Request;

fn canonical(path: &Path) -> String {
    hostler::project::display_path(&std::fs::canonicalize(path).unwrap())
}

/// A linked worktree `<name>` of the checkout `main`.
fn worktree(home: &Home, main: &Path, name: &str) -> PathBuf {
    let entry = main.join(".git/worktrees").join(name);
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("HEAD"), format!("ref: refs/heads/{name}\n")).unwrap();
    std::fs::write(entry.join("commondir"), "../..\n").unwrap();
    let wt = home.dir.path().join("repos").join(name);
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", entry.display())).unwrap();
    std::fs::write(
        entry.join("gitdir"),
        format!("{}\n", wt.join(".git").display()),
    )
    .unwrap();
    std::fs::write(
        wt.join("hostler.toml"),
        "[heavy]\ncommands = [\"./gradlew\"]\n",
    )
    .unwrap();
    wt
}

/// The workspace paths `projects.snapshot` lists under the project of `main` — what the app's
/// Projects list shows.
fn workspaces_of(home: &Home, main: &Path) -> Vec<String> {
    let snapshot: ProjectsSnapshot =
        serde_json::from_value(home.call(Request::ProjectsSnapshot).unwrap()).unwrap();
    let common = canonical(&main.join(".git"));
    let mut paths: Vec<String> = snapshot
        .projects
        .iter()
        .filter(|view| view.info.common_dir == common)
        .flat_map(|view| view.workspaces.iter().map(|ws| ws.path.clone()))
        .collect();
    paths.sort();
    paths
}

fn run_in(home: &Home, dir: &Path, args: &[&str]) -> Output {
    home.hostler().args(args).current_dir(dir).output().unwrap()
}

#[test]
fn a_heavy_run_registers_its_worktree_under_its_project() {
    let home = Home::new();
    home.start_service();
    let main = home.make_repo("app");
    home.workspace(&main)
        .expect("the main checkout's workspace");
    let wt = worktree(&home, &main, "app-wt");
    assert_eq!(workspaces_of(&home, &main), [canonical(&main)]);

    let out = run_in(
        &home,
        &wt,
        &["run", "--heavy=gradle", "--", BIN, "--version"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let mut want = vec![canonical(&main), canonical(&wt)];
    want.sort();
    assert_eq!(workspaces_of(&home, &main), want);
    // Registered as `hostler workspace` registers it: its id file is written, and
    // `hostler workspace` then finds the same workspace, already known.
    let id_file = main.join(".git/worktrees/app-wt/hostler-workspace");
    assert!(id_file.is_file(), "no id file at {}", id_file.display());
    let out = run_in(&home, &wt, &["workspace", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["data"]["outcome"], "known", "{json}");
    assert_eq!(json["data"]["path"], canonical(&wt));
    // A second heavy run changes nothing.
    let out = run_in(&home, &wt, &["run", "--heavy", "--", BIN, "--version"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(workspaces_of(&home, &main), want);
}

#[test]
fn a_claim_run_and_a_hold_register_their_worktree_too() {
    let home = Home::new();
    home.start_service();
    let main = home.make_repo("app");
    home.workspace(&main)
        .expect("the main checkout's workspace");
    let claimed = worktree(&home, &main, "app-claim");
    let held = worktree(&home, &main, "app-hold");

    let out = run_in(
        &home,
        &claimed,
        &["run", "--screen", "--", BIN, "--version"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let out = run_in(&home, &held, &["hold", "screen", "--ttl", "1"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let mut want = vec![canonical(&main), canonical(&claimed), canonical(&held)];
    want.sort();
    assert_eq!(workspaces_of(&home, &main), want);
}

#[test]
fn a_heavy_run_outside_a_checkout_still_runs_and_registers_nothing() {
    let home = Home::new();
    home.start_service();
    let plain = home.dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let out = run_in(&home, &plain, &["run", "--heavy", "--", BIN, "--version"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let workspaces = home.call(Request::WorkspaceList).unwrap();
    assert_eq!(workspaces, serde_json::json!([]));
    // And a checkout with an invalid hostler.toml: the run still runs, nothing is registered.
    let broken = home.make_repo("broken");
    std::fs::write(broken.join("hostler.toml"), "[secrets.lower]\n").unwrap();
    let out = run_in(&home, &broken, &["run", "--heavy", "--", BIN, "--version"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        home.call(Request::WorkspaceList).unwrap(),
        serde_json::json!([])
    );
}
