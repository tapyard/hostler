//! `hostler machines` through the real service against a fake `ssh` (P7). No real machine is
//! reached: `HOSTLER_TEST_SSH` points the service at a script that answers per destination.
#![cfg(unix)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use common::{Home, stderr, stdout};
use serde_json::Value;

const FAKE_SSH: &str = r#"#!/bin/sh
# ssh [options] -- destination command…
while [ $# -gt 0 ]; do
  case "$1" in
    --) shift; break ;;
    -o) echo "$2" >> "$HOSTLER_TEST_SSH_LOG.opts"; shift 2 ;;
    *) shift ;;
  esac
done
dest="$1"; shift
input=$(cat)
echo "$dest|$*" >> "$HOSTLER_TEST_SSH_LOG"
case "$dest" in
  dead) echo "ssh: connect to host dead port 22: Connection refused" >&2; exit 255 ;;
  relay) exit 0 ;;
esac
case "$input" in
  *hostler-power=sent*)
    echo hostler-power=sent
    if [ "$dest" = sudo ]; then echo "sudo: a password is required" >&2; exit 1; fi
    printf '%s\n' "$input" | sed 1d >> "$HOSTLER_TEST_SSH_LOG.power"
    exit 0 ;;
  *hostler-probe=1*) cat "$HOSTLER_TEST_SSH_FIXTURE"; exit 0 ;;
esac
exit 3
"#;

const CONFIG: &str = r#"
interval = 3600
[[machine]]
name = "vps"
host = "vps"
always_on = true

[[machine]]
name = "dead"
host = "dead"
always_on = true

[[machine]]
name = "pc"
host = "pc"
os = "linux"
wake = { via = "relay", mac = "00:11:22:33:44:55" }
power = { reboot = "" }

[[machine]]
name = "sudo"
host = "sudo"
os = "macos"
"#;

struct Fake {
    home: Home,
    log: PathBuf,
    /// The service's watch reads (10 s), shortened for `--wait` tests.
    watch_ms: Option<&'static str>,
    /// What every probe answers, from `src/machines/fixtures`.
    fixture: &'static str,
}

impl Fake {
    fn new(config: Option<&str>) -> Fake {
        let home = Home::new();
        home.paths();
        let ssh = home.dir.path().join("fake-ssh");
        std::fs::write(&ssh, FAKE_SSH).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        if let Some(config) = config {
            std::fs::write(home.home.join("machines.toml"), config).unwrap();
        }
        let log = home.dir.path().join("ssh.log");
        Fake {
            home,
            log,
            watch_ms: None,
            fixture: "linux-vps.out",
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/machines/fixtures")
            .join(self.fixture);
        let mut command = self.home.hostler();
        if let Some(ms) = self.watch_ms {
            command.env("HOSTLER_TEST_MACHINES_WATCH_MS", ms);
        }
        command
            .env("HOSTLER_TEST_SSH", self.home.dir.path().join("fake-ssh"))
            .env("HOSTLER_TEST_SSH_LOG", &self.log)
            .env("HOSTLER_TEST_SSH_FIXTURE", fixture)
            .arg("machines")
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = args.to_vec();
        all.push("--json");
        let out = self.run(&all);
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{args:?}: {} {}", stdout(&out), stderr(&out)))
    }

    fn log(&self, suffix: &str) -> String {
        let mut path = self.log.clone().into_os_string();
        path.push(suffix);
        std::fs::read_to_string(path).unwrap_or_default()
    }
}

fn machine<'a>(snapshot: &'a Value, name: &str) -> &'a Value {
    snapshot["machines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == name)
        .unwrap_or_else(|| panic!("{name} in {snapshot}"))
}

#[test]
fn no_file_is_no_machines_and_the_example_is_valid() {
    let fake = Fake::new(None);
    let out = fake.run(&[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("No machines yet"), "{}", stdout(&out));
    let example = fake.run(&["config", "--example"]);
    std::fs::write(fake.home.home.join("machines.toml"), &example.stdout).unwrap();
    let report = fake.json(&["config"]);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["data"]["error"], Value::Null);
    assert_eq!(
        report["data"]["machines"],
        serde_json::json!(["vps1", "desktop", "mini", "this-mac"])
    );
}

#[test]
fn reads_power_and_refusals() {
    let fake = Fake::new(Some(CONFIG));
    let snapshot = fake.json(&["refresh"]);
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    let data = &snapshot["data"];
    assert_eq!(data["interval_s"], 3600);
    let vps = machine(data, "vps");
    assert_eq!(vps["state"], "online");
    assert_eq!(vps["metrics"]["cpu_percent"], 5);
    assert_eq!(vps["metrics"]["disks"][0]["mount"], "/");
    assert!(!vps["history"].as_array().unwrap().is_empty());
    let dead = machine(data, "dead");
    assert_eq!(dead["state"], "offline");
    assert!(
        dead["probe_error"]
            .as_str()
            .unwrap()
            .contains("Connection refused"),
        "{dead}"
    );
    assert_eq!(
        machine(data, "pc")["actions"],
        serde_json::json!(["wake", "sleep", "hibernate", "shutdown"])
    );
    // The human table names every machine; the default list takes --json too.
    let table = stdout(&fake.run(&[]));
    for name in ["vps", "dead", "pc", "sudo"] {
        assert!(table.contains(name), "{table}");
    }
    let listed = fake.json(&[]);
    assert_eq!(listed["data"]["machines"].as_array().unwrap().len(), 4);

    // Reboot: the OS default command after the marker; the machine is watched.
    let sent = fake.json(&["reboot", "vps"]);
    assert_eq!(sent["ok"], true, "{sent}");
    assert_eq!(sent["data"]["message"], "reboot sent");
    assert!(
        fake.log(".power").contains("systemctl reboot"),
        "{}",
        fake.log(".power")
    );
    let after = fake.json(&["list"]);
    assert_eq!(
        machine(&after["data"], "vps")["pending"]["action"],
        "reboot"
    );

    // Wake through the relay: etherwake there.
    let woke = fake.json(&["wake", "pc"]);
    assert_eq!(woke["ok"], true, "{woke}");
    assert!(
        fake.log("")
            .contains("relay|etherwake -i br-lan 00:11:22:33:44:55"),
        "{}",
        fake.log("")
    );

    // No wake method: shutting down needs --force.
    let refused = fake.json(&["shutdown", "vps"]);
    assert_eq!(refused["error"]["code"], "force_required", "{refused}");
    // An action set to "" is gone.
    let gone = fake.json(&["reboot", "pc"]);
    assert_eq!(gone["error"]["code"], "bad_request", "{gone}");
    // A failing command: its stderr is the message, and the record says failed.
    let failed = fake.json(&["shutdown", "sudo", "--force"]);
    assert_eq!(failed["error"]["code"], "power_failed", "{failed}");
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sudo: a password is required"),
        "{failed}"
    );
    let record = fake.json(&["show", "sudo"]);
    assert_eq!(record["data"]["last_power"]["result"], "failed", "{record}");
    assert_eq!(record["data"]["pending"], Value::Null);
    // Unreachable: no marker, so not sent.
    let unreachable = fake.json(&["reboot", "dead"]);
    assert_eq!(unreachable["error"]["code"], "power_failed");
    assert!(
        unreachable["error"]["message"]
            .as_str()
            .unwrap()
            .contains("could not reach"),
        "{unreachable}"
    );
    let unknown = fake.json(&["wake", "nope"]);
    assert_eq!(unknown["error"]["code"], "unknown_resource");
}

#[test]
fn reads_and_the_wake_relay_share_ssh_connections_in_a_private_folder() {
    let fake = Fake::new(Some(CONFIG));
    assert_eq!(fake.json(&["refresh"])["ok"], true);
    assert_eq!(fake.json(&["wake", "pc"])["ok"], true);
    let opts = fake.log(".opts");
    // The file says `interval = 3600`: a master lives an hour and a minute past its last use.
    for want in ["ControlMaster=auto", "ControlPersist=3660"] {
        assert!(opts.lines().any(|l| l == want), "{want} in {opts}");
    }
    // Every ssh run of the test (four reads, the relay) got the same sharing options.
    let paths: Vec<&str> = opts
        .lines()
        .filter(|l| l.starts_with("ControlPath="))
        .collect();
    assert!(paths.len() >= 5, "{opts}");
    assert!(paths.windows(2).all(|w| w[0] == w[1]), "{opts}");
    let dir = Path::new(
        paths[0]
            .trim_start_matches("ControlPath=\"")
            .trim_end_matches("/%C\""),
    );
    // The service made it, private, and under its home when the path fits a socket.
    let mode = std::fs::metadata(dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "{}", dir.display());
    assert!(
        dir.starts_with(&fake.home.home) || dir.starts_with("/tmp"),
        "{}",
        dir.display()
    );
}

#[test]
fn a_broken_file_keeps_the_last_good_machines() {
    let fake = Fake::new(Some(CONFIG));
    let first = fake.json(&["list"]);
    assert_eq!(first["data"]["machines"].as_array().unwrap().len(), 4);
    std::fs::write(
        fake.home.home.join("machines.toml"),
        "[[machine]]\nname = \"Bad Name\"\nhost = \"x\"\n",
    )
    .unwrap();
    // The service re-reads on a changed size or time.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let now = fake.json(&["list"]);
        if now["data"]["config_error"].is_string() {
            assert!(
                now["data"]["config_error"]
                    .as_str()
                    .unwrap()
                    .contains("machine name"),
                "{now}"
            );
            assert_eq!(now["data"]["machines"].as_array().unwrap().len(), 4);
            break;
        }
        assert!(Instant::now() < deadline, "{now}");
        std::thread::sleep(Duration::from_millis(200));
    }
    let check = fake.run(&["config"]);
    assert!(!check.status.success());
    assert!(stdout(&check).contains("invalid"), "{}", stdout(&check));
}

#[test]
fn wait_ends_with_the_actions_result() {
    let mut fake = Fake::new(Some(CONFIG));
    fake.watch_ms = Some("200");
    let started = Instant::now();
    let out = fake.run(&["wake", "pc", "--wait"]);
    assert!(out.status.success(), "{} {}", stdout(&out), stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("pc: wake done: awake after"), "{text}");
    assert!(started.elapsed() < Duration::from_secs(30), "{text}");
    // A send that fails ends the wait at once, exit 1.
    let failed = fake.run(&["shutdown", "sudo", "--force", "--wait"]);
    assert!(!failed.status.success());
    assert!(
        stderr(&failed).contains("sudo: a password is required"),
        "{}",
        stderr(&failed)
    );
}

#[test]
fn a_raised_threshold_clears_the_alert_and_keeps_the_file() {
    let config = "interval = 3600\n\n# the servers\n[[machine]]\nname = \"vps\"\nhost = \"vps\"\nthresholds = { disk_percent = 60 }  # small\n";
    let fake = Fake::new(Some(config));
    let read = fake.json(&["refresh", "vps"]);
    let alerts = &machine(&read["data"], "vps")["alerts"];
    assert_eq!(alerts[0]["kind"], "disk", "{read}");
    assert_eq!(alerts[0]["mount"], "/");
    assert_eq!(alerts[0]["limit"]["percent"], 60);
    assert_eq!(alerts[0]["limit"]["free_bytes"], 20_000_000_000u64);

    // One disk's own threshold: the alert goes without a new read.
    let set = fake.json(&["threshold", "vps", "--disk", "/", "--disk-percent", "70"]);
    assert_eq!(set["ok"], true, "{set}");
    assert_eq!(set["data"]["alerts"], serde_json::json!([]), "{set}");
    assert_eq!(set["data"]["thresholds"]["disk_percent"], 60);
    assert_eq!(set["data"]["thresholds"]["disks"][0]["mount"], "/");
    assert_eq!(set["data"]["thresholds"]["disks"][0]["disk_percent"], 70);
    let file = std::fs::read_to_string(fake.home.home.join("machines.toml")).unwrap();
    assert_eq!(
        file,
        format!("{config}\n[machine.disks.\"/\"]\ndisk_percent = 70\n")
    );
    let listed = fake.json(&["list"]);
    assert_eq!(
        machine(&listed["data"], "vps")["alerts"],
        serde_json::json!([])
    );

    // The human form names the limits; reset brings the alert back.
    let out = fake.run(&["threshold", "vps", "--disk", "/", "--reset"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(
        text.contains("limits   disk 60% full and under 20.0 GB free"),
        "{text}"
    );
    assert!(text.contains("alert    / is 63% full"), "{text}");
    assert_eq!(
        std::fs::read_to_string(fake.home.home.join("machines.toml")).unwrap(),
        config
    );

    // The machine's own thresholds; refusals.
    let set = fake.json(&[
        "threshold",
        "vps",
        "--disk-percent",
        "95",
        "--memory-percent",
        "99",
    ]);
    assert_eq!(set["data"]["thresholds"]["memory_percent"], 99, "{set}");
    let file = std::fs::read_to_string(fake.home.home.join("machines.toml")).unwrap();
    assert!(
        file.contains("thresholds = { disk_percent = 95, memory_percent = 99 }  # small"),
        "{file}"
    );
    let refused = fake.json(&["threshold", "nope", "--cpu-percent", "90"]);
    assert_eq!(refused["error"]["code"], "unknown_resource", "{refused}");
    let refused = fake.json(&["threshold", "vps", "--disk", "/", "--cpu-percent", "90"]);
    assert_eq!(refused["error"]["code"], "bad_request", "{refused}");
    let refused = fake.run(&["threshold", "vps", "--disk-percent", "0"]);
    assert!(!refused.status.success());

    // A mount the last read did not see: written, with a note.
    let out = fake.run(&[
        "threshold",
        "vps",
        "--disk",
        "/mnt/usb",
        "--disk-percent",
        "99",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("had no disk /mnt/usb at its last read (it had /)"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn disk_alert_switches_and_the_main_disk() {
    // The handheld's read: `/` (system, 81% used), `/home` (77%), the SD card (61%).
    let config = "interval = 3600\n[[machine]]\nname = \"deck\"  # the handheld\nhost = \"deck\"\n\
                  thresholds = { disk_percent = 50, disk_free_gb = 1000 }\n\
                  [[machine]]\nname = \"here\"\nhost = \"local\"\n";
    let mut fake = Fake::new(Some(config));
    fake.fixture = "linux-handheld.out";
    let read = fake.json(&["refresh"]);
    let deck = machine(&read["data"], "deck");
    // Every disk is over the thresholds; only the system disk alerts.
    let mounts: Vec<&Value> = deck["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| &a["mount"])
        .collect();
    assert_eq!(mounts, [&Value::from("/")], "{deck}");
    assert_eq!(deck["main_disk"], "/");
    assert_eq!(deck["metrics"]["disks"][0]["system"], true);
    assert_eq!(deck["metrics"]["disks"][0]["alerts"], true);
    assert_eq!(deck["metrics"]["disks"][1]["alerts"], false);
    if cfg!(target_os = "macos") {
        let here = machine(&read["data"], "here");
        assert_eq!(here["main_disk"], "/System/Volumes/Data", "{here}");
    }

    // Switched on: it alerts at once, and the file keeps its comment.
    let out = fake.run(&["alerts", "deck", "/home", "on"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().next(),
        Some("deck: disk /home alerts on")
    );
    let file = std::fs::read_to_string(fake.home.home.join("machines.toml")).unwrap();
    assert!(file.contains("name = \"deck\"  # the handheld"), "{file}");
    assert!(
        file.contains("[machine.disks.\"/home\"]\nalert = true\n"),
        "{file}"
    );
    let set = fake.json(&["alerts", "deck", "/", "off"]);
    assert_eq!(set["ok"], true, "{set}");
    let mounts: Vec<&Value> = set["data"]["alerts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| &a["mount"])
        .collect();
    assert_eq!(mounts, [&Value::from("/home")], "{set}");
    assert_eq!(set["data"]["thresholds"]["disks"][0]["alert"], false);
    assert_eq!(
        set["data"]["thresholds"]["disks"][0]["own_thresholds"],
        false
    );
    let show = stdout(&fake.run(&["show", "deck"]));
    assert!(
        show.contains(" / 81% used, ") && show.contains(" · system · main · alerts off\n"),
        "{show}"
    );
    assert!(
        show.contains(" /home 77% used, ") && show.contains("GB · alerts on\n"),
        "{show}"
    );
    assert!(
        !show.contains("limit    /"),
        "an alert-only entry is no threshold: {show}"
    );
    let out = fake.run(&["alerts", "deck", "/", "default"]);
    assert_eq!(
        stdout(&out).lines().next(),
        Some("deck: disk / alerts back to the default (on for the system disk only)")
    );
    let out = fake.run(&["alerts", "deck", "/mnt/usb", "on"]);
    assert!(
        stderr(&out).contains("had no disk /mnt/usb at its last read"),
        "{}",
        stderr(&out)
    );
    let refused = fake.json(&["alerts", "nope", "/", "on"]);
    assert_eq!(refused["error"]["code"], "unknown_resource", "{refused}");
    assert!(!fake.run(&["alerts", "deck", "/", "maybe"]).status.success());

    // The main disk: the list shows it; without a mount, the system disk again.
    let out = fake.run(&["main-disk", "deck", "/home"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).trim_end(), "deck: the main disk is /home");
    let list = stdout(&fake.run(&["list"]));
    assert!(list.contains("77% /home ("), "{list}");
    let set = fake.json(&["main-disk", "deck", "/gone"]);
    assert_eq!(set["data"]["main_disk"], "/", "{set}");
    assert_eq!(set["data"]["main_disk_setting"], "/gone");
    let out = fake.run(&["main-disk", "deck"]);
    assert_eq!(
        stdout(&out).trim_end(),
        "deck: the main disk is the system disk again"
    );
    let file = std::fs::read_to_string(fake.home.home.join("machines.toml")).unwrap();
    assert!(!file.contains("main_disk"), "{file}");
    assert!(stdout(&fake.run(&["list"])).contains("81% / ("));
    let refused = fake.json(&["main-disk", "nope"]);
    assert_eq!(refused["error"]["code"], "unknown_resource", "{refused}");
}
