//! Plan P6 Task 1, through the real binary on a test service with a scratch `HOSTLER_HOME`:
//! env templates on a KMP-project-shaped clone, the main checkout's value files seen from a
//! worktree, and the share step between clones of one repository.
//!
//! Every value is a generated marker (`hostler-p6-marker-<16 hex>`); each test scans what it
//! captured for it.

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

use common::{Home, stderr, stdout};
use hostler::contract::wire::Request;
use serde_json::{Value, json};

fn marker() -> String {
    format!(
        "hostler-p6-marker-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..16]
    )
}

const JACKETT: &str =
    "The developer's Jackett: integration and end-to-end tests (`:desktopApp:e2eTest`).";
const RT_INDEX: &str = "The private RuTracker index (`tools/rt-index`, Torznab): the UI \
                        end-to-end test and the app preset.";

const API_TOML: &str = "[secrets.API_KEY]\npurpose = \"the api key\"\n";

fn canonical(path: &Path) -> String {
    hostler::project::display_path(&std::fs::canonicalize(path).unwrap())
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// A checkout under the home's `repos/` whose `.git/config` names `origin` (or none).
fn clone(home: &Home, name: &str, origin: Option<&str>, toml: Option<&str>) -> PathBuf {
    let repo = home.make_repo(name);
    if let Some(origin) = origin {
        std::fs::write(
            repo.join(".git/config"),
            format!(
                "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\
                 [remote \"origin\"]\n\turl = {origin}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
            ),
        )
        .unwrap();
    }
    if let Some(toml) = toml {
        std::fs::write(repo.join("hostler.toml"), toml).unwrap();
    }
    repo
}

fn init_json(home: &Home, repo: &Path) -> (Value, Output) {
    let out = home
        .hostler()
        .args(["init", "--json"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "init: {}", stderr(&out));
    let value: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", stdout(&out)));
    (value["data"].clone(), out)
}

fn init_human(home: &Home, repo: &Path) -> Output {
    let out = home
        .hostler()
        .arg("init")
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "init: {}", stderr(&out));
    out
}

fn step_ids(report: &Value) -> Vec<String> {
    report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["id"].as_str().unwrap().to_owned())
        .collect()
}

fn step<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == id)
        .unwrap_or_else(|| panic!("no step {id}: {report}"))
}

fn share_ids(report: &Value) -> Vec<String> {
    step_ids(report)
        .into_iter()
        .filter(|id| id.starts_with("init.secrets.share."))
        .collect()
}

/// Registers the checkout's project and a workspace of it (its `last_seen_ms` is now).
fn register(home: &Home, repo: &Path) {
    home.workspace(repo).expect("workspace.resolve");
}

/// An approved clone holding `API_KEY` (a marker).
fn source_clone(home: &Home, name: &str, origin: &str, value: &str) -> PathBuf {
    let repo = clone(home, name, Some(origin), Some(API_TOML));
    register(home, &repo);
    home.approve(&repo);
    home.set(&repo, "API_KEY", value);
    repo
}

/// Every file under `dir` that contains `needle`.
fn files_containing(dir: &Path, needle: &str) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file()
                && std::fs::read(&path).is_ok_and(|bytes| {
                    bytes
                        .windows(needle.len())
                        .any(|window| window == needle.as_bytes())
                })
            {
                hits.push(path);
            }
        }
    }
    hits
}

fn assert_clean(value: &str, outs: &[&Output]) {
    for out in outs {
        assert!(!stdout(out).contains(value), "a value reached stdout");
        assert!(!stderr(out).contains(value), "a value reached stderr");
    }
}

// ---------------------------------------------------------------------------------------------
// Templates on a muse-shaped clone

#[test]
fn a_muse_shaped_clone_proposes_the_template_names_and_requests_them_once_approved() {
    let home = Home::new();
    home.start_service();
    let repo = home.make_repo("muse");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/init/muse"),
        &repo,
    );

    let (report, _) = init_json(&home, &repo);
    assert_eq!(
        report["detected"]["env_files"],
        json!([{
            "path": "scripts/agent/local-env.example",
            "names": ["JACKETT_URL", "JACKETT_API_KEY", "RT_INDEX_URL", "RT_INDEX_API_KEY"],
            "kind": "template",
            "main_checkout": false,
            "unparseable": false,
        }])
    );
    let proposed = report["proposed_toml"].as_str().unwrap();
    let config = hostler::project::config::parse(proposed).unwrap();
    let secrets: Vec<(&str, &str, Option<&str>)> = config
        .secrets
        .iter()
        .map(|(name, decl)| (name.as_str(), decl.purpose.as_str(), decl.env.as_deref()))
        .collect();
    assert_eq!(
        secrets,
        [
            ("JACKETT_API_KEY", JACKETT, None),
            ("JACKETT_URL", JACKETT, None),
            ("RT_INDEX_API_KEY", RT_INDEX, None),
            ("RT_INDEX_URL", RT_INDEX, None),
        ]
    );
    let ids = step_ids(&report);
    assert!(
        !ids.iter().any(|id| id.starts_with("init.secrets.import")),
        "{ids:?}"
    );

    // Written, approved and unlocked: one request step per name, with its purpose.
    let out = home
        .hostler()
        .args(["init", "--write", "--json"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    home.unlock_new("a test password, not a secret");
    home.approve(&repo);
    let (report, _) = init_json(&home, &repo);
    let ids = step_ids(&report);
    assert!(
        !ids.iter().any(|id| id.starts_with("init.secrets.import")),
        "{ids:?}"
    );
    for (name, purpose) in [
        ("JACKETT_API_KEY", JACKETT),
        ("JACKETT_URL", JACKETT),
        ("RT_INDEX_API_KEY", RT_INDEX),
        ("RT_INDEX_URL", RT_INDEX),
    ] {
        let request = step(&report, &format!("init.secrets.{name}"));
        assert_eq!(request["who"], "agent");
        assert_eq!(
            request["argv"],
            json!(["hostler", "secret", "request", name, "--reason", purpose])
        );
    }
}

#[test]
fn a_template_example_value_never_reaches_init_output() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    let repo = home.make_repo("example");
    std::fs::write(
        repo.join(".env.example"),
        format!("# The api key\nAPI_KEY={value}\n"),
    )
    .unwrap();
    let (report, json_out) = init_json(&home, &repo);
    let human = init_human(&home, &repo);
    assert_clean(&value, &[&json_out, &human]);
    assert!(
        report["proposed_toml"]
            .as_str()
            .unwrap()
            .contains("[secrets.API_KEY]\npurpose = \"The api key\"\n")
    );
    assert!(stdout(&human).contains("template"), "{}", stdout(&human));
}

// ---------------------------------------------------------------------------------------------
// The main checkout, seen from a worktree

#[test]
fn a_worktree_lists_the_main_checkout_file_with_its_absolute_path() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    let main = home.make_repo("main");
    std::fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
    std::fs::write(main.join(".git/worktrees/wt/HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(main.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
    std::fs::write(
        main.join(".env.local"),
        format!("API_KEY={value}\nbad line\n"),
    )
    .unwrap();
    std::fs::write(main.join("hostler.toml"), API_TOML).unwrap();
    let wt = home.dir.path().join("repos/main-wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(
        wt.join(".git"),
        format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()),
    )
    .unwrap();
    std::fs::write(
        main.join(".git/worktrees/wt/gitdir"),
        format!("{}\n", wt.join(".git").display()),
    )
    .unwrap();
    std::fs::write(wt.join("hostler.toml"), API_TOML).unwrap();

    let (report, json_out) = init_json(&home, &wt);
    let human = init_human(&home, &wt);
    assert_clean(&value, &[&json_out, &human]);
    assert_eq!(
        report["detected"]["env_files"],
        json!([{"path": ".env.local", "names": ["API_KEY"], "kind": "values",
                "main_checkout": true, "unparseable": true}])
    );
    let path = canonical(&main.join(".env.local"));
    let import = step(&report, "init.secrets.import.main-checkout..env.local");
    assert_eq!(import["who"], "person");
    assert_eq!(
        import["argv"],
        json!(["hostler", "secret", "import", path, "--delete"])
    );
    assert_eq!(
        import["text"],
        format!(
            "import the main checkout's {path}: its 1 declared values (only the person runs it; \
             --delete removes the file once imported); `hostler secret import` names the lines \
             it cannot read; fix them first"
        )
    );
    assert!(
        stdout(&human).contains("in the main checkout"),
        "{}",
        stdout(&human)
    );

    // From the main checkout itself: reported once, as its own file, imported by its path.
    let (report, _) = init_json(&home, &main);
    assert_eq!(
        report["detected"]["env_files"],
        json!([{"path": ".env.local", "names": ["API_KEY"], "kind": "values",
                "main_checkout": false, "unparseable": true}])
    );
    let ids = step_ids(&report);
    assert!(
        ids.contains(&"init.secrets.import..env.local".to_owned()),
        "{ids:?}"
    );
    assert!(
        !ids.iter().any(|id| id.contains("main-checkout")),
        "{ids:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The share step

#[test]
fn a_second_clone_gets_the_share_step_until_the_person_shares() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    home.unlock_new("a test password, not a secret");
    let first = source_clone(&home, "first", "git@h:a/b.git", &value);
    let second = clone(&home, "second", Some("git@h:a/b.git"), Some(API_TOML));

    let (report, json_out) = init_json(&home, &second);
    let human = init_human(&home, &second);
    assert_clean(&value, &[&json_out, &human]);
    let ids = step_ids(&report);
    assert!(ids.contains(&"init.approve".to_owned()), "{ids:?}");
    let share = step(&report, "init.secrets.share.API_KEY");
    let first_root = canonical(&first);
    let second_root = canonical(&second);
    assert_eq!(share["who"], "person");
    assert_eq!(
        share["text"],
        format!("in {first_root}: share API_KEY with this clone (the person's command)")
    );
    assert_eq!(
        share["argv"],
        json!(["hostler", "secret", "share", "--to", second_root, "API_KEY"])
    );
    assert_eq!(
        report["share_candidates"],
        json!([{"root": first_root, "outcome": {"kind": "listed", "set": ["API_KEY"]}}])
    );
    assert!(
        stdout(&human).contains(&format!(
            "clone of this repository: {first_root} (1 names set)"
        )),
        "{}",
        stdout(&human)
    );

    // The person approves the second clone and shares the name from the first.
    home.approve(&second);
    let tty = home.dir.path().join("tty-share");
    std::fs::write(&tty, "second\n").unwrap();
    let out = home
        .hostler()
        .args(["secret", "share", "--to", &second_root, "API_KEY"])
        .current_dir(&first)
        .env("HOSTLER_TEST_TTY", &tty)
        .output()
        .unwrap();
    assert!(out.status.success(), "share: {}", stderr(&out));
    let (report, _) = init_json(&home, &second);
    assert_eq!(share_ids(&report), Vec::<String>::new(), "{report}");
    assert!(
        !step_ids(&report).contains(&"init.secrets.API_KEY".to_owned()),
        "{report}"
    );
}

#[test]
fn the_newest_workspace_names_the_source_and_the_order_is_stable() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    home.unlock_new("a test password, not a secret");
    let older = source_clone(&home, "older", "ssh://git@h/a/b", &value);
    std::thread::sleep(Duration::from_millis(20));
    let newer = source_clone(&home, "newer", "ssh://h/a/b/", &value);
    let target = clone(&home, "target", Some("git@h:a/b.git"), Some(API_TOML));

    let mut texts = Vec::new();
    for _ in 0..5 {
        let (report, _) = init_json(&home, &target);
        texts.push(step(&report, "init.secrets.share.API_KEY")["text"].clone());
        let roots: Vec<&str> = report["share_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["root"].as_str().unwrap())
            .collect();
        assert_eq!(roots, [canonical(&newer), canonical(&older)]);
    }
    let expected = format!(
        "in {}: share API_KEY with this clone (the person's command)",
        canonical(&newer)
    );
    assert!(texts.iter().all(|text| *text == expected), "{texts:?}");

    // Seen again, the older clone is the newest: it is named now.
    std::thread::sleep(Duration::from_millis(20));
    register(&home, &older);
    let (report, _) = init_json(&home, &target);
    assert_eq!(
        step(&report, "init.secrets.share.API_KEY")["text"],
        format!(
            "in {}: share API_KEY with this clone (the person's command)",
            canonical(&older)
        )
    );
}

#[test]
fn a_locked_database_gives_the_unknown_step_never_nothing() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    home.unlock_new("a test password, not a secret");
    let first = source_clone(&home, "first", "git@h:a/b.git", &value);
    let second = clone(&home, "second", Some("git@h:a/b.git"), Some(API_TOML));
    home.call(Request::SecretsLock).expect("secrets.lock");

    let (report, _) = init_json(&home, &second);
    assert_eq!(
        report["share_candidates"],
        json!([{"root": canonical(&first), "outcome": {"kind": "locked"}}])
    );
    assert_eq!(share_ids(&report), ["init.secrets.share.unknown"]);
    let unknown = step(&report, "init.secrets.share.unknown");
    assert_eq!(unknown["who"], "person");
    assert_eq!(
        unknown["text"],
        "1 clone(s) of this repository could not be inspected (locked); unlock the database \
         (hostler unlock) and run hostler init again"
    );
}

#[test]
fn an_unapproved_candidate_gives_no_share_step() {
    let home = Home::new();
    home.start_service();
    home.unlock_new("a test password, not a secret");
    let first = clone(&home, "first", Some("git@h:a/b.git"), Some(API_TOML));
    register(&home, &first);
    let second = clone(&home, "second", Some("git@h:a/b.git"), Some(API_TOML));
    let (report, _) = init_json(&home, &second);
    assert_eq!(
        report["share_candidates"],
        json!([{"root": canonical(&first), "outcome": {"kind": "not_approved"}}])
    );
    assert_eq!(share_ids(&report), Vec::<String>::new());
}

#[test]
fn only_the_same_origin_is_a_candidate() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    home.unlock_new("a test password, not a secret");
    source_clone(&home, "other-repo", "git@h:a/other.git", &value);
    source_clone(&home, "https-form", "https://h/a/b.git", &value);
    source_clone(&home, "other-host", "git@g:a/b.git", &value);
    let no_origin = clone(&home, "no-origin", None, Some(API_TOML));
    register(&home, &no_origin);
    let a = source_clone(&home, "scp", "git@H:a/b.git", &value);
    let b = source_clone(&home, "ssh-user", "ssh://git@h/a/b", &value);

    let target = clone(&home, "target", Some("ssh://h/a/b/"), Some(API_TOML));
    let (report, _) = init_json(&home, &target);
    let mut roots: Vec<String> = report["share_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["root"].as_str().unwrap().to_owned())
        .collect();
    roots.sort();
    let mut want = vec![canonical(&a), canonical(&b)];
    want.sort();
    assert_eq!(roots, want);

    // A checkout with no origin of its own inspects nothing.
    let lonely = clone(&home, "lonely", None, Some(API_TOML));
    let (report, _) = init_json(&home, &lonely);
    assert_eq!(report["share_candidates"], json!([]));
    assert_eq!(share_ids(&report), Vec::<String>::new());
}

#[test]
fn an_origin_with_credentials_matches_and_is_never_shown() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    let password = marker();
    let origin = format!("https://p6user:{password}@h/a/b.git");
    home.unlock_new("a test password, not a secret");
    let first = source_clone(&home, "first", &origin, &value);
    let second = clone(&home, "second", Some(&origin), Some(API_TOML));

    let (report, json_out) = init_json(&home, &second);
    let human = init_human(&home, &second);
    let doctor = home
        .hostler()
        .args(["doctor", "--json"])
        .current_dir(&second)
        .output()
        .unwrap();
    assert_eq!(
        report["share_candidates"],
        json!([{"root": canonical(&first), "outcome": {"kind": "listed", "set": ["API_KEY"]}}])
    );
    assert_eq!(share_ids(&report), ["init.secrets.share.API_KEY"]);
    for secret in [&password, &value] {
        assert_clean(secret, &[&json_out, &human, &doctor]);
        assert!(!report.to_string().contains(secret.as_str()));
        // Nothing the service wrote holds it: its log, its store.
        assert_eq!(files_containing(&home.home, secret), Vec::<PathBuf>::new());
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_fifo_or_directory_config_is_not_a_candidate() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    home.unlock_new("a test password, not a secret");
    let real = source_clone(&home, "real", "git@h:a/b.git", &value);

    // A config that links to a config with the same origin.
    let linked = source_clone(&home, "linked", "git@h:a/b.git", &value);
    let elsewhere = home.dir.path().join("elsewhere-config");
    std::fs::rename(linked.join(".git/config"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, linked.join(".git/config")).unwrap();
    // A config that links to a FIFO nobody writes: following it would block.
    let to_fifo = source_clone(&home, "to-fifo", "git@h:a/b.git", &value);
    let fifo = home.dir.path().join("fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.is_ok_and(|status| status.success()), "mkfifo");
    std::fs::remove_file(to_fifo.join(".git/config")).unwrap();
    std::os::unix::fs::symlink(&fifo, to_fifo.join(".git/config")).unwrap();
    // A FIFO and a directory in place of the config.
    let is_fifo = source_clone(&home, "is-fifo", "git@h:a/b.git", &value);
    std::fs::remove_file(is_fifo.join(".git/config")).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(is_fifo.join(".git/config"))
        .status();
    assert!(made.is_ok_and(|status| status.success()), "mkfifo");
    let is_dir = source_clone(&home, "is-dir", "git@h:a/b.git", &value);
    std::fs::remove_file(is_dir.join(".git/config")).unwrap();
    std::fs::create_dir(is_dir.join(".git/config")).unwrap();

    let target = clone(&home, "target", Some("git@h:a/b.git"), Some(API_TOML));
    let started = Instant::now();
    let (report, _) = init_json(&home, &target);
    assert!(started.elapsed() < Duration::from_secs(30), "init blocked");
    assert_eq!(
        report["share_candidates"],
        json!([{"root": canonical(&real), "outcome": {"kind": "listed", "set": ["API_KEY"]}}])
    );
    // C-2: the four configs that could not be read may be clones: the inspection is
    // incomplete, and the missing name gets the unknown step beside its listed source.
    assert_eq!(
        report["share_inspection"],
        json!({"kind": "incomplete", "config_limit": false, "candidate_limit": false,
               "unreadable_configs": 4})
    );
    assert_eq!(
        share_ids(&report),
        ["init.secrets.share.API_KEY", "init.secrets.share.unknown"]
    );
    assert_eq!(
        step(&report, "init.secrets.share.unknown")["text"],
        "not every clone of this repository was inspected (4 project config(s) could not be \
         read), so another clone may hold API_KEY; in a clone you know of, the person sees what \
         it holds with hostler secret list"
    );
}

/// C-2: an `origin` that cannot be classified (a URL that does not parse) leaves the inspection
/// incomplete; a config with no `origin` at all is read and is simply not a clone.
#[test]
fn an_unclassifiable_origin_leaves_the_inspection_incomplete() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    home.unlock_new("a test password, not a secret");
    let real = source_clone(&home, "real", "git@h:a/b.git", &value);
    // A config that reads and has no `origin`: classified, not a clone.
    let no_origin = clone(&home, "no-origin", None, Some(API_TOML));
    std::fs::write(no_origin.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
    register(&home, &no_origin);
    let target = clone(&home, "target", Some("git@h:a/b.git"), Some(API_TOML));
    let (report, _) = init_json(&home, &target);
    assert_eq!(report["share_inspection"], json!({"kind": "done"}));
    assert_eq!(share_ids(&report), ["init.secrets.share.API_KEY"]);

    let odd = clone(&home, "odd", Some("ftp+x://h/a/b"), Some(API_TOML));
    register(&home, &odd);
    let (report, _) = init_json(&home, &target);
    assert_eq!(
        report["share_inspection"],
        json!({"kind": "incomplete", "config_limit": false, "candidate_limit": false,
               "unreadable_configs": 1})
    );
    assert_eq!(
        share_ids(&report),
        ["init.secrets.share.API_KEY", "init.secrets.share.unknown"]
    );
    assert_eq!(
        report["share_candidates"],
        json!([{"root": canonical(&real), "outcome": {"kind": "listed", "set": ["API_KEY"]}}])
    );
}

/// C-2: 32 project configs are read; a 33rd project left over makes the inspection incomplete,
/// so a clone past the cap is never taken as "nothing to share".
#[test]
fn the_config_cap_leaves_the_inspection_incomplete() {
    let home = Home::new();
    home.start_service();
    let value = marker();
    home.unlock_new("a test password, not a secret");
    // The source is seen first, so it sorts last (oldest workspace) and is past the cap.
    source_clone(&home, "source", "git@h:a/b.git", &value);
    for index in 0..32 {
        let repo = clone(
            &home,
            &format!("other{index:02}"),
            Some("git@h:x/y.git"),
            None,
        );
        register(&home, &repo);
    }
    let target = clone(&home, "target", Some("git@h:a/b.git"), Some(API_TOML));
    let (report, _) = init_json(&home, &target);
    assert_eq!(
        report["share_inspection"],
        json!({"kind": "incomplete", "config_limit": true, "candidate_limit": false,
               "unreadable_configs": 0})
    );
    assert_eq!(report["share_candidates"], json!([]));
    assert_eq!(share_ids(&report), ["init.secrets.share.unknown"]);
    assert_eq!(
        step(&report, "init.secrets.share.unknown")["text"],
        "not every clone of this repository was inspected (only the first 32 projects were \
         read), so another clone may hold API_KEY; in a clone you know of, the person sees what \
         it holds with hostler secret list"
    );
}

/// What the recording proxy does with a `projects.snapshot` request (T1-3's seam: the test
/// service has no way to fail one method).
#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnSnapshot {
    Forward,
    /// Sends `secrets.status` upstream under the same id: the answer does not decode as a
    /// snapshot.
    Garble,
    /// Closes the client's connection instead of answering.
    Drop,
}

/// A socket at `front` in front of the test service at `back` that records every client frame.
#[cfg(unix)]
fn start_proxy(
    back: &hostler::paths::Paths,
    front: &Path,
    on_snapshot: OnSnapshot,
) -> (
    tokio::task::JoinHandle<()>,
    std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
) {
    use std::sync::{Arc, Mutex};

    use hostler::paths::SocketName;
    use interprocess::local_socket::tokio::{Stream, prelude::*};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let listener = hostler::service::server::bind(&SocketName::File(front.to_path_buf())).unwrap();
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let recorded = sent.clone();
    let back_socket = back.socket.clone();
    let task = tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            let name = hostler::service::server::socket_name(&back_socket).unwrap();
            let Ok(upstream) = Stream::connect(name).await else {
                continue;
            };
            let recorded = recorded.clone();
            tokio::spawn(async move {
                let (client_read, mut client_write) = tokio::io::split(stream);
                let (mut up_read, mut up_write) = tokio::io::split(upstream);
                let down = tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut up_read, &mut client_write).await;
                });
                let mut lines = BufReader::new(client_read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut line = line;
                    if let Ok(frame) = serde_json::from_str::<Value>(&line) {
                        if frame["method"] == "projects.snapshot" {
                            match on_snapshot {
                                OnSnapshot::Forward => {}
                                OnSnapshot::Garble => {
                                    line = json!({"id": frame["id"], "method": "secrets.status"})
                                        .to_string();
                                }
                                OnSnapshot::Drop => {
                                    // The client's half is owned by `down`: aborting it closes
                                    // the connection.
                                    down.abort();
                                    recorded.lock().unwrap().push(frame);
                                    return;
                                }
                            }
                        }
                        recorded.lock().unwrap().push(frame);
                    }
                    if up_write
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                let _ = down.await;
            });
        }
    });
    (task, sent)
}

/// `run_with` for `repo`, its client on the proxy's socket at `front` (the state files stay in
/// the home).
#[cfg(unix)]
async fn init_through(
    home: &Home,
    repo: &Path,
    front: &Path,
) -> hostler::contract::init::InitReport {
    use hostler::init::{InitOptions, InitRig, run_with};
    use hostler::paths::{Paths, SocketName};

    let rig = InitRig {
        paths: Ok(Paths {
            socket: SocketName::File(front.to_path_buf()),
            ..home.paths()
        }),
        registrar: std::sync::Arc::new(NoRegistrar),
        exe: PathBuf::from(common::BIN),
        dev_build: Some(false),
        registered_exe: None,
    };
    run_with(
        InitOptions {
            cwd: repo.to_path_buf(),
            write: false,
        },
        rig,
    )
    .await
    .unwrap()
}

#[cfg(unix)]
fn front_socket(home: &Home, name: &str) -> PathBuf {
    let dir = home.dir.path().join("front");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Ten matching candidates: exactly 8 `secret.list` calls, counted by a recording proxy in front
/// of the test service (init runs in process, its client on the proxy's socket).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ten_candidates_inspect_exactly_eight() {
    use std::sync::Arc;

    use hostler::contract::init::ShareInspection;

    let home = Arc::new(Home::new());
    let add = |range: std::ops::Range<usize>| {
        let home = home.clone();
        tokio::task::spawn_blocking(move || {
            home.start_service();
            for index in range {
                let repo = clone(&home, &format!("c{index}"), Some("git@h:a/b.git"), None);
                register(&home, &repo);
            }
        })
    };
    add(0..8).await.unwrap();
    let target = clone(&home, "target", Some("git@h:a/b.git"), Some(API_TOML));
    // Exactly 8: every clone was inspected, the inspection is done.
    let front = front_socket(&home, "p8.sock");
    let (task, _) = start_proxy(&home.paths(), &front, OnSnapshot::Forward);
    let report = init_through(&home, &target, &front).await;
    task.abort();
    assert_eq!(report.share_candidates.len(), 8);
    assert_eq!(report.share_inspection, ShareInspection::Done);
    assert!(
        report
            .steps
            .iter()
            .all(|step| step.id != "init.secrets.share.unknown")
    );
    add(8..10).await.unwrap();
    let front = front_socket(&home, "p.sock");
    let (task, sent) = start_proxy(&home.paths(), &front, OnSnapshot::Forward);
    let report = init_through(&home, &target, &front).await;
    task.abort();
    assert_eq!(
        report.share_candidates.len(),
        8,
        "{:?}",
        report.share_candidates
    );
    let lists = sent
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame["method"] == "secret.list")
        .count();
    assert_eq!(lists, 8);
    assert!(report.share_candidates.iter().all(|c| matches!(
        c.outcome,
        hostler::contract::init::ShareOutcome::NotApproved
    )));
    // C-2: two clones were left: incomplete, and the missing name gets the unknown step.
    assert_eq!(
        report.share_inspection,
        ShareInspection::Incomplete {
            config_limit: false,
            candidate_limit: true,
            unreadable_configs: 0,
        }
    );
    let unknown = report
        .steps
        .iter()
        .find(|step| step.id == "init.secrets.share.unknown")
        .expect("the unknown step");
    assert_eq!(
        unknown.text,
        "not every clone of this repository was inspected (only the first 8 clones were \
         inspected), so another clone may hold API_KEY; in a clone you know of, the person sees \
         what it holds with hostler secret list"
    );
}

/// T1-3: a `projects.snapshot` that fails — an answer that does not decode, a dropped
/// connection — is `failed` with the unknown step, never "no candidates". The forwarded run is
/// the control: the same clones give the share step.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_snapshot_gives_the_unknown_step() {
    use std::sync::Arc;

    use hostler::contract::ErrorCode;
    use hostler::contract::init::ShareInspection;

    let home = Arc::new(Home::new());
    let value = marker();
    {
        let home = home.clone();
        let value = value.clone();
        tokio::task::spawn_blocking(move || {
            home.start_service();
            home.unlock_new("a test password, not a secret");
            source_clone(&home, "first", "git@h:a/b.git", &value);
        })
        .await
        .unwrap();
    }
    let target = clone(&home, "target", Some("git@h:a/b.git"), Some(API_TOML));
    let ids = |report: &hostler::contract::init::InitReport| -> Vec<String> {
        report
            .steps
            .iter()
            .map(|step| step.id.clone())
            .filter(|id| id.starts_with("init.secrets.share."))
            .collect()
    };

    for (index, mode) in [OnSnapshot::Forward, OnSnapshot::Garble, OnSnapshot::Drop]
        .into_iter()
        .enumerate()
    {
        let front = front_socket(&home, &format!("p{index}.sock"));
        let (task, sent) = start_proxy(&home.paths(), &front, mode);
        let report = init_through(&home, &target, &front).await;
        task.abort();
        let snapshots = sent
            .lock()
            .unwrap()
            .iter()
            .filter(|frame| frame["method"] == "projects.snapshot")
            .count();
        assert_eq!(snapshots, 1);
        match mode {
            OnSnapshot::Forward => {
                assert_eq!(report.share_inspection, ShareInspection::Done);
                assert_eq!(ids(&report), ["init.secrets.share.API_KEY"]);
            }
            OnSnapshot::Garble => {
                assert_eq!(
                    report.share_inspection,
                    ShareInspection::Failed {
                        code: ErrorCode::Internal
                    }
                );
                assert_eq!(report.share_candidates, []);
                assert_eq!(ids(&report), ["init.secrets.share.unknown"]);
                let step = report
                    .steps
                    .iter()
                    .find(|step| step.id == "init.secrets.share.unknown")
                    .unwrap();
                assert_eq!(
                    step.text,
                    "the other clones of this repository could not be looked up (failed: \
                     internal); run hostler init again (hostler doctor checks the service)"
                );
            }
            OnSnapshot::Drop => {
                assert!(
                    matches!(report.share_inspection, ShareInspection::Failed { .. }),
                    "{:?}",
                    report.share_inspection
                );
                assert_eq!(report.share_candidates, []);
                assert_eq!(ids(&report), ["init.secrets.share.unknown"]);
            }
        }
        let text = serde_json::to_string(&report).unwrap();
        assert!(!text.contains(&value));
    }
}

/// T1-1 through the binary: a forged root gitfile, a forged `commondir` and a forged
/// back-pointer each say why in `init --json` and `doctor --json`, and the marker name of the
/// outside repository's `.env.local` appears in neither.
#[test]
fn forged_worktrees_say_why_and_read_nothing_outside() {
    let home = Home::new();
    home.start_service();
    let name = marker().to_uppercase().replace('-', "_");
    let base = home.dir.path().join("repos");
    let outside = base.join("outside");
    std::fs::create_dir_all(outside.join(".git/worktrees/wt")).unwrap();
    std::fs::write(outside.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        outside.join(".git/worktrees/wt/HEAD"),
        "ref: refs/heads/wt\n",
    )
    .unwrap();
    std::fs::write(outside.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
    std::fs::write(outside.join(".env.local"), format!("{name}=1\n")).unwrap();

    // A root gitfile into the outside `.git`.
    let root_gitfile = base.join("root-gitfile");
    std::fs::create_dir_all(&root_gitfile).unwrap();
    std::fs::write(
        root_gitfile.join(".git"),
        format!("gitdir: {}\n", outside.join(".git").display()),
    )
    .unwrap();
    // A real worktree of `main` whose `commondir` was rewritten to the outside `.git`.
    let main = home.make_repo("main");
    std::fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
    std::fs::write(main.join(".git/worktrees/wt/HEAD"), "ref: refs/heads/wt\n").unwrap();
    std::fs::write(
        main.join(".git/worktrees/wt/commondir"),
        format!("{}\n", outside.join(".git").display()),
    )
    .unwrap();
    let commondir = base.join("commondir");
    std::fs::create_dir_all(&commondir).unwrap();
    std::fs::write(
        commondir.join(".git"),
        format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()),
    )
    .unwrap();
    std::fs::write(
        main.join(".git/worktrees/wt/gitdir"),
        format!("{}\n", commondir.join(".git").display()),
    )
    .unwrap();
    // A gitfile into the outside worktree dir, whose `gitdir` points elsewhere.
    let back_pointer = base.join("back-pointer");
    std::fs::create_dir_all(&back_pointer).unwrap();
    std::fs::write(
        back_pointer.join(".git"),
        format!("gitdir: {}\n", outside.join(".git/worktrees/wt").display()),
    )
    .unwrap();
    std::fs::write(
        outside.join(".git/worktrees/wt/gitdir"),
        format!("{}\n", main.join(".git").display()),
    )
    .unwrap();

    for (repo, reason) in [
        (&root_gitfile, "not_a_worktree_gitdir"),
        (&commondir, "commondir_elsewhere"),
        (&back_pointer, "back_pointer_mismatch"),
    ] {
        std::fs::write(repo.join("hostler.toml"), API_TOML).unwrap();
        let (report, json_out) = init_json(&home, repo);
        assert_eq!(
            report["detected"]["main_checkout"],
            json!({"kind": "refused", "reason": reason}),
            "{}",
            repo.display()
        );
        assert_eq!(report["detected"]["env_files"], json!([]));
        let doctor = home
            .hostler()
            .args(["doctor", "--json"])
            .current_dir(repo)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&doctor.stdout).unwrap();
        let check = value["data"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "project.env_files")
            .unwrap_or_else(|| panic!("{value}"))
            .clone();
        assert_eq!(check["status"], "ok", "{check}");
        assert_eq!(
            check["details"]["main_checkout"],
            json!({"kind": "refused", "reason": reason})
        );
        let human = init_human(&home, repo);
        for out in [&json_out, &human, &doctor] {
            assert!(!stdout(out).contains(&name), "{}", stdout(out));
            assert!(!stderr(out).contains(&name));
        }
        assert!(!stdout(&human).contains(".env.local"), "{}", stdout(&human));
    }
}
/// A registrar that never registers: the test home is a custom one.
#[cfg(unix)]
struct NoRegistrar;

#[cfg(unix)]
impl hostler::service::ServiceManager for NoRegistrar {
    fn is_installed(&self) -> bool {
        false
    }

    fn start(&self) -> anyhow::Result<()> {
        anyhow::bail!("this test starts its own service")
    }
}

#[cfg(unix)]
impl hostler::service::manager::Registrar for NoRegistrar {
    fn register(&self, _exe: &Path, _paths: &hostler::paths::Paths) -> anyhow::Result<()> {
        anyhow::bail!("this test never registers")
    }

    fn unregister(&self) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Fix round 2, R1, through the binary: a symlinked `worktrees/<name>` and a symlinked main
/// `.git` are `refused: symlink` in `init --json` and `doctor --json`, and the outside
/// repository's marker name appears in none of `init`, `init --json`, `doctor --json`.
#[cfg(unix)]
#[test]
fn symlinked_worktree_metadata_is_refused_and_reads_nothing() {
    use std::os::unix::fs::symlink;

    let home = Home::new();
    home.start_service();
    let name = marker().to_uppercase().replace('-', "_");
    let base = home.dir.path().join("repos");
    let outside = base.join("outside");
    std::fs::create_dir_all(outside.join(".git/worktrees/wt")).unwrap();
    std::fs::write(outside.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        outside.join(".git/worktrees/wt/HEAD"),
        "ref: refs/heads/wt\n",
    )
    .unwrap();
    std::fs::write(outside.join(".git/worktrees/wt/commondir"), "../..\n").unwrap();
    std::fs::write(outside.join(".env.local"), format!("{name}=1\n")).unwrap();

    // `main/.git/worktrees/wt` is a symlink to the outside entry, which points back to `wt-a`.
    let main = home.make_repo("main");
    std::fs::create_dir_all(main.join(".git/worktrees")).unwrap();
    symlink(
        outside.join(".git/worktrees/wt"),
        main.join(".git/worktrees/wt"),
    )
    .unwrap();
    let wt_a = base.join("wt-a");
    std::fs::create_dir_all(&wt_a).unwrap();
    std::fs::write(
        wt_a.join(".git"),
        format!("gitdir: {}\n", main.join(".git/worktrees/wt").display()),
    )
    .unwrap();
    // `main-b/.git` is a symlink to the outside `.git`; `wt-b` points through it.
    let main_b = base.join("main-b");
    std::fs::create_dir_all(&main_b).unwrap();
    symlink(outside.join(".git"), main_b.join(".git")).unwrap();
    let wt_b = base.join("wt-b");
    std::fs::create_dir_all(&wt_b).unwrap();
    std::fs::write(
        wt_b.join(".git"),
        format!("gitdir: {}\n", main_b.join(".git/worktrees/wt").display()),
    )
    .unwrap();

    for wt in [&wt_a, &wt_b] {
        // The outside entry points back to this checkout, so only the symlink rule refuses it.
        std::fs::write(
            outside.join(".git/worktrees/wt/gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        std::fs::write(wt.join("hostler.toml"), API_TOML).unwrap();
        let (report, json_out) = init_json(&home, wt);
        assert_eq!(
            report["detected"]["main_checkout"],
            json!({"kind": "refused", "reason": "symlink"}),
            "{}",
            wt.display()
        );
        assert_eq!(report["detected"]["env_files"], json!([]));
        let human = init_human(&home, wt);
        let doctor = home
            .hostler()
            .args(["doctor", "--json"])
            .current_dir(wt)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&doctor.stdout).unwrap();
        let check = value["data"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "project.env_files")
            .unwrap_or_else(|| panic!("{value}"))
            .clone();
        assert_eq!(
            check["details"]["main_checkout"],
            json!({"kind": "refused", "reason": "symlink"})
        );
        for out in [&json_out, &human, &doctor] {
            assert!(!stdout(out).contains(&name), "{}", stdout(out));
            assert!(!stderr(out).contains(&name));
        }
    }
}

/// C-1 (P6-L16): a prose comment in a template that holds a credential-shaped token (here a
/// generated marker) gives no purpose, and the marker reaches neither detection, the proposal,
/// `init --json` nor the human output. Purposes come only from templates: a value file's comment
/// is never one.
#[test]
fn a_comment_with_a_credential_shaped_token_never_becomes_a_purpose() {
    let home = Home::new();
    home.start_service();
    let token = marker();
    let repo = home.make_repo("comments");
    std::fs::write(
        repo.join(".env.example"),
        format!(
            "# Jackett API key: {token} (the old one)\nJACKETT_API_KEY=\n# The index\nRT_URL=\n"
        ),
    )
    .unwrap();
    std::fs::write(
        repo.join(".env.local"),
        "# The value file's own comment\nLOCAL_KEY=x\n",
    )
    .unwrap();

    let detected = hostler::init::detect::detect(&repo);
    let proposal = hostler::init::propose::propose(&repo, &detected);
    assert!(!format!("{detected:?} {proposal:?}").contains(&token));
    assert_eq!(
        proposal.secrets["JACKETT_API_KEY"].purpose,
        "TODO: say what JACKETT_API_KEY is for"
    );
    assert_eq!(proposal.secrets["RT_URL"].purpose, "The index");
    assert_eq!(
        proposal.secrets["LOCAL_KEY"].purpose,
        "TODO: say what LOCAL_KEY is for"
    );

    let (report, json_out) = init_json(&home, &repo);
    let human = init_human(&home, &repo);
    assert_clean(&token, &[&json_out, &human]);
    let toml = report["proposed_toml"].as_str().unwrap();
    assert!(
        toml.contains(
            "[secrets.JACKETT_API_KEY]\npurpose = \"TODO: say what JACKETT_API_KEY is for\"\n"
        ),
        "{toml}"
    );
    assert!(!toml.contains("value file's own comment"), "{toml}");
}
