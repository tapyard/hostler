//! P8a H1c, the sentinel (P3-17): why typed text goes through a hold, never through `hostler
//! run`. A command run by `hostler run --heavy` is recorded, argument vector and all, in the
//! heavy history. A hold bound to its parent (`hold --while-parent`), with the text-typing
//! command spawned directly by that parent, records nothing of the command: the sentinel is
//! nowhere in `status`, the histories, the service's logs or the hold's own output.
//!
//! Unix only: the commands are `echo` and `true` as programs. Debug builds only (P8 H1a-7, as
//! `tests/devices_virtual_only.rs`): a release build ignores the fake-tool hooks, so this target
//! would start a real service that finds the real SDK or Xcode and reads real phones.
#![cfg(all(unix, debug_assertions))]

mod common;

use std::process::Command;

use common::{Home, stderr, stdout};
use hostler::contract::heavy::HistoryQuery;
use hostler::contract::wire::Request;
use serde_json::Value;

/// Every file under `dir`, read as text.
fn all_text(dir: &std::path::Path) -> String {
    let mut text = String::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return text;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            text.push_str(&all_text(&path));
        } else if let Ok(bytes) = std::fs::read(&path) {
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    text
}

#[test]
fn run_heavy_records_the_command_and_a_parent_bound_hold_records_nothing() {
    let home = Home::new();
    home.start_service();
    let repo = home.make_repo("app");
    let heavy = format!("sentinel-heavy-{}", uuid::Uuid::new_v4().simple());
    let typed = format!("sentinel-typed-{}", uuid::Uuid::new_v4().simple());

    // 1. `hostler run --heavy -- echo <sentinel>`: in the heavy history.
    let out = home
        .hostler()
        .args(["run", "--heavy", "--", "echo", &heavy])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim(), heavy);
    let history = home
        .call(Request::QueueHistory(HistoryQuery {
            since_ms: None,
            limit: 50,
        }))
        .unwrap();
    assert!(history.to_string().contains(&heavy), "{history}");

    // 2. A hold bound to this test process, then `echo <sentinel>` spawned directly by it.
    let out = home
        .hostler()
        .args(["hold", "screen", "--while-parent", "--json"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let hold_output = format!("{}{}", stdout(&out), stderr(&out));
    let envelope: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let claim_id = envelope["data"]["id"].as_str().unwrap().to_owned();
    let echoed = Command::new("echo").arg(&typed).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&echoed.stdout).trim(), typed);

    let mut seen = vec![
        ("the hold's output", hold_output),
        ("status --json", {
            let out = home
                .hostler()
                .args(["status", "--json"])
                .current_dir(&repo)
                .output()
                .unwrap();
            format!("{}{}", stdout(&out), stderr(&out))
        }),
        ("status", {
            let out = home
                .hostler()
                .arg("status")
                .current_dir(&repo)
                .output()
                .unwrap();
            format!("{}{}", stdout(&out), stderr(&out))
        }),
        (
            "the heavy history",
            home.call(Request::QueueHistory(HistoryQuery {
                since_ms: None,
                limit: 50,
            }))
            .unwrap()
            .to_string(),
        ),
        (
            "the claims snapshot",
            home.call(Request::ClaimsSnapshot).unwrap().to_string(),
        ),
    ];
    let out = home
        .hostler()
        .args(["release", &claim_id])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    seen.push((
        "the claims history",
        home.call(Request::ClaimsHistory(HistoryQuery {
            since_ms: None,
            limit: 50,
        }))
        .unwrap()
        .to_string(),
    ));
    seen.push(("the service's logs", all_text(&home.paths().log_dir)));
    for (place, text) in &seen {
        assert!(!text.contains(&typed), "{place}: {text}");
    }
    // The hold itself is recorded (it is not a blind spot), without the command.
    assert!(seen[5].1.contains(&claim_id), "{}", seen[5].1);
}
