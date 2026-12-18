//! P8a H1c, the merged gate for device standing (plan "Task H1c": standing): `devices list|show`
//! from a checkout carry each device's standing for that checkout's workspace, found with
//! `workspace.lookup`; a raw call without a workspace, a checkout outside any project and a
//! copied checkout get none. Real binary, a test service and the fake device tools (no real adb,
//! emulator or xcrun; every logged call must pass the allowlist, `FakeTools`' drop check).
//!
//! The `checking` and `unknown` states need an agent-device claim end waiting for a read; they
//! are covered by `service::standing`'s unit tests on the same join.
//!
//! Debug builds only (P8 H0a-4, as `tests/devices_virtual_only.rs`): a release build ignores the
//! fake-tool hooks, so this target would start a real service that finds the real SDK or Xcode
//! and reads real phones.
#![cfg(debug_assertions)]

mod common;
#[path = "common/fake_tools.rs"]
mod fake_tools;

use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

use common::{Home, stderr, stdout};
use fake_tools::FakeTools;
use hostler::contract::claims::{
    ClaimOutcome, ClaimRequest, Purpose, ResourceId, SeizeBegin, Selector,
};
use hostler::contract::devices::DevicesSnapshot;
use hostler::contract::wire::Request;
use hostler::procs::{ProcessIdentity, SysProcessTable, current_identity};
use serde_json::{Value, json};

const PHONE: &str = "SERIAL0001";
const EMULATOR: &str = "emulator-5554";
const AVD_ID: &str = "device:android:avd:Pixel_9";

/// A USB phone and a booted emulator, each with its identity; the AVD exists.
fn android() -> Value {
    json!([
        {"tool": "adb", "args_prefix": ["version"],
         "stdout": "Android Debug Bridge version 1.0.41\nVersion 35.0.2-12147458\n"},
        {"tool": "adb", "args_prefix": ["start-server"]},
        {"tool": "adb", "args_prefix": ["devices", "-l"],
         "stdout": format!("List of devices attached\n\
            {PHONE}             device usb:1-1 product:p model:Pixel_9 device:d transport_id:1\n\
            {EMULATOR}          device product:sdk model:sdk_gphone64 device:emu64a transport_id:2\n\n")},
        {"tool": "adb", "args_prefix": ["-s", PHONE, "shell"],
         "stdout": format!("{PHONE}\nPixel 9\n15\n35\n\n\n\n")},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell", "getprop sys.boot_completed"],
         "stdout": "1\n"},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell"],
         "stdout": "EMULATOR35X1X1X0\nsdk_gphone64_arm64\n15\n35\nPixel_9\n1\n\n"},
        {"tool": "emulator", "args_prefix": ["-list-avds"], "stdout": "Pixel_9\n"},
    ])
}

fn me() -> ProcessIdentity {
    current_identity(&SysProcessTable::new().unwrap()).unwrap()
}

fn run_in(home: &Home, cwd: &Path, args: &[&str]) -> Output {
    home.hostler().args(args).current_dir(cwd).output().unwrap()
}

fn data(out: &Output) -> Value {
    assert!(out.status.success(), "{}", stderr(out));
    let envelope: Value = serde_json::from_str(&stdout(out)).unwrap();
    envelope["data"].clone()
}

/// The emulator's entry of `devices list --all --json` run in `cwd`.
fn avd_in(home: &Home, cwd: &Path) -> Value {
    let snapshot = data(&run_in(home, cwd, &["devices", "list", "--all", "--json"]));
    snapshot["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["resource"] == AVD_ID)
        .unwrap_or_else(|| panic!("no AVD: {snapshot}"))
        .clone()
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn request(workspace_id: &str, purpose: Purpose) -> ClaimRequest {
    ClaimRequest {
        id: uuid::Uuid::new_v4().to_string(),
        selector: Selector::Exact {
            resource: ResourceId(AVD_ID.into()),
        },
        workspace_id: workspace_id.into(),
        requester: me(),
        purpose,
        reentrant_tokens: Vec::new(),
        no_wait: false,
    }
}

fn hold() -> Purpose {
    Purpose::Hold {
        ttl_ms: Some(120_000),
        bound_to: None,
        distinct: false,
    }
}

fn acquire(home: &Home, r: ClaimRequest) -> ClaimOutcome {
    serde_json::from_value(home.call(Request::ClaimsAcquire(r)).unwrap()).unwrap()
}

#[test]
fn standing_follows_the_callers_workspace() {
    let mut tools = FakeTools::new();
    let home = Home::new();
    tools.adb_server(41);
    tools.script(android());
    let mut start = home.hostler();
    start.envs(tools.env());
    start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
    let out = start.args(["service", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot: DevicesSnapshot = serde_json::from_value(
            home.call(Request::DevicesList {
                all: true,
                workspace_id: None,
            })
            .unwrap(),
        )
        .unwrap();
        if snapshot.devices.iter().any(|d| d.resource.0 == AVD_ID) {
            break;
        }
        assert!(Instant::now() < deadline, "the AVD: {snapshot:#?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = run_in(&home, home.dir.path(), &["devices", "add", "Pixel_9"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let a = home.make_repo("a");
    let b = home.make_repo("b");
    let wa = home.workspace(&a).unwrap();
    let wb = home.workspace(&b).unwrap();
    let copy = home.dir.path().join("repos").join("a-copy");
    copy_dir(&a, &copy);

    // Free, for a registered workspace; every device carries a standing then.
    let free = avd_in(&home, &a);
    assert_eq!(
        free["standing"],
        json!({"state": "free", "claims": [], "reserved_by": null, "waiting": 0})
    );
    let listed = data(&run_in(&home, &a, &["devices", "list", "--all", "--json"]));
    assert!(
        listed["devices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d.get("standing").is_some()),
        "{listed}"
    );
    // No workspace: outside a checkout, in a copy, and on a raw call without one.
    for cwd in [home.dir.path(), copy.as_path()] {
        let listed = data(&run_in(&home, cwd, &["devices", "list", "--all", "--json"]));
        assert!(
            listed["devices"]
                .as_array()
                .unwrap()
                .iter()
                .all(|d| d.get("standing").is_none()),
            "{}: {listed}",
            cwd.display()
        );
    }
    let raw = home
        .call(Request::DevicesList {
            all: true,
            workspace_id: None,
        })
        .unwrap();
    assert!(!raw.to_string().contains("\"standing\""), "{raw}");

    // Held by A: mine for A (with the claim), foreign for B, nothing for the copy.
    let ClaimOutcome::Granted { claim } = acquire(&home, request(&wa.id, hold())) else {
        panic!("the AVD is free");
    };
    let mine = avd_in(&home, &a);
    assert_eq!(
        mine["standing"],
        json!({
            "state": "mine",
            "claims": [{
                "claim_id": claim.id,
                "kind": "hold",
                "workspace_id": wa.id,
                "workspace_path": wa.path,
                "holder_pid": me().pid,
                "since_ms": claim.granted_at_ms,
            }],
            "reserved_by": null,
            "waiting": 0,
        })
    );
    assert_eq!(avd_in(&home, &b)["standing"]["state"], "foreign");
    assert!(avd_in(&home, &copy).get("standing").is_none());
    let shown = data(&run_in(
        &home,
        &a,
        &["devices", "show", "pixel_9", "--json"],
    ));
    assert_eq!(shown["info"]["standing"], mine["standing"]);
    let shown = data(&run_in(
        &home,
        &copy,
        &["devices", "show", "pixel_9", "--json"],
    ));
    assert!(shown["info"].get("standing").is_none(), "{shown}");

    // B waits for it: counted.
    let ClaimOutcome::Queued { request_id, .. } = acquire(&home, request(&wb.id, hold())) else {
        panic!("held: B queues");
    };
    assert_eq!(avd_in(&home, &a)["standing"]["waiting"], 1);
    assert_eq!(avd_in(&home, &b)["standing"]["waiting"], 1);
    home.call(Request::ClaimsWithdraw {
        request_id,
        timed_out: false,
    })
    .unwrap();

    // B begins a takeover: taking over, for everyone.
    let taker = request(&wb.id, hold());
    home.call(Request::ClaimsSeizeBegin(SeizeBegin {
        resource: ResourceId(AVD_ID.into()),
        confirmation: "pixel_9".into(),
        request: taker,
    }))
    .unwrap();
    assert_eq!(avd_in(&home, &a)["standing"]["state"], "taking_over");
    assert_eq!(avd_in(&home, &b)["standing"]["state"], "taking_over");
}

#[test]
fn a_reservation_names_its_workspace() {
    let mut tools = FakeTools::new();
    let home = Home::new();
    tools.adb_server(41);
    tools.script(android());
    let mut start = home.hostler();
    start.envs(tools.env());
    start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
    let out = start.args(["service", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let a = home.make_repo("a");
    let b = home.make_repo("b");
    home.workspace(&a).unwrap();
    let wb = home.workspace(&b).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !run_in(&home, home.dir.path(), &["devices", "add", "Pixel_9"])
        .status
        .success()
    {
        assert!(Instant::now() < deadline, "the AVD never showed up");
        std::thread::sleep(Duration::from_millis(200));
    }
    let out = run_in(&home, &b, &["devices", "reserve", "pixel_9"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let reserved_by = json!({"workspace_id": wb.id, "workspace_path": wb.path});
    let theirs = avd_in(&home, &a)["standing"].clone();
    assert_eq!(theirs["state"], "foreign");
    assert_eq!(theirs["reserved_by"], reserved_by);
    assert_eq!(theirs["claims"][0]["kind"], "reservation");
    assert_eq!(theirs["claims"][0]["holder_pid"], Value::Null);
    let ours = avd_in(&home, &b)["standing"].clone();
    assert_eq!(ours["state"], "mine");
    assert_eq!(ours["reserved_by"], reserved_by);
}

/// P8a: the human device lines say when discovery is virtual-only (`HOSTLER_VIRTUAL_ONLY=1` in
/// the service's environment), in `devices list` and under `status`; otherwise they do not.
#[test]
fn the_virtual_only_line_is_said_only_when_set() {
    const LINE: &str = "virtual-only discovery: physical devices are not read";
    for flag in ["1", "0"] {
        let mut tools = FakeTools::new();
        let home = Home::new();
        tools.adb_server(41);
        tools.script(android());
        let mut start = home.hostler();
        start.envs(tools.env());
        start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
        start.env("HOSTLER_VIRTUAL_ONLY", flag);
        let out = start.args(["service", "start"]).output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        for args in [&["devices", "list"][..], &["status"][..]] {
            let out = run_in(&home, home.dir.path(), args);
            assert!(out.status.success(), "{args:?}: {}", stderr(&out));
            assert_eq!(
                stdout(&out).lines().any(|l| l == LINE),
                flag == "1",
                "{flag} {args:?}: {}",
                stdout(&out)
            );
        }
    }
}

/// P8a H1c-1: a hold released while `devices.list` does its slow part (delayed by the debug
/// hook) is not answered as still held: the standing, its claims and the list's `as_of_seq` are
/// all from after the release.
#[test]
fn a_release_during_a_delayed_list_is_the_standing_it_answers() {
    let mut tools = FakeTools::new();
    let home = Home::new();
    tools.adb_server(41);
    tools.script(android());
    let mut start = home.hostler();
    start.envs(tools.env());
    start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
    start.env("HOSTLER_TEST_DEVICES_LIST_DELAY_MS", "1500");
    let out = start.args(["service", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let a = home.make_repo("a");
    let wa = home.workspace(&a).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !run_in(&home, home.dir.path(), &["devices", "add", "Pixel_9"])
        .status
        .success()
    {
        assert!(Instant::now() < deadline, "the AVD never showed up");
        std::thread::sleep(Duration::from_millis(200));
    }
    let ClaimOutcome::Granted { claim } = acquire(&home, request(&wa.id, hold())) else {
        panic!("the AVD is free");
    };
    let list = || -> Value {
        home.call(Request::DevicesList {
            all: true,
            workspace_id: Some(wa.id.clone()),
        })
        .unwrap()
    };
    let avd = |snapshot: &Value| -> Value {
        snapshot["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["resource"] == AVD_ID)
            .unwrap()
            .clone()
    };
    let before = list();
    assert_eq!(avd(&before)["standing"]["state"], "mine");
    assert_eq!(
        avd(&before)["standing"]["claims"][0]["claim_id"],
        json!(claim.id)
    );
    let (listed, released_at) = std::thread::scope(|scope| {
        let listed = scope.spawn(list);
        std::thread::sleep(Duration::from_millis(400));
        home.call(Request::ClaimsRelease(
            hostler::contract::claims::ClaimRelease {
                claim_id: claim.id.clone(),
                workspace_id: wa.id.clone(),
                requester: me(),
                exit_code: None,
            },
        ))
        .unwrap();
        let released_at = home.snapshot().as_of_seq;
        (listed.join().unwrap(), released_at)
    });
    let standing = avd(&listed)["standing"].clone();
    assert_eq!(standing["state"], "free", "{listed}");
    assert_eq!(standing["claims"], json!([]));
    assert!(
        listed["as_of_seq"].as_u64().unwrap() >= released_at,
        "{} < {released_at}",
        listed["as_of_seq"]
    );
}

/// H1c-9: the workspace for a standing is found from the checkout's git layout, not from
/// `hostler.toml`: an invalid config still gives its holder `mine`.
#[test]
fn an_invalid_config_keeps_the_holders_standing() {
    let mut tools = FakeTools::new();
    let home = Home::new();
    tools.adb_server(41);
    tools.script(android());
    let mut start = home.hostler();
    start.envs(tools.env());
    start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
    let out = start.args(["service", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let a = home.make_repo("a");
    let wa = home.workspace(&a).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !run_in(&home, home.dir.path(), &["devices", "add", "Pixel_9"])
        .status
        .success()
    {
        assert!(Instant::now() < deadline, "the AVD never showed up");
        std::thread::sleep(Duration::from_millis(200));
    }
    let ClaimOutcome::Granted { .. } = acquire(&home, request(&wa.id, hold())) else {
        panic!("the AVD is free");
    };
    std::fs::write(a.join("hostler.toml"), "[ranges.metro\nnot toml").unwrap();
    assert_eq!(avd_in(&home, &a)["standing"]["state"], "mine");
    let shown = data(&run_in(
        &home,
        &a,
        &["devices", "show", "pixel_9", "--json"],
    ));
    assert_eq!(shown["info"]["standing"]["state"], "mine", "{shown}");
}

/// H1c-9: a `hostler.toml` nobody can read (a FIFO without a writer) never holds `devices
/// list`, `devices show` or human `status`: each finishes within a process deadline, and the
/// workspace is still identified.
#[cfg(unix)]
#[test]
fn a_blocked_config_never_holds_device_reads_or_status() {
    let mut tools = FakeTools::new();
    let home = Home::new();
    tools.adb_server(41);
    tools.script(android());
    let mut start = home.hostler();
    start.envs(tools.env());
    start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
    let out = start.args(["service", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let a = home.make_repo("a");
    let wa = home.workspace(&a).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !run_in(&home, home.dir.path(), &["devices", "add", "Pixel_9"])
        .status
        .success()
    {
        assert!(Instant::now() < deadline, "the AVD never showed up");
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        std::process::Command::new("mkfifo")
            .arg(a.join("hostler.toml"))
            .status()
            .unwrap()
            .success()
    );
    for args in [
        &["devices", "list", "--all", "--json"][..],
        &["devices", "show", "pixel_9", "--json"][..],
        &["status"][..],
    ] {
        let mut child = home
            .hostler()
            .args(args)
            .current_dir(&a)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("{args:?} is held by the blocked hostler.toml");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        let text = stdout(&out);
        if args[0] == "status" {
            assert!(
                text.contains(&format!("This workspace: {} ({})", wa.path, wa.id)),
                "{text}"
            );
        } else {
            assert!(text.contains("\"state\":\"free\""), "{args:?}: {text}");
        }
    }
}

/// H1c-2-1: a checkout whose real path is not UTF-8 (`repo-\xff`, reached through the UTF-8
/// link `alias`) is never taken for its literal-U+FFFD sibling `repo-�`, which is registered,
/// holds the AVD and has allocations. From the alias: `devices list` carries no standing,
/// human `status` names no workspace and no ranges, and `workspace forget <alias>` with the
/// sibling's id (the sibling's checkout removed, so an agent could forget it) is refused; the
/// sibling's row and allocations survive. Linux only in practice: macOS (APFS) refuses the name,
/// and the test then returns early.
#[cfg(unix)]
#[test]
fn a_lossy_path_is_never_another_checkouts() {
    use std::os::unix::ffi::OsStrExt;

    let mut tools = FakeTools::new();
    let home = Home::new();
    let repos = home.dir.path().join("repos");
    std::fs::create_dir_all(&repos).unwrap();
    let real = repos.join(std::ffi::OsStr::from_bytes(b"repo-\xff"));
    if std::fs::create_dir(&real).is_err() {
        return;
    }
    std::fs::create_dir_all(real.join(".git")).unwrap();
    std::fs::write(real.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let alias = home.dir.path().join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();

    tools.adb_server(41);
    tools.script(android());
    let mut start = home.hostler();
    start.envs(tools.env());
    start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
    let out = start.args(["service", "start"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !run_in(&home, home.dir.path(), &["devices", "add", "Pixel_9"])
        .status
        .success()
    {
        assert!(Instant::now() < deadline, "the AVD never showed up");
        std::thread::sleep(Duration::from_millis(200));
    }
    let sibling = home.make_repo("repo-\u{FFFD}");
    std::fs::write(
        sibling.join("hostler.toml"),
        "[ranges.metro]\npool = \"ports\"\nslots = [\"app\"]\n",
    )
    .unwrap();
    let ws = home.workspace(&sibling).unwrap();
    home.call(Request::RangesPoolSet(
        hostler::contract::ranges::RangePoolSet {
            name: "ports".into(),
            from: "12100".into(),
            to: "12999".into(),
            evict: Vec::new(),
            person: true,
        },
    ))
    .unwrap();
    let out = run_in(&home, &sibling, &["ranges", "ensure", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let ClaimOutcome::Granted { claim } = acquire(&home, request(&ws.id, hold())) else {
        panic!("the AVD is free");
    };

    // From the alias: no standing, no workspace line, no ranges.
    assert!(avd_in(&home, &alias).get("standing").is_none());
    assert_eq!(avd_in(&home, &sibling)["standing"]["state"], "mine");
    let out = run_in(&home, &alias, &["status"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("This workspace"), "{}", stdout(&out));
    assert!(!stdout(&out).contains("ranges:"), "{}", stdout(&out));

    // The sibling's checkout goes (an agent could now forget it by its own path or id).
    home.call(Request::ClaimsRelease(
        hostler::contract::claims::ClaimRelease {
            claim_id: claim.id,
            workspace_id: ws.id.clone(),
            requester: me(),
            exit_code: None,
        },
    ))
    .unwrap();
    std::fs::remove_dir_all(&sibling).unwrap();
    let out = run_in(
        &home,
        home.dir.path(),
        &[
            "workspace",
            "forget",
            &alias.display().to_string(),
            "--expect-id",
            &ws.id,
            "--drop-reservations",
        ],
    );
    assert!(!out.status.success(), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("is not valid UTF-8"),
        "{}",
        stderr(&out)
    );
    let rows = home.call(Request::WorkspaceList).unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == json!(ws.id))
        .expect("the sibling is still registered")
        .clone();
    assert_eq!(row["allocations"][0]["range"], "metro", "{row}");
}
