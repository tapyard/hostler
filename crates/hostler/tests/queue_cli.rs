//! `hostler queue …` against the real binary and service (plan Task 9). Entries are made through
//! the client with this test process as their (live) holder.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use hostler::client::Client;
use hostler::contract::heavy::{AcquireOutcome, HeavyAcquire, HeavyOutcome, HeavyRelease};
use hostler::contract::wire::Request;
use hostler::paths::Paths;
use hostler::procs::{SysProcessTable, current_identity};
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_hostler");

struct Home {
    home: PathBuf,
    _dir: TempDir,
}

impl Home {
    fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        Home {
            home: dir.path().join("home"),
            _dir: dir,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        // A ledger of the test's own: absent unless a test writes it, so this machine's real
        // rn-looky work never blocks tests.
        Command::new(BIN)
            .env("HOSTLER_HOME", &self.home)
            .env("HOSTLER_LOOKY_LEDGER", self.ledger())
            .env_remove("HOSTLER_TEST_CONTRACT_VERSION")
            .env_remove("HOSTLER_TEST_EXIT_AFTER_COMMIT")
            // L58: a service this command starts stops when this test process is gone.
            .env("HOSTLER_TEST_OWNER_PID", std::process::id().to_string())
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ledger(&self) -> PathBuf {
        self._dir.path().join("looky-ledger.json")
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    async fn client(&self) -> Client {
        let paths = Paths::under(self.home.clone(), true);
        paths.ensure_dirs().unwrap();
        // Started by `service start` with the ledger override, never by this process.
        let started = self.run(&["service", "start"]);
        assert!(started.status.success(), "{started:?}");
        Client::connect(&paths).await.unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.run(&["service", "stop", "--force"]);
    }
}

/// Acquires a slot named `command` held by this test process; returns its id and outcome.
async fn acquire(client: &mut Client, command: &str) -> (String, AcquireOutcome) {
    let req = HeavyAcquire {
        id: uuid::Uuid::new_v4().to_string(),
        kind: "gradle".into(),
        command: command.into(),
        cwd: "/work/app".into(),
        workspace_root: None,
        holder: current_identity(&SysProcessTable::new().unwrap()).unwrap(),
        reentrant_token: None,
        no_wait: false,
    };
    let value = client
        .call(Request::HeavyAcquire(req.clone()))
        .await
        .unwrap();
    (req.id, serde_json::from_value(value).unwrap())
}

async fn release(client: &mut Client, id: &str, exit_code: i32) {
    let outcome = if exit_code == 0 {
        HeavyOutcome::Ok
    } else {
        HeavyOutcome::Failed
    };
    let release = HeavyRelease {
        id: id.into(),
        exit_code: Some(exit_code),
        outcome,
    };
    client.call(Request::HeavyRelease(release)).await.unwrap();
}

#[tokio::test]
async fn queue_json_lists_running_and_waiting() {
    let home = Home::new();
    let mut client = home.client().await;
    let (running, granted) = acquire(&mut client, "build one").await;
    assert!(matches!(granted, AcquireOutcome::Granted { .. }));
    let (waiting, queued) = acquire(&mut client, "build two").await;
    assert!(matches!(queued, AcquireOutcome::Queued { .. }));

    let v = home.json(&["queue", "--json"]);
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"]["capacity"], 1);
    assert_eq!(v["data"]["running"][0]["id"], running.as_str());
    assert_eq!(v["data"]["waiting"][0]["id"], waiting.as_str());
    assert_eq!(v["data"]["foreign_running"], serde_json::json!([]));

    let out = home.run(&["queue"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("capacity 1, 1 running, 1 waiting"), "{text}");
    assert!(
        text.contains(&format!("PID {}", std::process::id())),
        "{text}"
    );
    assert!(text.contains(&format!("1. {waiting}")), "{text}");
}

#[tokio::test]
async fn history_shows_outcomes() {
    let home = Home::new();
    let mut client = home.client().await;
    let (ok, _) = acquire(&mut client, "ok").await;
    release(&mut client, &ok, 0).await;
    let (stopped, _) = acquire(&mut client, "stopped").await;
    let released = home.run(&["queue", "release", "--id", &stopped, "--force"]);
    assert!(released.status.success());
    let (failed, _) = acquire(&mut client, "failed").await;
    let (withdrawn, _) = acquire(&mut client, "withdrawn").await;
    assert!(
        home.run(&["queue", "withdraw", "--id", &withdrawn])
            .status
            .success()
    );
    release(&mut client, &failed, 3).await;

    let v = home.json(&["queue", "history", "--since", "1h", "--json"]);
    let outcomes: Vec<(String, String, Value)> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["id"].as_str().unwrap().to_owned(),
                i["outcome"].as_str().unwrap().to_owned(),
                i["exit_code"].clone(),
            )
        })
        .collect();
    for (id, outcome, exit_code) in [
        (&ok, "ok", Value::from(0)),
        (&stopped, "force_released", Value::Null),
        (&withdrawn, "withdrawn", Value::Null),
        (&failed, "failed", Value::from(3)),
    ] {
        assert!(
            outcomes.contains(&(id.clone(), outcome.to_owned(), exit_code)),
            "{outcome}: {outcomes:?}"
        );
    }
    let limited = home.json(&["queue", "history", "--limit", "2", "--json"]);
    assert_eq!(limited["data"].as_array().unwrap().len(), 2);

    let text = String::from_utf8_lossy(&home.run(&["queue", "history"]).stdout).into_owned();
    for word in ["ok", "force_released", "withdrawn", "failed", "exit 3"] {
        assert!(text.contains(word), "{word}: {text}");
    }
}

#[test]
fn release_without_force_is_refused_with_recovery() {
    let home = Home::new();
    let id = uuid::Uuid::new_v4().to_string();
    let out = home.run(&["queue", "release", "--id", &id]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("operator's explicit permission"), "{err}");
    assert!(
        err.contains(&format!("To fix: hostler queue release --id {id} --force")),
        "{err}"
    );
}

#[test]
fn capacity_set_17_is_rejected() {
    let home = Home::new();
    let out = home.run(&["queue", "capacity", "set", "17"]);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("capacity must be 1–16, not 17"), "{err}");
    assert!(
        home.run(&["queue", "capacity", "set", "2"])
            .status
            .success()
    );
    assert_eq!(home.json(&["queue", "--json"])["data"]["capacity"], 2);
}

/// rn-looky's `owner.bootId` for this boot, as its ledger writes it.
#[cfg(unix)]
fn looky_boot() -> String {
    #[cfg(target_os = "macos")]
    let seconds = {
        let out = Command::new("sysctl")
            .args(["-n", "kern.boottime"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .split("sec =")
            .nth(1)
            .unwrap()
            .trim()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
    };
    #[cfg(target_os = "linux")]
    let seconds = std::fs::read_to_string("/proc/stat")
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("btime ").map(|s| s.trim().to_owned()))
        .unwrap();
    format!("boot-{seconds}")
}

#[cfg(unix)]
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// P6 F-2: an rn-looky task's age comes from the ledger's `grantedAt` (rn-looky's
/// `toISOString`); without a usable one it is unknown in `queue` and `queue --json`, never
/// computed from epoch 0. The owner of both entries is this test process (live, this boot).
#[cfg(unix)]
#[tokio::test]
async fn foreign_task_ages_come_from_the_ledger_or_are_unknown() {
    let home = Home::new();
    let lstart = Command::new("ps")
        .args(["-o", "lstart=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    let owner = serde_json::json!({
        "pid": std::process::id(),
        "bootId": looky_boot(),
        "startTime": String::from_utf8(lstart.stdout).unwrap().trim(),
    });
    // 2026-01-01T00:00:00Z and 2026-01-01T00:05:00Z.
    const ENQUEUED: i64 = 1_767_225_600_000;
    const GRANTED: i64 = ENQUEUED + 300_000;
    let ledger = serde_json::json!({"version": 1, "heavy": {"capacity": 1, "entries": [
        {
            "id": "h1-known", "ticket": 1, "kind": "deps", "command": "yarn deps",
            "path": "/work/app", "owner": owner, "state": "running",
            "enqueuedAt": "2026-01-01T00:00:00.000Z", "grantedAt": "2026-01-01T00:05:00.000Z",
        },
        {
            // The verifier's shape: no grantedAt, and an `lstart` string where a time goes.
            "id": "h2-unknown", "ticket": 2, "kind": "native", "command": "yarn ios",
            "path": "/work/app", "owner": owner, "state": "running",
            "enqueuedAt": "Thu Jan  1 00:00:00 2026",
        },
    ]}});
    std::fs::write(home.ledger(), ledger.to_string()).unwrap();
    let before = now_ms();
    let _client = home.client().await;

    let snapshot = home.json(&["queue", "--json"]);
    let foreign = snapshot["data"]["foreign_running"].as_array().unwrap();
    assert_eq!(foreign.len(), 2, "{snapshot}");
    let known = foreign
        .iter()
        .find(|e| e["id"] == "looky:h1-known")
        .unwrap();
    assert_eq!(known["granted_at_ms"], GRANTED);
    assert_eq!(known["enqueued_at_ms"], ENQUEUED);
    let unknown = foreign
        .iter()
        .find(|e| e["id"] == "looky:h2-unknown")
        .unwrap();
    assert_eq!(unknown["granted_at_ms"], Value::Null, "{unknown}");
    // The contract's required `enqueued_at_ms`: when hostler first read it, never 0.
    let first_seen = unknown["enqueued_at_ms"].as_i64().unwrap();
    assert!(first_seen >= before && first_seen <= now_ms(), "{unknown}");

    let out = home.run(&["queue"]);
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains(
            "  looky:h2-unknown  native  PID {pid}  held for an unknown time  yarn ios  \
             (/work/app) [rn-looky ledger]\n"
                .replace("{pid}", &std::process::id().to_string())
                .as_str()
        ),
        "{text}"
    );
    let minutes = |at: i64| (at - GRANTED) / 60_000;
    let (low, high) = (minutes(before), minutes(now_ms()));
    assert!(
        (low..=high).any(|m| text.contains(&format!(
            "  looky:h1-known  deps  PID {}  held {m} min  yarn deps  (/work/app) [rn-looky \
             ledger]\n",
            std::process::id()
        ))),
        "{text}"
    );
    assert!(
        text.starts_with("Heavy queue: capacity 1, 2 running, 0 waiting\n"),
        "{text}"
    );
    assert!(!text.contains("  waiting "), "{text}");
}
