//! P8a H1c, the merged gate for `workspace forget` (plan "Task H1c": `tests/workspace_forget.rs`):
//! a forget races an ensure and a new claim over the real handlers (H2's forget on the claims
//! engine's store connection, H1b's ensure on the ranges engine's, the claims engine's acquire),
//! and the CLI's person flow. Real binary, a test service, a scratch home.
//!
//! Debug builds only (P8 H1a-7, as `tests/devices_virtual_only.rs`): a release build ignores the
//! fake-tool hooks, so this target would start a real service that finds the real SDK or Xcode
//! and reads real phones.
#![cfg(debug_assertions)]

mod common;

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use common::{Home, stderr, stdout};
use hostler::contract::claims::{
    ClaimOutcome, ClaimRelease, ClaimRequest, Purpose, ResourceId, Selector, WorkspaceForget,
};
use hostler::contract::ranges::{RangeDecl, RangePoolSet, RangesEnsure};
use hostler::contract::wire::Request;
use hostler::contract::{ErrorCode, HostlerError};
use hostler::procs::{ProcessIdentity, SysProcessTable, current_identity};
use serde_json::{Value, json};

fn me() -> ProcessIdentity {
    current_identity(&SysProcessTable::new().unwrap()).unwrap()
}

fn metro() -> Vec<RangeDecl> {
    vec![RangeDecl {
        name: "metro".into(),
        pool: "ports".into(),
        slots: vec!["app".into(), "admin".into()],
    }]
}

fn set_ports(home: &Home) {
    home.call(Request::RangesPoolSet(RangePoolSet {
        name: "ports".into(),
        from: "12100".into(),
        to: "12999".into(),
        evict: Vec::new(),
        person: true,
    }))
    .unwrap();
}

fn ensure(home: &Home, id: &str, path: &str) -> Result<Value, HostlerError> {
    home.call(Request::RangesEnsure(RangesEnsure {
        workspace_id: id.into(),
        path: path.into(),
        declared: metro(),
    }))
}

fn forget(home: &Home, id: &str) -> Result<Value, HostlerError> {
    home.call(Request::WorkspaceForget(WorkspaceForget {
        target: id.into(),
        expect_id: id.into(),
        drop_reservations: false,
        person: false,
    }))
}

fn hold_screen(home: &Home, id: &str) -> Result<ClaimOutcome, HostlerError> {
    let request = ClaimRequest {
        id: uuid::Uuid::new_v4().to_string(),
        selector: Selector::Exact {
            resource: ResourceId::screen(),
        },
        workspace_id: id.into(),
        requester: me(),
        purpose: Purpose::Hold {
            ttl_ms: Some(60_000),
            bound_to: None,
            distinct: false,
        },
        reentrant_tokens: Vec::new(),
        no_wait: true,
    };
    home.call(Request::ClaimsAcquire(request))
        .map(|v| serde_json::from_value(v).unwrap())
}

fn release(home: &Home, claim_id: &str, id: &str) {
    home.call(Request::ClaimsRelease(ClaimRelease {
        claim_id: claim_id.into(),
        workspace_id: id.into(),
        requester: me(),
        exit_code: None,
    }))
    .unwrap();
}

fn all_allocations(home: &Home) -> Vec<Value> {
    home.call(Request::RangesList)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

/// A forget and a stream of ensures of the same gone workspace race: whichever commits first,
/// the end state has no allocation of the forgotten workspace, every ensure after the forget is
/// refused, and its ports are never issued again.
#[test]
fn forget_against_ensure_leaves_no_allocation_and_retires_the_ports() {
    let home = Home::new();
    set_ports(&home);
    for round in 0..4 {
        let repo = home.make_repo(&format!("w{round}"));
        let info = home.workspace(&repo).unwrap();
        let first = ensure(&home, &info.id, &info.path).unwrap();
        let allocation = first["allocations"][0].clone();
        let base = 12100 + 2 * round;
        assert_eq!(
            allocation["slots"],
            json!([{"slot": "app", "value": base.to_string(), "last": null},
                   {"slot": "admin", "value": (base + 1).to_string(), "last": null}])
        );
        std::fs::remove_dir_all(&repo).unwrap();
        let (ensures, forgotten) = std::thread::scope(|scope| {
            let ensures = scope.spawn(|| {
                (0..20)
                    .map(|_| ensure(&home, &info.id, &info.path))
                    .collect::<Vec<_>>()
            });
            let forgotten = scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(30 * round as u64));
                forget(&home, &info.id)
            });
            (ensures.join().unwrap(), forgotten.join().unwrap())
        });
        let forgotten = forgotten.expect("an agent forgets a gone checkout by id");
        assert_eq!(forgotten["released"], json!([allocation]), "round {round}");
        // Before the forget: the same values (a no-op); after it: refused, for good.
        let mut refused = false;
        for result in &ensures {
            match result {
                Ok(view) => {
                    assert!(!refused, "an ensure succeeded after a refusal: {view}");
                    assert_eq!(view["allocations"], json!([allocation]));
                }
                Err(e) => {
                    refused = true;
                    assert_eq!(e.code, ErrorCode::BadRequest, "{e:?}");
                }
            }
        }
        assert!(ensure(&home, &info.id, &info.path).is_err());
        assert!(
            !all_allocations(&home)
                .iter()
                .any(|a| a["workspace_id"] == json!(info.id)),
            "round {round}"
        );
    }
    // The four forgotten pairs are retired: a new workspace gets the next ports.
    let repo = home.make_repo("next");
    let info = home.workspace(&repo).unwrap();
    let view = ensure(&home, &info.id, &info.path).unwrap();
    assert_eq!(view["allocations"][0]["slots"][0]["value"], "12108");
    assert_eq!(view["allocations"][0]["slots"][1]["value"], "12109");
}

/// A forget and a new claim of the same gone workspace race: never both. A held workspace's
/// forget is refused naming the hold; once released, it is forgotten, and a claim for it is
/// refused.
#[test]
fn forget_against_a_new_claim_never_both() {
    let home = Home::new();
    home.start_service();
    for round in 0..4 {
        let repo = home.make_repo(&format!("w{round}"));
        let info = home.workspace(&repo).unwrap();
        std::fs::remove_dir_all(&repo).unwrap();
        let (claimed, forgotten) = std::thread::scope(|scope| {
            let claimed = scope.spawn(|| hold_screen(&home, &info.id));
            let forgotten = scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(20 * round as u64));
                forget(&home, &info.id)
            });
            (claimed.join().unwrap(), forgotten.join().unwrap())
        });
        let snapshot = home.snapshot();
        let live = snapshot
            .resources
            .iter()
            .flat_map(|r| r.claims.iter())
            .filter(|c| c.workspace.id == info.id)
            .count();
        match (&claimed, &forgotten) {
            (Ok(ClaimOutcome::Granted { claim }), Err(e)) => {
                assert_eq!(e.code, ErrorCode::ResourceInUse, "{e:?}");
                assert!(e.message.contains("a hold on screen"), "{}", e.message);
                assert_eq!(live, 1);
                release(&home, &claim.id, &info.id);
                forget(&home, &info.id).expect("forgotten once released");
            }
            (Err(e), Ok(_)) => {
                assert_eq!(e.code, ErrorCode::BadRequest, "{e:?}");
                assert_eq!(live, 0);
            }
            other => panic!("round {round}: {other:?}"),
        }
        // Forgotten now: a claim for it is refused.
        let e = hold_screen(&home, &info.id).expect_err("a forgotten workspace claims nothing");
        assert_eq!(e.code, ErrorCode::BadRequest, "{e:?}");
    }

    // The deterministic order: held, refused; released, forgotten.
    let repo = home.make_repo("held");
    let info = home.workspace(&repo).unwrap();
    std::fs::remove_dir_all(&repo).unwrap();
    let Ok(ClaimOutcome::Granted { claim }) = hold_screen(&home, &info.id) else {
        panic!("the screen is free");
    };
    let e = forget(&home, &info.id).expect_err("held");
    assert_eq!(e.code, ErrorCode::ResourceInUse);
    assert_eq!(e.details["live"], json!(["a hold on screen"]));
    release(&home, &claim.id, &info.id);
    let forgotten = forget(&home, &info.id).unwrap();
    assert_eq!(forgotten["workspace_id"], json!(info.id));
}

fn run_in(home: &Home, cwd: &Path, args: &[&str]) -> Output {
    home.hostler().args(args).current_dir(cwd).output().unwrap()
}

fn run_tty_in(home: &Home, cwd: &Path, args: &[&str], lines: &[&str]) -> Output {
    let tty = home
        .dir
        .path()
        .join(format!("tty-{}", uuid::Uuid::new_v4()));
    std::fs::write(&tty, lines.join("\n") + "\n").unwrap();
    home.hostler()
        .args(args)
        .current_dir(cwd)
        .env("HOSTLER_TEST_TTY", tty)
        .output()
        .unwrap()
}

fn listed(home: &Home, id: &str) -> bool {
    home.call(Request::WorkspaceList)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == json!(id))
}

/// The CLI: an agent forgets a gone checkout by id with no prompt; a present checkout needs the
/// person, who types its folder name; a path in another spelling of the same folder is sent as
/// the stored one.
#[test]
fn the_cli_forgets_gone_checkouts_for_agents_and_present_ones_for_a_person() {
    let home = Home::new();
    home.start_service();
    let cwd = home.dir.path();

    let gone = home.make_repo("gone");
    let gone_info = home.workspace(&gone).unwrap();
    std::fs::remove_dir_all(&gone).unwrap();
    let out = run_in(
        &home,
        cwd,
        &[
            "workspace",
            "forget",
            &gone_info.id,
            "--expect-id",
            &gone_info.id,
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(&format!(
            "Forgot workspace {} ({}); its id never comes back.",
            gone_info.path, gone_info.id
        )),
        "{}",
        stdout(&out)
    );
    assert!(!listed(&home, &gone_info.id));

    let present = home.make_repo("present");
    let info = home.workspace(&present).unwrap();
    // A wrong folder name: nothing is forgotten.
    let out = run_tty_in(
        &home,
        cwd,
        &["workspace", "forget", &info.path, "--expect-id", &info.id],
        &["elsewhere"],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("did not match"), "{}", stderr(&out));
    assert!(listed(&home, &info.id));
    // Another spelling of the same folder (a trailing `/.`), typed right: forgotten.
    let spelled = format!("{}{}.", info.path, std::path::MAIN_SEPARATOR);
    let out = run_tty_in(
        &home,
        cwd,
        &[
            "workspace",
            "forget",
            &spelled,
            "--expect-id",
            &info.id,
            "--json",
        ],
        &["present"],
    );
    let envelope: Value = serde_json::from_str(&stdout(&out))
        .unwrap_or_else(|e| panic!("{e}: {} {}", stdout(&out), stderr(&out)));
    assert_eq!(envelope["ok"], true, "{envelope}");
    assert_eq!(envelope["data"]["path"], json!(info.path));
    assert!(!listed(&home, &info.id));
    assert!(present.is_dir(), "forget never touches the checkout");

    // `workspace prune` names the operator's permission; a dry run changes nothing.
    let kept = home.make_repo("kept");
    let kept_info = home.workspace(&kept).unwrap();
    let pruned = home.make_repo("pruned");
    let pruned_info = home.workspace(&pruned).unwrap();
    std::fs::remove_dir_all(&pruned).unwrap();
    let out = run_in(&home, &kept, &["workspace", "prune", "--dry-run"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    // `kept` and `pruned` are separate repositories (projects): prune stays in kept's.
    assert!(
        text.contains("No gone checkout to forget in this project."),
        "{text}"
    );
    assert!(
        text.contains(
            "An agent runs `hostler workspace prune` only with the operator's explicit permission"
        ),
        "{text}"
    );
    assert!(!text.contains(&pruned_info.path), "{text}");
    assert!(listed(&home, &pruned_info.id) && listed(&home, &kept_info.id));
}

/// After H2's fix round: a path two workspaces share is refused, and the refusal tells the
/// person to forget by id.
#[test]
fn a_path_two_workspaces_share_is_forgotten_by_id_only() {
    let home = Home::new();
    home.start_service();
    let x = home.make_repo("x");
    let first = home.workspace(&x).unwrap();
    std::fs::rename(&x, home.dir.path().join("repos").join("x-moved")).unwrap();
    let x = home.make_repo("x");
    let second = home.workspace(&x).unwrap();
    assert_eq!(first.path, second.path);
    assert_ne!(first.id, second.id);
    let out = run_in(
        &home,
        home.dir.path(),
        &[
            "workspace",
            "forget",
            &second.path,
            "--expect-id",
            &second.id,
        ],
    );
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains(&format!(
            "2 workspaces are registered at {p}; name the one to forget by its id once nothing \
             is at {p} any more: hostler workspace forget <id> --expect-id <id>",
            p = second.path
        )) && stderr(&out)
            .contains("a person first runs `hostler workspace` in the moved checkout"),
        "{}",
        stderr(&out)
    );
    assert!(listed(&home, &first.id) && listed(&home, &second.id));
}

/// H1c-3: the CLI never folds case. A gone workspace's path given in another case, and another
/// (present) checkout's path in another case, with the gone one's id: both refused, nothing
/// forgotten.
#[test]
fn a_path_in_another_case_is_never_rewritten_to_a_stored_one() {
    let home = Home::new();
    home.start_service();
    let cwd = home.dir.path();
    let a = home.make_repo("app-a");
    let wa = home.workspace(&a).unwrap();
    let b = home.make_repo("app-b");
    let wb = home.workspace(&b).unwrap();
    std::fs::remove_dir_all(&b).unwrap();
    let upper = |path: &str| {
        let (parent, leaf) = path.rsplit_once(std::path::MAIN_SEPARATOR).unwrap();
        format!(
            "{parent}{}{}",
            std::path::MAIN_SEPARATOR,
            leaf.to_uppercase()
        )
    };
    for target in [upper(&wb.path), upper(&wa.path)] {
        let out = run_in(
            &home,
            cwd,
            &["workspace", "forget", &target, "--expect-id", &wb.id],
        );
        assert!(!out.status.success(), "{target}: {}", stdout(&out));
        assert!(
            stderr(&out).contains("is not the path of workspace")
                || stderr(&out).contains("is neither the workspace's absolute path nor its id"),
            "{target}: {}",
            stderr(&out)
        );
        assert!(listed(&home, &wa.id) && listed(&home, &wb.id), "{target}");
    }
    // The stored spelling (or the id) still works for the gone one.
    let out = run_in(
        &home,
        cwd,
        &["workspace", "forget", &wb.path, "--expect-id", &wb.id],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!listed(&home, &wb.id) && listed(&home, &wa.id));
}

/// H1c-7: one forget never needs the machine-wide list. The service's replies are capped (debug
/// hook) so that `workspace list` no longer fits, and single forgets still work: a gone one by
/// an agent, a present one by a person.
#[test]
fn a_forget_works_when_the_workspace_list_does_not_fit() {
    let home = Home::new();
    let out = home
        .hostler()
        .env("HOSTLER_TEST_MAX_REPLY_BYTES", "6000")
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let cwd = home.dir.path();
    let mut infos = Vec::new();
    for n in 0..24 {
        let repo = home.make_repo(&format!("checkout-with-a-rather-long-name-{n:02}"));
        infos.push((repo.clone(), home.workspace(&repo).unwrap()));
    }
    let out = run_in(&home, cwd, &["workspace", "list", "--json"]);
    assert!(
        !out.status.success(),
        "the list must not fit: {}",
        stdout(&out)
    );
    assert!(stdout(&out).contains("frame limit"), "{}", stdout(&out));

    let (gone, gone_info) = &infos[0];
    std::fs::remove_dir_all(gone).unwrap();
    let out = run_in(
        &home,
        cwd,
        &[
            "workspace",
            "forget",
            &gone_info.id,
            "--expect-id",
            &gone_info.id,
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));

    let (_, present) = &infos[1];
    let out = run_tty_in(
        &home,
        cwd,
        &[
            "workspace",
            "forget",
            &present.id,
            "--expect-id",
            &present.id,
        ],
        &["checkout-with-a-rather-long-name-01"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(&format!("Forgot workspace {}", present.path)),
        "{}",
        stdout(&out)
    );
}

/// H1c-7: the person's retry is bound to the checkout they confirmed. The checkout moves (and
/// is resolved again under the same id) while the prompt waits; the person types the old
/// folder name; the retry names the old path, which is no longer that workspace's, and is
/// refused: nothing is forgotten.
#[cfg(unix)]
#[test]
fn a_move_during_the_prompt_forgets_nothing() {
    use std::io::Write;

    let home = Home::new();
    home.start_service();
    let old = home.make_repo("old");
    let info = home.workspace(&old).unwrap();
    let fifo = home.dir.path().join("tty-fifo");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let child = home
        .hostler()
        .args(["workspace", "forget", &info.id, "--expect-id", &info.id])
        .current_dir(home.dir.path())
        .env("HOSTLER_TEST_TTY", &fifo)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Opening the FIFO waits for the CLI's prompt reader: the CLI is at its prompt.
    let (tx, rx) = std::sync::mpsc::channel();
    let path = fifo.clone();
    std::thread::spawn(move || {
        let _ = tx.send(std::fs::OpenOptions::new().write(true).open(path));
    });
    let mut answer = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the CLI never reached its prompt")
        .unwrap();
    let new = home.dir.path().join("repos").join("new");
    std::fs::rename(&old, &new).unwrap();
    let moved = home.workspace(&new).unwrap();
    assert_eq!(moved.id, info.id);
    assert_ne!(moved.path, info.path);
    writeln!(answer, "old").unwrap();
    drop(answer);
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "{}", stdout(&out));
    assert!(
        stderr(&out).contains(&format!("is not the path of workspace {}", info.id)),
        "{}",
        stderr(&out)
    );
    assert!(listed(&home, &info.id));
}

/// H1c-5: a folder name with terminal controls or a trailing space is shown and confirmed as
/// its quoted, escaped form; no raw escape reaches the output.
#[cfg(unix)]
#[test]
fn unsafe_folder_names_are_confirmed_by_their_escaped_form() {
    let home = Home::new();
    home.start_service();
    for (name, typed) in [
        ("evil\u{1b}[2Jname", r#""evil\u{1b}[2Jname""#),
        ("trail ", r#""trail ""#),
    ] {
        let repo = home.make_repo(name);
        let info = home.workspace(&repo).unwrap();
        // The raw name is not accepted as the answer.
        let out = run_tty_in(
            &home,
            home.dir.path(),
            &["workspace", "forget", &info.id, "--expect-id", &info.id],
            &[name],
        );
        assert!(!out.status.success(), "{name:?}");
        assert!(listed(&home, &info.id));
        let out = run_tty_in(
            &home,
            home.dir.path(),
            &["workspace", "forget", &info.id, "--expect-id", &info.id],
            &[typed],
        );
        assert!(out.status.success(), "{name:?}: {}", stderr(&out));
        let all = format!("{}{}", stdout(&out), stderr(&out));
        assert!(
            !all.contains('\u{1b}'),
            "a raw escape reached the output: {all:?}"
        );
        assert!(
            stderr(&out).contains(&format!("Type the checkout's folder name ({typed})")),
            "{all}"
        );
        assert!(!listed(&home, &info.id));
    }
}
