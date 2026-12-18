//! P8a H1c-2: `hostler status --json` is byte-for-byte the overview it was before P8a's device
//! facts. A registered emulator (with a manufacturer) and a live hold on it: the whole envelope,
//! with its dynamic values (ids, times, pids, paths) replaced by fixed tokens, equals
//! `tests/fixtures/status-json-pre-p8.json`, which a pre-H1c build (p8 at 672ba22) wrote from
//! this same test. `hold device --json` still carries the new facts.
//!
//! `HOSTLER_FIXTURE_WRITE=<path>` writes the normalized envelope there instead of comparing (how
//! the fixture was made).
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
use serde_json::{Value, json};

const PHONE: &str = "SERIAL0001";
const EMULATOR: &str = "emulator-5554";

/// A USB phone and a booted emulator whose identity has the manufacturer line.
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
         "stdout": format!("{PHONE}\nPixel 9\n15\n35\n\n\n\nGoogle\n")},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell", "getprop sys.boot_completed"],
         "stdout": "1\n"},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell"],
         "stdout": "EMULATOR35X1X1X0\nsdk_gphone64_arm64\n15\n35\nPixel_9\n1\n\nGoogle\n"},
        {"tool": "emulator", "args_prefix": ["-list-avds"], "stdout": "Pixel_9\n"},
    ])
}

fn run_in(home: &Home, cwd: &Path, args: &[&str]) -> Output {
    home.hostler().args(args).current_dir(cwd).output().unwrap()
}

/// The raw output with every value that differs between runs replaced by a fixed token, byte for
/// byte otherwise (key order, spacing and all): a dynamic key's scalar value becomes
/// `"<key>"`, and each known dynamic text its token. `texts` are replaced as they are: the ids,
/// and the path scalars **as JSON encodes them** (H1c-2-8: on Windows each `\` is doubled, and
/// the whole scalar becomes the fixture's token, separators and all).
fn normalize(raw: &str, texts: &[(String, &str)]) -> String {
    let dynamic = |key: &str| {
        key.ends_with("_ms")
            || matches!(
                key,
                "pid" | "start_time" | "boot_id" | "as_of_seq" | "pgid" | "service_version"
            )
    };
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find('"') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after.find('"').expect("a closed string");
        let word = &after[..end];
        let tail = &after[end + 1..];
        out.push('"');
        out.push_str(word);
        out.push('"');
        if dynamic(word) && tail.starts_with(':') && !tail[1..].starts_with("null") {
            let value = &tail[1..];
            let stop = if let Some(quoted) = value.strip_prefix('"') {
                quoted.find('"').unwrap() + 2
            } else {
                value.find([',', '}', ']']).unwrap()
            };
            out.push_str(&format!(":\"<{word}>\""));
            rest = &value[stop..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    for (from, to) in texts {
        if !from.is_empty() {
            out = out.replace(from.as_str(), to);
        }
    }
    out
}

/// The replacements of one run: the claim and workspace ids by their tokens, and the
/// JSON-encoded workspace path and database path scalars by the fixture's.
fn path_tokens(
    workspace_path: &Value,
    database: &Value,
    claim_id: &str,
    workspace_id: &str,
) -> Vec<(String, &'static str)> {
    vec![
        (workspace_path.to_string(), "\"<home>/repos/app\""),
        (database.to_string(), "\"<home>/home/hostler.kdbx\""),
        (claim_id.to_owned(), "<claim>"),
        (workspace_id.to_owned(), "<workspace>"),
    ]
}

/// H1c-2-8: Windows paths as `status --json` writes them (each `\` doubled by JSON) become the
/// same tokens as Unix ones.
#[test]
fn the_normalizer_takes_windows_and_unix_paths_alike() {
    let windows = r#"{"database":"C:\\Users\\me\\home\\hostler.kdbx","w":{"id":"ws-9","path":"C:\\Users\\me\\repos\\app"},"granted_at_ms":12}"#;
    let unix = r#"{"database":"/tmp/x/home/hostler.kdbx","w":{"id":"ws-9","path":"/tmp/x/repos/app"},"granted_at_ms":34}"#;
    let expected = r#"{"database":"<home>/home/hostler.kdbx","w":{"id":"<workspace>","path":"<home>/repos/app"},"granted_at_ms":"<granted_at_ms>"}"#;
    for raw in [windows, unix] {
        let parsed: Value = serde_json::from_str(raw).unwrap();
        let texts = path_tokens(&parsed["w"]["path"], &parsed["database"], "c-1", "ws-9");
        assert_eq!(normalize(raw, &texts), expected, "{raw}");
    }
}

#[test]
fn status_json_keeps_its_pre_p8_bytes_and_holds_keep_the_facts() {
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
    while !run_in(&home, home.dir.path(), &["devices", "add", "Pixel_9"])
        .status
        .success()
    {
        assert!(Instant::now() < deadline, "the AVD never showed up");
        std::thread::sleep(Duration::from_millis(200));
    }
    let repo = home.make_repo("app");
    // The emulator may still be read as booting for a moment after it is registered.
    let deadline = Instant::now() + Duration::from_secs(30);
    let held = loop {
        let held = run_in(&home, &repo, &["hold", "device", "pixel_9", "--json"]);
        if held.status.success() {
            break held;
        }
        assert!(Instant::now() < deadline, "{}", stderr(&held));
        std::thread::sleep(Duration::from_millis(200));
    };
    let hold: Value = serde_json::from_str(&stdout(&held)).unwrap();
    let claim_id = hold["data"]["id"].as_str().unwrap().to_owned();
    let workspace = hold["data"]["workspace"].clone();
    let out = run_in(&home, &repo, &["status", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let raw = stdout(&out);
    serde_json::from_str::<Value>(&raw).expect("an envelope");
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    let texts = path_tokens(
        &workspace["path"],
        &parsed["data"]["secrets"]["database"],
        &claim_id,
        workspace["id"].as_str().unwrap(),
    );
    let text = normalize(&raw, &texts);
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/status-json-pre-p8.json"
    );
    if let Ok(path) = std::env::var("HOSTLER_FIXTURE_WRITE") {
        std::fs::write(path, &text).unwrap();
        return;
    }
    // The hold's own answer keeps both device facts.
    let attributes = &hold["data"]["resource"]["attributes"];
    assert_eq!(attributes["hardware_id"], "Pixel_9", "{hold}");
    assert_eq!(attributes["manufacturer"], "Google", "{hold}");
    let expected = std::fs::read_to_string(fixture).unwrap();
    assert_eq!(text, expected, "status --json changed its bytes");
    assert!(text.contains("\"<claim>\""), "the hold is in the overview");
    // The raw (unnormalized) output names neither new fact anywhere.
    assert!(!raw.contains("hardware_id"), "{raw}");
    assert!(!raw.contains("manufacturer"), "{raw}");
}
