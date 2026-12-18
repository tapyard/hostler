//! P8a H1c, the merged gate for ranges (plan "Task H1c": `tests/ranges.rs`): the CLI and the
//! real handlers on H1b's engine and H2's workspaces, against the real binary and a test
//! service in a scratch home. Person prompts read `HOSTLER_TEST_TTY`; without it stdin is null
//! and there is no terminal.
//!
//! Debug builds only (P8 H1a-7, as `tests/devices_virtual_only.rs`): a release build ignores the
//! fake-tool hooks, so this target would start a real service that finds the real SDK or Xcode
//! and reads real phones.
#![cfg(debug_assertions)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use common::{Home, stderr, stdout};
use hostler::contract::wire::Request;
use serde_json::{Value, json};

const METRO: &str = "[ranges.metro]\npool = \"ports\"\nslots = [\"app\", \"admin\"]\n";
const PHONES: &str = "[ranges.phones]\npool = \"phones\"\nslots = [\"block\"]\n";
const PERSON: &str = "A person runs this; an agent asks the operator.";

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

/// The `--json` envelope's data; the command must succeed.
fn data(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        stdout(out),
        stderr(out)
    );
    let envelope: Value = serde_json::from_str(&stdout(out))
        .unwrap_or_else(|e| panic!("not an envelope ({e}): {}", stdout(out)));
    assert_eq!(envelope["ok"], true, "{envelope}");
    envelope["data"].clone()
}

/// A checkout with `hostler.toml` holding `toml`.
fn repo(home: &Home, name: &str, toml: &str) -> PathBuf {
    let repo = home.make_repo(name);
    std::fs::write(repo.join("hostler.toml"), toml).unwrap();
    repo
}

/// Copies a checkout (its `.git` and id file included), as `cp -R` would.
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

/// The person sets the ports pool through the CLI.
fn set_ports(home: &Home, bounds: &str) {
    let out = run_tty_in(
        home,
        home.dir.path(),
        &["ranges", "pool", "set", "ports", bounds, "--json"],
        &["ports"],
    );
    let outcome = data(&out);
    assert_eq!(outcome["pool"]["definition"]["name"], "ports");
}

/// The values of `range` in a view or a list of allocations.
fn values(allocations: &Value, range: &str) -> Vec<String> {
    allocations
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["range"] == range)
        .unwrap_or_else(|| panic!("no {range} in {allocations}"))["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["value"].as_str().unwrap().to_owned())
        .collect()
}

fn workspace_rows(home: &Home) -> Vec<Value> {
    let rows = home.call(Request::WorkspaceList).unwrap();
    rows.as_array().unwrap().clone()
}

#[test]
fn two_workspaces_get_disjoint_consecutive_ports_and_a_retry_changes_nothing() {
    let home = Home::new();
    set_ports(&home, "12100-12999");
    let a = repo(&home, "a", METRO);
    let b = repo(&home, "b", METRO);
    let view_a = data(&run_in(&home, &a, &["ranges", "ensure", "--json"]));
    let view_b = data(&run_in(&home, &b, &["ranges", "ensure", "--json"]));
    assert_eq!(values(&view_a["allocations"], "metro"), ["12100", "12101"]);
    assert_eq!(values(&view_b["allocations"], "metro"), ["12102", "12103"]);
    assert_eq!(view_a["missing"], json!([]));
    assert_eq!(view_a["allocations"][0]["generation"], 1);
    // An identical retry is a no-op: the same values and generation.
    let again = data(&run_in(&home, &a, &["ranges", "ensure", "--json"]));
    assert_eq!(again["allocations"], view_a["allocations"]);
    // `hostler ranges` reads the same; `ranges list` has both, with their workspaces.
    let read = data(&run_in(&home, &a, &["ranges", "--json"]));
    assert_eq!(read["allocations"], view_a["allocations"]);
    let all = data(&run_in(&home, &a, &["ranges", "list", "--json"]));
    assert_eq!(all.as_array().unwrap().len(), 2);
    // `workspace list --json` keeps the allocations (review h1a-r2: the CLI's decoder).
    let rows = data(&run_in(&home, &a, &["workspace", "list", "--json"]));
    let row_a = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == view_a["workspace_id"])
        .unwrap()
        .clone();
    assert_eq!(row_a["allocations"], view_a["allocations"]);
    // The human view.
    let out = run_in(&home, &a, &["ranges"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("metro (ports, generation 1): app=12100 admin=12101"),
        "{}",
        stdout(&out)
    );
    assert!(
        stdout(&out).contains("  ports: ports 12100–12999; next from 12104"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn two_projects_share_a_block_pool() {
    let home = Home::new();
    let out = run_tty_in(
        &home,
        home.dir.path(),
        &[
            "ranges",
            "pool",
            "define",
            "phones",
            "--kind",
            "block",
            "--from",
            "+15550000000",
            "--to",
            "+15550009999",
            "--size",
            "100",
            "--reserved",
            "+15550009900..+15550009999",
            "--json",
        ],
        &["phones"],
    );
    let outcome = data(&out);
    assert_eq!(outcome["pool"]["definition"]["kind"], "block");
    assert_eq!(outcome["pool"]["defined_by"], "person");
    // Two separate repositories: two projects.
    let one = repo(&home, "one", PHONES);
    let two = repo(&home, "two", PHONES);
    let first = data(&run_in(&home, &one, &["ranges", "ensure", "--json"]));
    let second = data(&run_in(&home, &two, &["ranges", "ensure", "--json"]));
    let block = |view: &Value| view["allocations"][0]["slots"][0].clone();
    assert_eq!(
        block(&first),
        json!({"slot": "block", "value": "+15550000000", "last": "+15550000099"})
    );
    assert_eq!(
        block(&second),
        json!({"slot": "block", "value": "+15550000100", "last": "+15550000199"})
    );
    let projects: Vec<String> = workspace_rows(&home)
        .iter()
        .map(|r| r["project_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(projects.len(), 2);
    assert_ne!(projects[0], projects[1]);
}

#[test]
fn a_copy_gets_new_values_a_move_keeps_them_and_reads_register_nothing() {
    let home = Home::new();
    set_ports(&home, "12100-12999");
    let a = repo(&home, "a", METRO);
    let original = data(&run_in(&home, &a, &["ranges", "ensure", "--json"]));
    let id_a = original["workspace_id"].as_str().unwrap().to_owned();

    // A copy: lookup gives null, and a read registers nothing.
    let copy = home.dir.path().join("repos").join("a-copy");
    copy_dir(&a, &copy);
    let id_file = copy.join(".git").join("hostler-workspace");
    let id_bytes = std::fs::read(&id_file).unwrap();
    let rows_before = workspace_rows(&home);
    let read = data(&run_in(&home, &copy, &["ranges", "--json"]));
    assert_eq!(read["workspace_id"], Value::Null);
    assert_eq!(read["allocations"], json!([]));
    assert_eq!(read["missing"][0]["name"], "metro");
    let lookup = data(&run_in(&home, &copy, &["workspace", "--lookup", "--json"]));
    assert_eq!(lookup, json!({"workspace": null}));
    let out = run_in(&home, &copy, &["ranges"]);
    assert!(
        stdout(&out).contains("This checkout is not a registered workspace"),
        "{}",
        stdout(&out)
    );
    assert_eq!(
        workspace_rows(&home),
        rows_before,
        "a read registered nothing"
    );
    assert_eq!(
        std::fs::read(&id_file).unwrap(),
        id_bytes,
        "no id file write"
    );
    // An unregistered checkout: the same.
    let fresh = repo(&home, "fresh", METRO);
    let read = data(&run_in(&home, &fresh, &["ranges", "--json"]));
    assert_eq!(read["workspace_id"], Value::Null);
    assert!(!fresh.join(".git").join("hostler-workspace").exists());
    assert_eq!(workspace_rows(&home), rows_before);

    // The copy's own ensure registers it under a new id with new values.
    let copied = data(&run_in(&home, &copy, &["ranges", "ensure", "--json"]));
    assert_ne!(copied["workspace_id"], json!(id_a));
    assert_eq!(values(&copied["allocations"], "metro"), ["12102", "12103"]);

    // A move keeps the id and the values.
    let moved = home.dir.path().join("repos").join("a-moved");
    std::fs::rename(&a, &moved).unwrap();
    let after = data(&run_in(&home, &moved, &["ranges", "ensure", "--json"]));
    assert_eq!(after["workspace_id"], json!(id_a));
    assert_eq!(after["allocations"], {
        let mut allocations = original["allocations"].clone();
        allocations[0]["workspace_path"] = after["allocations"][0]["workspace_path"].clone();
        allocations
    });
    assert_eq!(values(&after["allocations"], "metro"), ["12100", "12101"]);
}

#[test]
fn person_only_commands_refuse_without_a_terminal_and_change_nothing() {
    let home = Home::new();
    set_ports(&home, "12100-12999");
    let a = repo(&home, "a", METRO);
    let view = data(&run_in(&home, &a, &["ranges", "ensure", "--json"]));
    let id = view["workspace_id"].as_str().unwrap().to_owned();
    let manifest = home.dir.path().join("manifest.json");
    std::fs::write(&manifest, r#"{"pools":[],"burn":[],"bindings":[]}"#).unwrap();
    let manifest = manifest.display().to_string();
    let path = hostler::project::display_path(&std::fs::canonicalize(&a).unwrap());
    let pools_before = data(&run_in(&home, &a, &["ranges", "--json"]))["pools"].clone();
    for args in [
        vec!["ranges", "pool", "set", "ports", "12100-13999"],
        vec![
            "ranges", "pool", "define", "phones", "--kind", "block", "--from", "100", "--to",
            "199", "--size", "10",
        ],
        vec!["ranges", "import", &manifest],
        vec!["ranges", "import", "--undo", "imp-1"],
        vec!["workspace", "forget", &path, "--expect-id", &id],
    ] {
        let out = run_in(&home, &a, &args);
        assert!(!out.status.success(), "{args:?}: {}", stdout(&out));
        assert!(stderr(&out).contains(PERSON), "{args:?}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("needs a person at a terminal"),
            "{args:?}: {}",
            stderr(&out)
        );
        let mut json_args = args.clone();
        json_args.push("--json");
        let out = run_in(&home, &a, &json_args);
        let envelope: Value = serde_json::from_str(&stdout(&out)).unwrap();
        assert_eq!(envelope["ok"], false);
        assert_eq!(envelope["error"]["code"], "not_interactive", "{args:?}");
    }
    let after = data(&run_in(&home, &a, &["ranges", "--json"]));
    assert_eq!(after["pools"], pools_before);
    assert_eq!(after["allocations"], view["allocations"]);
    assert!(workspace_rows(&home).iter().any(|r| r["id"] == json!(id)));

    // A wrong answer at the terminal changes nothing either.
    let out = run_tty_in(
        &home,
        &a,
        &["ranges", "pool", "set", "ports", "12100-13999"],
        &["not-ports"],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("did not match"), "{}", stderr(&out));
    assert_eq!(
        data(&run_in(&home, &a, &["ranges", "--json"]))["pools"],
        pools_before
    );
    // Help says who runs them, and reassign names the operator's permission.
    let out = run_in(&home, &a, &["ranges", "pool", "set", "--help"]);
    assert!(stdout(&out).contains(PERSON), "{}", stdout(&out));
    let out = run_in(&home, &a, &["ranges", "reassign", "--help"]);
    assert!(
        stdout(&out).contains("only with the operator's explicit permission"),
        "{}",
        stdout(&out)
    );
}

#[test]
fn reassign_retires_the_ports_and_names_the_operators_permission() {
    let home = Home::new();
    set_ports(&home, "12100-12999");
    let a = repo(&home, "a", METRO);
    data(&run_in(&home, &a, &["ranges", "ensure", "--json"]));
    let out = run_in(&home, &a, &["ranges", "reassign", "metro"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("Reassigned metro (ports, generation 2): app=12102 admin=12103"),
        "{text}"
    );
    assert!(text.contains("Retired: app=12100 admin=12101"), "{text}");
    assert!(text.contains("must be rebuilt"), "{text}");
    assert!(
        text.contains(
            "An agent runs `hostler ranges reassign` only with the operator's explicit permission."
        ),
        "{text}"
    );
    // A range hostler.toml does not declare.
    let out = run_in(&home, &a, &["ranges", "reassign", "nope", "--json"]);
    let envelope: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(envelope["error"]["code"], "bad_request");
}

#[test]
fn an_import_and_its_undo_through_the_cli() {
    let home = Home::new();
    let a = repo(&home, "a", &format!("{METRO}{PHONES}"));
    let b = repo(&home, "b", METRO);
    let path_a = home.workspace(&a).unwrap().path;
    let manifest = json!({
        "pools": [
            {"name": "ports", "kind": "ports", "from": "12100", "to": "12999", "size": null,
             "reserved": []},
            {"name": "phones", "kind": "block", "from": "+15550000000", "to": "+15550009999",
             "size": 100, "reserved": []}
        ],
        "burn": [{"pool": "ports", "from": "12100", "to": "12163"}],
        "bindings": [{"path": path_a, "ranges": [
            {"range": "metro", "pool": "ports", "slots": [
                {"slot": "app", "value": "12100", "last": null},
                {"slot": "admin", "value": "12101", "last": null}]},
            {"range": "phones", "pool": "phones", "slots": [
                {"slot": "block", "value": "+15550000100", "last": null}]}
        ]}]
    });
    let file = home.dir.path().join("looky-ledger.json");
    std::fs::write(&file, manifest.to_string()).unwrap();
    let file_arg = file.display().to_string();

    let record = data(&run_tty_in(
        &home,
        &b,
        &["ranges", "import", &file_arg, "--json"],
        &["looky-ledger.json"],
    ));
    let import_id = record["id"].as_str().unwrap().to_owned();
    assert_eq!(record["already_imported"], false);
    assert_eq!(record["burned"], 64);
    assert_eq!(record["pools"].as_array().unwrap().len(), 2);
    assert_eq!(record["allocations"].as_array().unwrap().len(), 2);
    let view = data(&run_in(&home, &a, &["ranges", "--json"]));
    assert_eq!(values(&view["allocations"], "metro"), ["12100", "12101"]);
    assert_eq!(view["allocations"][0]["import_id"], json!(import_id));
    assert_eq!(
        view["allocations"][1]["slots"][0],
        json!({"slot": "block", "value": "+15550000100", "last": "+15550000199"})
    );
    // The same manifest again: already imported, nothing changed.
    let again = data(&run_tty_in(
        &home,
        &b,
        &["ranges", "import", &file_arg, "--json"],
        &["looky-ledger.json"],
    ));
    assert_eq!(again["already_imported"], true);
    assert_eq!(again["id"], json!(import_id));

    // The undo: its pools and allocations go; the human text says burned values stay.
    let out = run_tty_in(
        &home,
        &b,
        &["ranges", "import", "--undo", &import_id],
        &[&import_id],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains(&format!(
            "Undid import {import_id}: removed 2 pool(s) and 2 allocation(s); every burned value \
             stays burned."
        )),
        "{}",
        stdout(&out)
    );
    let view = data(&run_in(&home, &a, &["ranges", "--json"]));
    assert_eq!(view["allocations"], json!([]));
    assert_eq!(view["pools"], json!([]));

    // Imported again (a new id); an ordinary ensure never binds a burned port.
    let record = data(&run_tty_in(
        &home,
        &b,
        &["ranges", "import", &file_arg, "--json"],
        &["looky-ledger.json"],
    ));
    assert_ne!(record["id"], json!(import_id));
    let view_b = data(&run_in(&home, &b, &["ranges", "ensure", "--json"]));
    assert_eq!(values(&view_b["allocations"], "metro"), ["12164", "12165"]);
}

/// Human `hostler status` prints this checkout's ranges next to its workspace line;
/// `status --json` stays the parameterless overview (no ranges, no workspace).
#[test]
fn status_prints_this_checkouts_ranges_and_its_json_is_unchanged() {
    let home = Home::new();
    set_ports(&home, "12100-12999");
    let a = repo(&home, "a", &format!("{METRO}{PHONES}"));
    let view = data(&run_in(&home, &a, &["ranges", "--json"]));
    // Unregistered yet: no allocation, and no pool `phones` either.
    assert_eq!(view["workspace_id"], Value::Null);
    let out = run_in(&home, &a, &["status"]);
    assert!(
        stdout(&out).contains("is not registered yet (or it is a copy, or was forgotten)"),
        "{}",
        stdout(&out)
    );
    let out = run_in(&home, &a, &["ranges", "ensure"]);
    assert!(!out.status.success(), "the phones pool is missing");
    assert!(
        stderr(&out).contains("no pool named phones"),
        "{}",
        stderr(&out)
    );
    std::fs::write(a.join("hostler.toml"), METRO).unwrap();
    let ensured = data(&run_in(&home, &a, &["ranges", "ensure", "--json"]));
    std::fs::write(a.join("hostler.toml"), format!("{METRO}{PHONES}")).unwrap();
    let out = run_in(&home, &a, &["status"]);
    let text = stdout(&out);
    let path = ensured["allocations"][0]["workspace_path"]
        .as_str()
        .unwrap();
    let id = ensured["workspace_id"].as_str().unwrap();
    assert!(
        text.contains(&format!("This workspace: {path} ({id})")),
        "{text}"
    );
    assert!(
        text.contains("  ranges: metro (ports, generation 1): app=12100 admin=12101"),
        "{text}"
    );
    assert!(
        text.contains(
            "  ranges: phones (phones): no pool phones on this machine; a person runs hostler \
             ranges pool define phones"
        ),
        "{text}"
    );
    let out = run_in(&home, &a, &["status", "--json"]);
    let envelope: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let mut keys: Vec<&String> = envelope["data"].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["claims", "heavy", "secrets", "service_version"]);
    assert!(!stdout(&out).contains("12100"), "{}", stdout(&out));
}

/// After H1b's fix round, through the CLI: a declaration that can never fit is `config_invalid`;
/// an import over its limits is refused naming each problem, with the manifest's fix (never a
/// split); an `--evict` path that two workspaces share is refused naming both ids.
#[test]
fn refusals_name_their_problems_and_the_way_out() {
    let home = Home::new();
    set_ports(&home, "12100-12100");
    let a = repo(&home, "a", METRO);
    let out = run_in(&home, &a, &["ranges", "ensure", "--json"]);
    let envelope: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(envelope["error"]["code"], "config_invalid", "{envelope}");

    // 17 pools: over the import's limit; every problem is printed, nothing changes.
    let pools: Vec<Value> = (0..17)
        .map(|n| {
            json!({"name": format!("p{n}"), "kind": "block", "from": "1000", "to": "1999",
                   "size": 100, "reserved": []})
        })
        .collect();
    let file = home.dir.path().join("big.json");
    std::fs::write(
        &file,
        json!({"pools": pools, "burn": [], "bindings": []}).to_string(),
    )
    .unwrap();
    let out = run_tty_in(
        &home,
        &a,
        &["ranges", "import", &file.display().to_string()],
        &["big.json"],
    );
    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(
        text.contains("[hostler] the import is refused; nothing was changed"),
        "{text}"
    );
    assert!(text.contains("[hostler]   - at most 16 pools"), "{text}");
    assert!(
        text.contains("To fix: fix the manifest (the cut-over tool writes it)"),
        "{text}"
    );
    assert_eq!(
        data(&run_in(&home, &a, &["ranges", "--json"]))["pools"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Two workspaces registered at one path: A moved away unresolved, a new checkout there.
    let out = run_tty_in(
        &home,
        &a,
        &[
            "ranges",
            "pool",
            "define",
            "phones",
            "--kind",
            "block",
            "--from",
            "+15550000000",
            "--to",
            "+15550009999",
            "--size",
            "100",
        ],
        &["phones"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let x = repo(&home, "x", PHONES);
    let first = data(&run_in(&home, &x, &["ranges", "ensure", "--json"]));
    let path = first["allocations"][0]["workspace_path"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::rename(&x, home.dir.path().join("repos").join("x-moved")).unwrap();
    let x2 = repo(&home, "x", PHONES);
    let second = data(&run_in(&home, &x2, &["ranges", "ensure", "--json"]));
    assert_ne!(second["workspace_id"], first["workspace_id"]);
    let out = run_tty_in(
        &home,
        &a,
        &[
            "ranges",
            "pool",
            "define",
            "phones",
            "--kind",
            "block",
            "--from",
            "+15550000000",
            "--to",
            "+15550009999",
            "--size",
            "100",
            "--evict",
            &path,
        ],
        &["phones"],
    );
    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(
        text.contains(&format!(
            "[hostler]   - {path}: the path of several workspaces"
        )),
        "{text}"
    );
    for id in [&first["workspace_id"], &second["workspace_id"]] {
        assert!(text.contains(id.as_str().unwrap()), "{text}");
    }
}

/// The import's request, as a person's CLI sends it.
fn import_request(manifest: Value) -> Request {
    Request::RangesImport(hostler::contract::ranges::RangesImport {
        manifest: serde_json::from_value(manifest).unwrap(),
        person: true,
    })
}

/// H1c-8: the manifest's limits are checked right after the person check, before any checkout
/// is touched: an over-limit manifest naming a checkout on a dead mount is refused at once.
#[test]
fn an_over_limit_manifest_is_refused_before_any_checkout_is_read() {
    let home = Home::new();
    let dead = format!("deadmount-{}", uuid::Uuid::new_v4().simple());
    let out = home
        .hostler()
        .env("HOSTLER_TEST_PATH_PROBE_BLOCK", &dead)
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let blocked = home.dir.path().join(&dead).display().to_string();
    let pools: Vec<Value> = (0..17)
        .map(|n| {
            json!({"name": format!("p{n}"), "kind": "block", "from": "1000", "to": "1999",
                   "size": 100, "reserved": []})
        })
        .collect();
    let started = std::time::Instant::now();
    let e = home
        .call(import_request(json!({
            "pools": pools, "burn": [],
            "bindings": [{"path": blocked, "ranges": []}]
        })))
        .expect_err("over the limits");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(e.code, hostler::contract::ErrorCode::RangeConflict, "{e:?}");
    let problems = e.details["problems"].to_string();
    assert!(problems.contains("at most 16 pools"), "{problems}");
    assert!(!problems.contains("could not be identified"), "{problems}");
}

/// H1c-8: identification has one deadline for the whole manifest (shortened here by a debug
/// hook), well under the client's 60 s: a binding on a dead mount refuses the import with the
/// reason, in time, and nothing changes. A path that is not a checkout keeps its own reason
/// (never "not a registered workspace").
#[test]
fn a_slow_or_unreadable_binding_refuses_the_import_in_time_with_its_reason() {
    let home = Home::new();
    let dead = format!("deadmount-{}", uuid::Uuid::new_v4().simple());
    let out = home
        .hostler()
        .env("HOSTLER_TEST_PATH_PROBE_BLOCK", &dead)
        .env("HOSTLER_TEST_IMPORT_IDENTIFY_MS", "2000")
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let a = home.make_repo("a");
    let path_a = home.workspace(&a).unwrap().path;
    let slow = home.make_repo(&dead);
    let path_slow = home.workspace(&slow).unwrap().path;
    let file = home.dir.path().join("a-file");
    std::fs::write(&file, "x").unwrap();
    let path_file = file.display().to_string();
    let binding = |path: &str, value: &str| {
        json!({"path": path, "ranges": [{"range": "metro", "pool": "ports", "slots": [
            {"slot": "app", "value": value, "last": null}]}]})
    };
    let manifest = json!({
        "pools": [{"name": "ports", "kind": "ports", "from": "12100", "to": "12999",
                   "size": null, "reserved": []}],
        "burn": [{"pool": "ports", "from": "12100", "to": "12163"}],
        "bindings": [binding(&path_a, "12100"), binding(&path_slow, "12101"),
                     binding(&path_file, "12102")]
    });
    let started = std::time::Instant::now();
    let e = home
        .call(import_request(manifest))
        .expect_err("a binding cannot be identified");
    let took = started.elapsed();
    assert!(took >= std::time::Duration::from_secs(2), "{took:?}");
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
    assert_eq!(e.code, hostler::contract::ErrorCode::RangeConflict, "{e:?}");
    let problems: Vec<String> = serde_json::from_value(e.details["problems"].clone()).unwrap();
    assert!(
        problems.contains(&format!(
            "{}: could not be identified within the import's 2 s (a network mount \
             that is gone?)",
            hostler::ranges::problems::short(&path_slow)
        )),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|p| p.starts_with(&format!(
            "{}: could not be identified: ",
            hostler::ranges::problems::short(&path_file)
        ))),
        "{problems:?}"
    );
    assert!(
        !problems
            .iter()
            .any(|p| p.contains("not a registered workspace")),
        "{problems:?}"
    );
    assert_eq!(problems.len(), 2, "{problems:?}");
    // Nothing changed.
    let view = data(&run_in(&home, &a, &["ranges", "--json"]));
    assert_eq!(view["pools"], json!([]));
    assert_eq!(view["allocations"], json!([]));
}

/// H1c-8: the CLI reads a regular file only, never more than its limit.
#[cfg(unix)]
#[test]
fn the_manifest_must_be_a_regular_file_within_the_limit() {
    let home = Home::new();
    home.start_service();
    let fifo = home.dir.path().join("pipe.json");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let big = home.dir.path().join("big.json");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(8 * 1024 * 1024 + 1).unwrap();
    for (path, why) in [
        (&home.dir.path().to_path_buf(), "not a regular file"),
        (&big, "it is larger than 8 MiB"),
        (&fifo, "not a regular file"),
    ] {
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let started = std::time::Instant::now();
        let out = run_tty_in(
            &home,
            home.dir.path(),
            &["ranges", "import", &path.display().to_string()],
            &[&name],
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(!out.status.success());
        assert!(stderr(&out).contains(why), "{}", stderr(&out));
    }
}

/// A valid manifest binding `path`'s `metro` to 12100.
fn one_binding(path: &str) -> Value {
    json!({
        "pools": [{"name": "ports", "kind": "ports", "from": "12100", "to": "12999",
                   "size": null, "reserved": []}],
        "burn": [{"pool": "ports", "from": "12100", "to": "12163"}],
        "bindings": [{"path": path, "ranges": [{"range": "metro", "pool": "ports", "slots": [
            {"slot": "app", "value": "12100", "last": null}]}]}]
    })
}

/// H1c-2-4: an identical retry of an import that stands keeps its record even when a bound
/// checkout cannot be identified any more (moved away); with no import standing, the same
/// failure is the detailed refusal.
#[test]
fn a_retry_after_a_move_still_answers_the_standing_import() {
    let home = Home::new();
    home.start_service();
    let a = home.make_repo("a");
    let path = home.workspace(&a).unwrap().path;
    let first: Value = home.call(import_request(one_binding(&path))).unwrap();
    let id = first["id"].as_str().unwrap().to_owned();
    std::fs::rename(&a, home.dir.path().join("repos").join("a-moved")).unwrap();
    let again = home.call(import_request(one_binding(&path))).unwrap();
    assert_eq!(again["id"], json!(id), "{again}");
    assert_eq!(again["already_imported"], true);
    assert_eq!(again["allocations"], first["allocations"]);

    // Another manifest (another hash) for the moved path: refused with the reason.
    let mut other = one_binding(&path);
    other["burn"][0]["to"] = json!("12170");
    let e = home
        .call(import_request(other))
        .expect_err("nothing stands for this manifest");
    assert_eq!(e.code, hostler::contract::ErrorCode::RangeConflict, "{e:?}");
    // Each problem as its text (a Windows path's backslashes are doubled in the JSON's).
    let problems = e.details["problems"]
        .as_array()
        .expect("a list of problems");
    let wanted = format!("{path}: could not be identified: ");
    assert!(
        problems
            .iter()
            .any(|p| p.as_str().is_some_and(|p| p.contains(&wanted))),
        "{problems:?}"
    );
}

/// H1c-2-5: a valid import held past its (shortened) deadline right before its commit is rolled
/// back: refused, and the database is as before.
#[test]
fn an_import_past_its_deadline_changes_nothing() {
    let home = Home::new();
    let out = home
        .hostler()
        .env("HOSTLER_TEST_IMPORT_DEADLINE_MS", "2000")
        .env("HOSTLER_TEST_IMPORT_COMMIT_PAUSE_MS", "3000")
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let a = home.make_repo("a");
    let path = home.workspace(&a).unwrap().path;
    let e = home
        .call(import_request(one_binding(&path)))
        .expect_err("past the deadline");
    assert_eq!(e.code, hostler::contract::ErrorCode::RangeConflict, "{e:?}");
    assert!(
        e.details["problems"]
            .to_string()
            .contains("did not finish within 2 s, so nothing was changed"),
        "{e:?}"
    );
    let view = data(&run_in(&home, &a, &["ranges", "--json"]));
    assert_eq!(view["pools"], json!([]));
    assert_eq!(view["allocations"], json!([]));
    assert_eq!(
        home.call(Request::RangesList).unwrap(),
        json!([]),
        "no allocation"
    );
}

/// H1c-2-5: the burned runs are bounded before anything is read: 100 000 copies of a 20 000-port
/// run are refused at once.
#[test]
fn burned_runs_are_bounded_before_any_work() {
    let home = Home::new();
    home.start_service();
    let mut manifest = one_binding("/nowhere/at-all");
    let run = json!({"pool": "ports", "from": "10000", "to": "29999"});
    manifest["burn"] = Value::Array(vec![run; 100_000]);
    let started = std::time::Instant::now();
    let e = home.call(import_request(manifest)).expect_err("too many");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let problems = e.details["problems"].to_string();
    assert!(
        problems.contains("the burned runs expand to 2000000000 values; at most 65536"),
        "{problems}"
    );
}

/// H1c-2-6: identification runs at most 8 reads at a time and starts none after its deadline;
/// a read that hangs keeps its slot, and a retry never starts a second read of a hung path.
/// Twenty paths on a dead mount: 8 reads start; the retry starts 8 others, never one of the
/// first 8 again.
#[test]
fn identification_has_a_worker_budget_and_never_rereads_a_hung_path() {
    let home = Home::new();
    let dead = format!("deadmount-{}", uuid::Uuid::new_v4().simple());
    let log = home.dir.path().join("probes.log");
    let out = home
        .hostler()
        .env("HOSTLER_TEST_PATH_PROBE_BLOCK", &dead)
        .env("HOSTLER_TEST_IMPORT_IDENTIFY_MS", "1500")
        .env("HOSTLER_TEST_PROBE_LOG", &log)
        .args(["service", "start"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let mut manifest = one_binding("/unused");
    manifest["bindings"] = Value::Array(
        (0..20)
            .map(|n| {
                json!({"path": format!("/{dead}/checkout-{n:02}"), "ranges": [
                    {"range": "metro", "pool": "ports", "slots": [
                        {"slot": "app", "value": format!("{}", 12100 + n), "last": null}]}]})
            })
            .collect(),
    );
    manifest["burn"][0]["to"] = json!("12199");
    let starts = || -> Vec<String> {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    for (round, expected) in [(1, 8), (2, 16)] {
        let started = std::time::Instant::now();
        let e = home
            .call(import_request(manifest.clone()))
            .expect_err("dead mount");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "round {round}"
        );
        let problems = e.details["problems"].as_array().unwrap().len();
        assert_eq!(problems, 20, "round {round}: {e:?}");
        let mut seen = starts();
        assert_eq!(seen.len(), expected, "round {round}: {seen:?}");
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), expected, "a hung path was read twice");
    }
}
