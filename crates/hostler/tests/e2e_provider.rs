//! The e2e.com `DeviceProvider` repo file (`integrations/e2e/hostler-provider.mjs`, P3b Task 12)
//! against the real CLI and service on the fake device tools. A node harness
//! (`tests/fixtures/e2e/harness.mjs`) drives it as e2e's `LeasedDevices` does. Without `node` on
//! `PATH` every test here is skipped with a note. No real adb, xcrun, agent-device or e2e runs.
//!
//! The tests that look at what the provider spawned run `hostler` through a small `sh` wrapper,
//! so they and the signal-based abort are Unix only.
//!
//! P8a H3: a named `device`, `lease.hostler` (the hold's facts, on USB and on Wi-Fi) and the
//! project's `afterAcquire` hook (a throw, an abort and a slow hook each end with the claim
//! released and the error rethrown); two workspaces on one named device (the second waits, then
//! gives up at `maxWait` with hostler's code in the message) and two `--distinct` slots of one
//! workspace on it (the second is refused at once).
//!
//! Debug builds only (P8 H0a-4): a release build ignores the fake-tool hooks, so this target's
//! "off" cases would start a real service that finds the real SDK or Xcode and reads real phones.
#![cfg(debug_assertions)]
#![cfg_attr(not(unix), allow(dead_code))]

mod common;
#[path = "common/fake_tools.rs"]
mod fake_tools;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use common::{BIN, Home, stderr};
use fake_tools::FakeTools;
use hostler::contract::claims::{Claim, ClaimKind, HoldBinding};
use hostler::contract::devices::DevicesSnapshot;
use hostler::contract::wire::Request;
use hostler::devices::tools::IDENTITY;
use serde_json::{Value, json};

const SIM_A: &str = "00000000-0000-4000-8000-0000000000D0";
const SIM_B: &str = "00000000-0000-4000-8000-0000000000D1";
const SIM_C: &str = "00000000-0000-4000-8000-0000000000D3";
/// Shut down until a `--boot` hold boots it.
const SIM_AIR: &str = "00000000-0000-4000-8000-0000000000D2";
const EMULATOR: &str = "emulator-5554";
const AVD_ID: &str = "device:android:avd:Pixel_9";
/// A physical phone (synthetic serial), reached over USB or over Wi-Fi.
const PHONE_USB: &str = "R5CT000TEST";
const PHONE_WIFI: &str = "192.0.2.10:5555";
const PHONE_ID: &str = "device:android:R5CT000TEST";
/// Generous: the Mac is shared with other builds.
const LIMIT: Duration = Duration::from_secs(60);

fn sim_id(udid: &str) -> String {
    format!("device:ios:{udid}")
}

fn provider_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../integrations/e2e/hostler-provider.mjs")
}

fn harness_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/e2e/harness.mjs")
}

/// `node` on `PATH`, else `None` and a note: the test is skipped.
fn node() -> Option<PathBuf> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let found = std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|p| p.is_file())
        })
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
    if found.is_none() {
        eprintln!("note: node is not on PATH; skipping the e2e provider test");
    }
    found
}

/// `simctl list devices --json` with these simulators, `(udid, name, booted)`.
fn simctl(sims: &[(&str, &str, bool)]) -> String {
    let devices: Vec<Value> = sims
        .iter()
        .map(|(udid, name, booted)| {
            json!({"udid": udid, "name": name, "isAvailable": true,
                   "state": if *booted { "Booted" } else { "Shutdown" },
                   "lastBootedAt": if *booted { "2026-11-05T13:18:37Z" } else { "2026-10-28T12:08:12Z" }})
        })
        .collect();
    json!({"devices": {"com.apple.CoreSimulator.SimRuntime.iOS-26-5": devices}}).to_string()
}

fn sims_script(tools: &FakeTools, sims: &[(&str, &str, bool)]) -> Value {
    let list = tools.file("simctl.json", simctl(sims));
    let devicectl = tools.fixture("devicectl-list.json");
    json!([
        {"tool": "xcrun", "args_prefix": ["devicectl", "list", "devices"],
         "json_output_file": devicectl},
        {"tool": "xcrun", "args_prefix": ["simctl", "list", "devices"], "stdout_file": list},
        {"tool": "xcrun", "args_prefix": ["simctl", "bootstatus"]},
        {"tool": "xcrun", "args_prefix": ["simctl", "shutdown"]},
    ])
}

/// The AVD `Pixel_9`, shut down; `emulator`: it runs as emulator-5554.
fn avd_script(emulator: bool) -> Value {
    let mut devices = "List of devices attached\n".to_owned();
    if emulator {
        devices.push_str(&format!(
            "{EMULATOR}          device product:p model:m device:d transport_id:2\n"
        ));
    }
    devices.push('\n');
    json!([
        {"tool": "adb", "args_prefix": ["version"],
         "stdout": "Android Debug Bridge version 1.0.41\nVersion 35.0.2-12147458\n"},
        {"tool": "adb", "args_prefix": ["start-server"]},
        {"tool": "adb", "args_prefix": ["devices", "-l"], "stdout": devices},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell", "getprop sys.boot_completed"],
         "stdout": "1\n"},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell"],
         "stdout": "EMULATOR35X1X1X0\nsdk_gphone64_arm64\n15\n35\nPixel_9\n1\n\n"},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "emu", "avd", "name"],
         "stdout": "Pixel_9\r\nOK\r\n"},
        {"tool": "adb", "args_prefix": ["-s", EMULATOR, "emu", "kill"]},
        {"tool": "emulator", "args_prefix": ["-list-avds"], "stdout": "Pixel_9\n"},
        // A booted emulator keeps running (its pid is the recorded identity).
        {"tool": "emulator", "args_prefix": ["-avd", "Pixel_9"], "delay_ms": 20000},
    ])
}

struct Lab {
    home: Home,
    tools: FakeTools,
    env: Vec<(String, std::ffi::OsString)>,
    node: PathBuf,
    /// Harnesses started, for their exit gates' names.
    started: std::cell::Cell<usize>,
}

impl Lab {
    /// `None` without node. `script` builds the fake tools' answers.
    fn new(script: impl FnOnce(&FakeTools) -> Value) -> Option<Lab> {
        Lab::build(script, false)
    }

    /// `new`, with agent-device in use (its claims dir exists): the script answers its status.
    fn with_agent_device(script: impl FnOnce(&FakeTools) -> Value) -> Option<Lab> {
        Lab::build(script, true)
    }

    fn build(script: impl FnOnce(&FakeTools) -> Value, agent_device: bool) -> Option<Lab> {
        let node = node()?;
        let home = Home::new();
        let mut tools = FakeTools::new();
        tools.adb_server(41);
        tools.script(script(&tools));
        let mut env = tools.env();
        for (k, v) in [
            ("HOSTLER_TEST_DEVICES_POLL_MS", "200"),
            ("HOSTLER_TEST_CLAIMS_TICK_MS", "100"),
            ("HOSTLER_TEST_BOOT_TIMEOUT_MS", "30000"),
            ("HOSTLER_TEST_SHUTDOWN_GRACE_MS", "600000"),
            ("HOSTLER_TEST_PLATFORM_IOS", "1"),
        ] {
            env.push((k.to_owned(), v.into()));
        }
        if agent_device {
            let agent = home.dir.path().join("agent-device");
            std::fs::create_dir_all(agent.join("device-claims")).unwrap();
            env.push((
                "HOSTLER_TEST_AGENT_DEVICE_HOME".to_owned(),
                agent.into_os_string(),
            ));
        }
        let lab = Lab {
            home,
            tools,
            env,
            node,
            started: std::cell::Cell::new(0),
        };
        let out = lab
            .home
            .hostler()
            .envs(lab.env.iter().map(|(k, v)| (k, v)))
            .args(["service", "start"])
            .output()
            .unwrap();
        assert!(out.status.success(), "service start: {}", stderr(&out));
        Some(lab)
    }

    fn sims(sims: &[(&str, &str, bool)]) -> Option<Lab> {
        let lab = Lab::new(|tools| sims_script(tools, sims))?;
        for (udid, _, _) in sims {
            lab.register(udid, &sim_id(udid));
        }
        Some(lab)
    }

    fn list(&self) -> DevicesSnapshot {
        serde_json::from_value(
            self.home
                .call(Request::DevicesList {
                    all: true,
                    workspace_id: None,
                })
                .unwrap(),
        )
        .unwrap()
    }

    fn until(&self, what: &str, done: impl Fn(&DevicesSnapshot) -> bool) {
        let deadline = Instant::now() + LIMIT;
        loop {
            let s = self.list();
            if done(&s) {
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {s:#?}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Seen, then added (simulators and AVDs need no person), then checked for sessions (L52).
    fn register(&self, device: &str, id: &str) {
        self.register_as(device, id, None, false);
    }

    /// `register` with an alias; a physical phone is added as a person (`person: true`).
    fn register_as(&self, device: &str, id: &str, alias: Option<&str>, person: bool) {
        self.until(device, |s| s.devices.iter().any(|d| d.resource.0 == id));
        self.home
            .call(Request::DevicesAdd {
                device: device.into(),
                alias: alias.map(Into::into),
                person,
            })
            .unwrap();
        self.until("registered and checked", |s| {
            s.devices
                .iter()
                .any(|d| d.resource.0 == id && d.registered && !d.checking_sessions)
        });
    }

    /// The registered alias of the device `id`.
    fn alias_of(&self, id: &str) -> String {
        self.list()
            .devices
            .into_iter()
            .find(|d| d.resource.0 == id)
            .and_then(|d| d.alias)
            .unwrap_or_else(|| panic!("{id} has no alias"))
    }

    /// The `lease.hostler` a simulator's lease carries, exactly.
    fn sim_facts(&self, udid: &str, lease: &Value) -> Value {
        json!({
            "claim": lease["id"], "alias": self.alias_of(&sim_id(udid)), "hardware_id": udid,
            "resource": sim_id(udid), "platform": "ios", "kind": "simulator",
            "transport_kind": "simulator", "transport": udid, "manufacturer": "Apple",
        })
    }

    fn repo(&self, name: &str) -> PathBuf {
        std::fs::canonicalize(self.home.make_repo(name)).unwrap()
    }

    fn claims_on(&self, id: &str) -> Vec<Claim> {
        self.home
            .snapshot()
            .resources
            .into_iter()
            .filter(|s| s.resource.id.0 == id)
            .flat_map(|s| s.claims)
            .collect()
    }

    fn all_claims(&self) -> Vec<Claim> {
        self.home
            .snapshot()
            .resources
            .into_iter()
            .flat_map(|s| s.claims)
            .collect()
    }

    fn waiting(&self) -> usize {
        self.home
            .snapshot()
            .resources
            .iter()
            .map(|s| s.waiting.len())
            .sum()
    }

    fn calls_of(&self, tool: &str, prefix: &[&str]) -> usize {
        self.tools
            .calls()
            .iter()
            .filter(|c| c.tool == tool && c.args.iter().take(prefix.len()).eq(prefix.iter()))
            .count()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.dir.path().join(name)
    }

    /// The `sh` wrapper the provider may run as `hostler`: it logs `<cwd>\t<tokens set>\t<args>`
    /// to `wrap.log` and runs the real binary in its place (`exec`, so `--while-parent` still
    /// binds to node), except as `wrap` says.
    #[cfg(unix)]
    fn wrapper(&self, wrap: Wrap) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let log = self.path("wrap.log");
        let (name, tail) = match wrap {
            Wrap::Plain => ("hostler-wrap", r#"exec "$HB" "$@""#.to_owned()),
            // A hold binds to the wrapper's parent (node) and its answer goes through `filter`.
            Wrap::Strip | Wrap::Pretty => {
                let filter = if matches!(wrap, Wrap::Strip) {
                    r#"sed 's/"agent_device_id":"[^"]*",//'"#.to_owned()
                } else {
                    format!(
                        "'{}' -e 'let s=\"\";process.stdin.on(\"data\",d=>s+=d).on(\"end\",()=>console.log(JSON.stringify(JSON.parse(s),null,2)))'",
                        self.node.display()
                    )
                };
                let tail = format!(
                    r#"if [ "$1" != hold ]; then exec "$HB" "$@"; fi
parent=$PPID
for a do
  shift
  if [ "$a" = --while-parent ]; then set -- "$@" --while-pid "$parent"; else set -- "$@" "$a"; fi
done
out=$("$HB" "$@")
rc=$?
printf '%s\n' "$out" | {filter}
exit $rc"#
                );
                (
                    if matches!(wrap, Wrap::Strip) {
                        "hostler-strip"
                    } else {
                        "hostler-pretty"
                    },
                    tail,
                )
            }
            // The real hold runs first (bound to node) and its answer is printed at once; then
            // `printed` exists, and a grandchild (pid in `holder.pid`) keeps the pipe open.
            Wrap::LateClaim => (
                "hostler-late",
                format!(
                    r#"if [ "$1" != hold ]; then exec "$HB" "$@"; fi
trap '' TERM
parent=$PPID
for a do
  shift
  if [ "$a" = --while-parent ]; then set -- "$@" --while-pid "$parent"; else set -- "$@" "$a"; fi
done
out=$("$HB" "$@")
printf '%s\n' "$out"
sleep 120 &
echo $! > '{}'
touch '{}'
exec sleep 120"#,
                    self.path("holder.pid").display(),
                    self.path("printed").display()
                ),
            ),
            // `release` prints a session warning naming the device's UDID and fails, with no
            // answer on stdout.
            Wrap::FailRelease => (
                "hostler-fail",
                format!(
                    r#"if [ "$1" = release ]; then echo '[hostler] agent-device session s1 is still open: agent-device close --session s1 --platform ios --udid {SIM_A}' >&2; exit 1; fi
exec "$HB" "$@""#
                ),
            ),
            // `release` ignores SIGTERM and never ends; its pid goes to `release.pid`.
            Wrap::HangRelease => (
                "hostler-hang",
                format!(
                    r#"if [ "$1" = release ]; then echo $$ > '{}'; trap '' TERM; exec sleep 120; fi
exec "$HB" "$@""#,
                    self.path("release.pid").display()
                ),
            ),
        };
        let script = format!(
            "#!/bin/sh\nprintf '%s\\t%s\\t%s\\n' \"$(pwd -P)\" \"${{HOSTLER_CLAIM_TOKENS+set}}\" \"$*\" >> '{}'\n{tail}\n",
            log.display()
        );
        let path = self.path(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// `wrap.log` lines: `(cwd, tokens set, args)`.
    fn wrapped(&self) -> Vec<(String, bool, String)> {
        std::fs::read_to_string(self.path("wrap.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let mut parts = l.splitn(3, '\t');
                let cwd = parts.next().unwrap().to_owned();
                let tokens = parts.next().unwrap() == "set";
                (cwd, tokens, parts.next().unwrap_or("").to_owned())
            })
            .collect()
    }

    /// `node harness.mjs <provider> <config>` in `cwd`, with the home's and the fakes' env.
    fn node_command(&self, config: &Value, cwd: &Path) -> Command {
        let template = self.home.hostler();
        let mut c = Command::new(&self.node);
        for (k, v) in template.get_envs() {
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
        c.envs(self.env.iter().map(|(k, v)| (k, v)))
            .env("HB", BIN)
            .env_remove("HOSTLER_CLAIM_TOKENS")
            .arg(harness_file())
            .arg(provider_file())
            .arg(config.to_string())
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    /// `config` with an `exitGate` of its own: the harness (node, the holds' parent) runs until
    /// `Harness::exits_ok`, so a claim check before that sees the provider's own release, never
    /// the end of a dead runner's hold (R1 H3-8).
    fn gated(&self, mut config: Value) -> (Value, PathBuf) {
        let n = self.started.get() + 1;
        self.started.set(n);
        let exit = self.path(&format!("exit-{n}"));
        config["exitGate"] = json!(exit);
        (config, exit)
    }

    fn harness(&self, config: Value, cwd: &Path) -> Harness {
        let (config, exit) = self.gated(config);
        let mut h = Harness::spawn(self.node_command(&config, cwd));
        h.exit = Some(exit);
        h
    }
}

/// What the `hostler` wrapper changes (`Lab::wrapper`).
#[derive(Clone, Copy)]
enum Wrap {
    /// Nothing: it only logs.
    Plain,
    /// A hold's answer loses `agent_device_id`.
    Strip,
    /// A hold's answer is pretty-printed over several lines.
    Pretty,
    /// `release` ignores SIGTERM and hangs.
    HangRelease,
    /// `release` prints a line with the UDID and fails without an answer.
    FailRelease,
    /// A hold prints its claim and then never exits: it ignores SIGTERM, and a grandchild keeps
    /// its stdout open after it is killed.
    LateClaim,
}

/// A running harness and its events.
struct Harness {
    child: Child,
    events: Receiver<Value>,
    /// Created by `exits_ok` to let the harness exit.
    exit: Option<PathBuf>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        // A failed test: never leave node behind its exit gate.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Harness {
    fn spawn(mut c: Command) -> Harness {
        let mut child = c.spawn().unwrap();
        let events = read_events(child.stdout.take().unwrap());
        Harness {
            child,
            events,
            exit: None,
        }
    }

    /// The next event named `name`, skipping log lines; panics with stderr after `LIMIT`.
    fn event(&mut self, name: &str) -> Value {
        self.next(name, |e| e["event"] == name)
    }

    /// The next event `matches` takes; panics with stderr after `LIMIT`.
    fn next(&mut self, what: &str, mut matches: impl FnMut(&Value) -> bool) -> Value {
        let deadline = Instant::now() + LIMIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(e) if matches(&e) => return e,
                Ok(_) => {}
                Err(_) => {
                    let _ = self.child.kill();
                    let mut err = String::new();
                    if let Some(mut s) = self.child.stderr.take() {
                        let _ = std::io::Read::read_to_string(&mut s, &mut err);
                    }
                    panic!("no {what} event from the harness; stderr: {err}");
                }
            }
        }
    }

    /// Every event up to and including the next one named `name`; panics after `LIMIT`.
    fn collect(&mut self, name: &str) -> Vec<Value> {
        let mut all = Vec::new();
        let last = self.next(name, |e| {
            all.push(e.clone());
            e["event"] == name
        });
        drop(last);
        all
    }

    fn exits_ok(mut self) {
        if let Some(exit) = self.exit.take() {
            open(&exit);
        }
        let deadline = Instant::now() + LIMIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "the harness did not exit");
            std::thread::sleep(Duration::from_millis(50));
        }
        let status = self.child.wait().unwrap();
        let mut err = String::new();
        if let Some(mut s) = self.child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut s, &mut err);
        }
        assert!(status.success(), "harness: {err}");
    }
}

fn read_events(stdout: ChildStdout) -> Receiver<Value> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let event: Value = serde_json::from_str(&line)
                .unwrap_or_else(|_| json!({"event": "text", "line": line}));
            if tx.send(event).is_err() {
                return;
            }
        }
    });
    rx
}

fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    done()
}

fn open(gate: &Path) {
    std::fs::write(gate, "").unwrap();
}

fn leases(acquired: &Value) -> Vec<Value> {
    acquired["leases"].as_array().unwrap().clone()
}

fn errors(event: &Value) -> Vec<Value> {
    event["errors"].as_array().unwrap().clone()
}

/// The one failed acquire's error.
fn only_error(acquired: &Value) -> Value {
    assert!(leases(acquired).is_empty(), "{acquired}");
    let errors = errors(acquired);
    assert_eq!(errors.len(), 1, "{acquired}");
    errors[0].clone()
}

fn device_id(lease: &Value) -> String {
    lease["deviceId"].as_str().unwrap().to_owned()
}

fn simulators(sims: &[&str]) -> Vec<(&'static str, &'static str, bool)> {
    let all = [
        (SIM_A, "iPhone 17 Pro", true),
        (SIM_B, "iPhone 17 Pro Max", true),
        (SIM_C, "iPhone 17", true),
        (SIM_AIR, "iPhone Air", false),
    ];
    all.into_iter().filter(|s| sims.contains(&s.0)).collect()
}

// --- The contract ---------------------------------------------------------------------------

#[test]
fn e2e_provider_file_parses() {
    let Some(node) = node() else { return };
    let out = Command::new(node)
        .arg("--check")
        .arg(provider_file())
        .output()
        .unwrap();
    assert!(out.status.success(), "node --check: {}", stderr(&out));
}

/// Two slots at once get two simulators, each lease is `{id, deviceId: <UDID>, client: {}}`
/// with no `device`, each hold is bound to the runner, and `release` frees them (twice is fine).
#[test]
fn e2e_provider_contract() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A, SIM_B])) else {
        return;
    };
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": BIN}, "platform": "ios", "slots": 2,
               "projectRoot": repo, "releaseGate": gate, "releaseTimes": 2}),
        &repo,
    );
    let start = h.event("start");
    assert_eq!(start["name"], "hostler");
    let node_pid = start["pid"].as_u64().unwrap() as u32;
    let acquired = h.event("acquired");
    assert!(errors(&acquired).is_empty(), "{acquired}");
    let leases = leases(&acquired);
    assert_eq!(leases.len(), 2, "{acquired}");
    let mut ids: Vec<String> = leases.iter().map(device_id).collect();
    ids.sort();
    assert_eq!(ids, [SIM_A, SIM_B], "two simulators, by UDID");
    for lease in &leases {
        let mut keys: Vec<&str> = lease.as_object().unwrap().keys().map(|k| &**k).collect();
        keys.sort();
        assert_eq!(
            keys,
            ["client", "deviceId", "hostler", "id"],
            "no device field: {lease}"
        );
        assert_eq!(lease["client"], json!({}));
        let udid = device_id(lease);
        assert_eq!(lease["hostler"], lab.sim_facts(&udid, lease), "{lease}");
        let claims = lab.claims_on(&sim_id(&udid));
        assert_eq!(claims.len(), 1, "{claims:?}");
        let claim = &claims[0];
        assert_eq!(claim.id, lease["id"].as_str().unwrap());
        assert_eq!(claim.kind, ClaimKind::Hold);
        match &claim.binding {
            Some(HoldBinding::Process { holder }) => {
                assert_eq!(holder.pid, node_pid, "bound to the runner (--while-parent)");
            }
            other => panic!("not process-bound: {other:?}"),
        }
    }
    open(&gate);
    let released = h.event("released");
    assert!(errors(&released).is_empty(), "{released}");
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// An acquire that waits behind another workspace's hold is aborted: the hold command is
/// stopped, its request withdrawn, and `acquire` throws an `AbortError`.
#[cfg(unix)]
#[test]
fn abort_before_grant_withdraws() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let other = lab.repo("other");
    let out = lab
        .home
        .hostler()
        .args([
            "hold",
            "device",
            "auto:ios:simulator",
            "--ttl",
            "30",
            "--json",
        ])
        .current_dir(&other)
        .env_remove("HOSTLER_CLAIM_TOKENS")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let repo = lab.repo("app");
    let gate = lab.path("abort");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo, "abortGate": gate}),
        &repo,
    );
    assert!(
        wait_for(LIMIT, || lab.waiting() == 1),
        "the provider's hold never waited"
    );
    open(&gate);
    let acquired = h.event("acquired");
    let error = only_error(&acquired);
    assert_eq!(error["name"], "AbortError", "{acquired}");
    h.exits_ok();
    assert_eq!(lab.waiting(), 0, "the waiting request was withdrawn");
    assert_eq!(
        lab.claims_on(&sim_id(SIM_A)).len(),
        1,
        "only the other hold"
    );
}

/// Aborted once the claim has arrived: the provider releases it itself, then throws.
#[test]
fn abort_after_grant_self_releases() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo, "onGrant": "abort"}),
        &repo,
    );
    let acquired = h.event("acquired");
    let error = only_error(&acquired);
    assert_eq!(error["name"], "AbortError", "{acquired}");
    // Released before `acquire` threw: the hold is bound to node, which still runs.
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// Anything that throws after the claim arrived (here the run's `log`) releases it first.
#[test]
fn error_after_grant_self_releases() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo, "onGrant": "throw"}),
        &repo,
    );
    let acquired = h.event("acquired");
    let error = only_error(&acquired);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("the log failed"),
        "{acquired}"
    );
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// `boot: true` passes `--boot`: a shut-down simulator is booted and leased.
#[cfg(unix)]
#[test]
fn boot_option_passes_boot() {
    let Some(lab) = Lab::new(|tools| {
        let mut script = sims_script(tools, &simulators(&[SIM_AIR]));
        // `simctl boot` boots it: discovery lists it booted from then on.
        let booted = tools.file(
            "simctl-booted.json",
            simctl(&[(SIM_AIR, "iPhone Air", true)]),
        );
        let mut after = script.clone();
        after[1]["stdout_file"] = json!(booted);
        script.as_array_mut().unwrap().insert(
            0,
            json!({"tool": "xcrun", "args_prefix": ["simctl", "boot", SIM_AIR],
                              "then_write": after}),
        );
        script
    }) else {
        return;
    };
    lab.register(SIM_AIR, &sim_id(SIM_AIR));
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "boot": true, "hostler": lab.wrapper(Wrap::Plain)},
               "platform": "ios", "projectRoot": repo, "releaseGate": gate}),
        &repo,
    );
    let acquired = h.event("acquired");
    let leases = leases(&acquired);
    assert_eq!(leases.len(), 1, "{acquired}");
    assert_eq!(device_id(&leases[0]), SIM_AIR);
    assert_eq!(lab.calls_of("xcrun", &["simctl", "boot", SIM_AIR]), 1);
    let hold = &lab.wrapped()[0].2;
    assert!(
        hold.starts_with("hold device auto:ios:simulator ") && hold.contains(" --boot"),
        "{hold}"
    );
    open(&gate);
    assert!(errors(&h.event("released")).is_empty());
    h.exits_ok();
}

/// Hold and every release run in the request's `projectRoot`, whatever the runner's cwd (a
/// repeated release too); a `projectRoot` outside any checkout is the CLI's refusal, thrown with
/// its message.
#[cfg(unix)]
#[test]
fn cwd_is_project_root() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let repo = lab.repo("app");
    let elsewhere = lab.path("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let elsewhere = std::fs::canonicalize(elsewhere).unwrap();
    let gate = lab.path("release");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": lab.wrapper(Wrap::Plain)},
               "platform": "ios", "projectRoot": repo, "releaseGate": gate, "releaseTimes": 2}),
        &elsewhere,
    );
    let acquired = h.event("acquired");
    assert_eq!(leases(&acquired).len(), 1, "{acquired}");
    open(&gate);
    assert!(errors(&h.event("released")).is_empty());
    h.exits_ok();
    // Released twice (R1-2): the second one too runs in the project root, and succeeds.
    let wrapped = lab.wrapped();
    assert_eq!(wrapped.len(), 3, "{wrapped:?}");
    assert!(wrapped[0].2.starts_with("hold "), "{wrapped:?}");
    assert!(wrapped[1].2.starts_with("release "), "{wrapped:?}");
    assert_eq!(wrapped[1].2, wrapped[2].2, "{wrapped:?}");
    for (cwd, _, _) in &wrapped {
        assert_eq!(Path::new(cwd), repo, "{wrapped:?}");
    }

    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": BIN}, "platform": "ios",
               "projectRoot": elsewhere}),
        &repo,
    );
    let error = only_error(&h.event("acquired"));
    assert_eq!(error["code"], "not_in_project", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("is not inside a git checkout"),
        "{error}"
    );
    h.exits_ok();
}

/// P2-8: `--boot` of an AVD answers with the emulator's `emulator-N`, agent-device's id.
#[test]
fn android_emulator_with_boot_gets_the_emulator_serial() {
    let Some(lab) = Lab::new(|_| avd_script(false)) else {
        return;
    };
    lab.register("Pixel_9", AVD_ID);
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let mut h = lab.harness(
        json!({"options": {"kind": "emulator", "boot": true, "hostler": BIN},
               "platform": "android", "projectRoot": repo, "releaseGate": gate}),
        &repo,
    );
    assert!(
        wait_for(LIMIT, || lab.calls_of("emulator", &["-avd"]) > 0),
        "no emulator -avd call: {:?}",
        lab.tools.calls()
    );
    lab.tools.script(avd_script(true));
    let acquired = h.event("acquired");
    let leases = leases(&acquired);
    assert_eq!(leases.len(), 1, "{acquired}");
    assert_eq!(device_id(&leases[0]), EMULATOR);
    // R1 H3-6: an AVD's hardware id is its AVD name; the 7-line identity has no manufacturer.
    assert_eq!(
        leases[0]["hostler"],
        json!({"claim": leases[0]["id"], "alias": lab.alias_of(AVD_ID), "hardware_id": "Pixel_9",
               "resource": AVD_ID, "platform": "android", "kind": "emulator",
               "transport_kind": "emulator", "transport": EMULATOR, "manufacturer": null}),
        "{acquired}"
    );
    assert_eq!(lab.claims_on(AVD_ID).len(), 1);
    open(&gate);
    assert!(errors(&h.event("released")).is_empty());
    assert!(lab.claims_on(AVD_ID).is_empty());
    h.exits_ok();
}

/// P2-6: inside `hostler run --device`, the provider drops `HOSTLER_CLAIM_TOKENS` and its
/// distinct holds take the other simulators, never the run's.
#[cfg(unix)]
#[test]
fn inside_an_enclosing_device_run_slots_get_distinct_devices() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A, SIM_B, SIM_C])) else {
        return;
    };
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let (config, exit) = lab.gated(
        json!({"options": {"kind": "simulator", "hostler": lab.wrapper(Wrap::Plain)},
               "platform": "ios", "slots": 2, "projectRoot": repo, "releaseGate": gate}),
    );
    let inner = lab.node_command(&config, &repo);
    let mut c = lab.home.hostler();
    c.args(["run", "--device", "auto:ios:simulator", "--"])
        .arg(inner.get_program())
        .args(inner.get_args())
        .envs(lab.env.iter().map(|(k, v)| (k, v)))
        .env("HB", BIN)
        .env_remove("HOSTLER_CLAIM_TOKENS")
        .current_dir(&repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut h = Harness::spawn(c);
    h.exit = Some(exit);
    assert_eq!(
        h.event("start")["tokens"],
        true,
        "the run exported its token"
    );
    let acquired = h.event("acquired");
    let leases = leases(&acquired);
    assert_eq!(leases.len(), 2, "{acquired}");
    let run_lease: Vec<Claim> = lab
        .all_claims()
        .into_iter()
        .filter(|c| c.kind == ClaimKind::Lease)
        .collect();
    assert_eq!(run_lease.len(), 1, "{run_lease:?}");
    let run_device = run_lease[0]
        .resource
        .id
        .0
        .trim_start_matches("device:ios:")
        .to_owned();
    let mut ids: Vec<String> = leases.iter().map(device_id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 2, "two distinct devices: {ids:?}");
    assert!(!ids.contains(&run_device), "never the run's {run_device}");
    for (_, tokens, args) in lab.wrapped() {
        assert!(!tokens, "HOSTLER_CLAIM_TOKENS reached `hostler {args}`");
    }
    open(&gate);
    assert!(errors(&h.event("released")).is_empty());
    // The provider's holds are released; the run's lease ends with the run.
    let left: Vec<String> = lab.all_claims().into_iter().map(|c| c.id).collect();
    assert_eq!(left, [run_lease[0].id.clone()]);
    h.exits_ok();
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
}

/// P2-8: a claim whose device has no `agent_device_id` is released at once and refused.
#[cfg(unix)]
#[test]
fn lease_without_agent_device_id_is_released_and_refused() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": lab.wrapper(Wrap::Strip)},
               "platform": "ios", "projectRoot": repo}),
        &repo,
    );
    let error = only_error(&h.event("acquired"));
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("agent_device_id"),
        "{error}"
    );
    let wrapped = lab.wrapped();
    assert_eq!(wrapped.len(), 2, "hold, then its release: {wrapped:?}");
    assert!(wrapped[1].2.starts_with("release "), "{wrapped:?}");
    // The hold was bound to node (still running), so only the release ended it.
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// R1-1: a self-release whose `hostler release` ignores SIGTERM and hangs is killed, and the
/// acquire rejects within 10 s of the grant (bound 15 s under load), naming the manual release.
#[cfg(unix)]
#[test]
fn self_release_is_bounded_when_release_hangs() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": lab.wrapper(Wrap::HangRelease)},
               "platform": "ios", "projectRoot": repo, "onGrant": "throw"}),
        &repo,
    );
    let grant = h.next("the grant line", |e| {
        e["event"] == "log"
            && e["line"]
                .as_str()
                .is_some_and(|l| l.starts_with("holding "))
    });
    let granted = Instant::now();
    // The claim id from the grant line: once the acquire rejects, the harness exits with no
    // lease, and the service may end the claim of its dead owner before it is looked up.
    let line = grant["line"].as_str().unwrap();
    let id = line.rsplit(" as ").next().unwrap().trim().to_string();
    let acquired = h.event("acquired");
    let took = granted.elapsed();
    assert!(took < Duration::from_secs(15), "took {took:?}");
    assert!(
        took >= Duration::from_secs(7),
        "the release never hung: {took:?}"
    );
    let error = only_error(&acquired);
    // R1 H3-3: the reporter's own error stays out of the message (it is in `errors`).
    assert_eq!(
        error["message"],
        format!(
            "hostler: the acquire failed after the grant; releasing hold {id} also failed: \
             hostler: hostler release {id} did not finish in time (hostler release {id})"
        ),
        "{error}"
    );
    // The hung release was killed, not left running.
    let pid = std::fs::read_to_string(lab.path("release.pid")).unwrap();
    let alive = Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(!alive, "the release {pid} still runs");
    h.exits_ok();
}

/// R1-3: an envelope printed over several lines is still read.
#[cfg(unix)]
#[test]
fn multiline_envelope_is_parsed() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": lab.wrapper(Wrap::Pretty)},
               "platform": "ios", "projectRoot": repo}),
        &repo,
    );
    let acquired = h.event("acquired");
    let leases = leases(&acquired);
    assert_eq!(leases.len(), 1, "{acquired}");
    assert_eq!(device_id(&leases[0]), SIM_A);
    assert!(errors(&h.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// R2-1, R3-1: an aborted hold that printed its claim but ignores SIGTERM is killed after its
/// grace while a grandchild still holds its stdout; the claim already in the pipe is read and
/// released, the acquire rejects, and the grandchild never stalls it past the bound.
#[cfg(unix)]
#[test]
fn claim_printed_at_the_kill_is_drained_and_released() {
    let Some(lab) = Lab::sims(&simulators(&[SIM_A])) else {
        return;
    };
    let repo = lab.repo("app");
    let gate = lab.path("abort");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": lab.wrapper(Wrap::LateClaim),
                           "_holdKillGraceMs": 1000},
               "platform": "ios", "projectRoot": repo, "abortGate": gate}),
        &repo,
    );
    // The claim is in the pipe before the abort: nothing below depends on scheduling.
    assert!(
        wait_for(LIMIT, || lab.path("printed").exists()),
        "the wrapped hold never printed its claim"
    );
    assert_eq!(lab.claims_on(&sim_id(SIM_A)).len(), 1);
    let opened = Instant::now();
    open(&gate);
    let acquired = h.event("acquired");
    let took = opened.elapsed();
    let error = only_error(&acquired);
    assert_eq!(error["name"], "AbortError", "{acquired}");
    // The 1 s grace, then at most 1.3 s to settle with the pipe held, then the self-release.
    assert!(
        took >= Duration::from_secs(1),
        "the grace was skipped: {took:?}"
    );
    assert!(took < Duration::from_secs(15), "took {took:?}");
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    let wrapped = lab.wrapped();
    assert!(
        wrapped
            .iter()
            .any(|(_, _, args)| args.starts_with("release ")),
        "{wrapped:?}"
    );
    h.exits_ok();
    let holder = std::fs::read_to_string(lab.path("holder.pid")).unwrap();
    // It ignores SIGTERM, as the wrapper does.
    let _ = Command::new("kill").args(["-9", holder.trim()]).status();
}

// --- P8a H3: a named device, the lease's facts, `afterAcquire` ------------------------------

/// Two simulators with aliases that rank `a-max` (SIM_B) before `b-pro` (SIM_A).
fn named_sims() -> Option<Lab> {
    let lab = Lab::new(|tools| sims_script(tools, &simulators(&[SIM_A, SIM_B])))?;
    lab.register_as(SIM_A, &sim_id(SIM_A), Some("b-pro"), false);
    lab.register_as(SIM_B, &sim_id(SIM_B), Some("a-max"), false);
    Some(lab)
}

fn the_lease(acquired: &Value) -> Value {
    assert!(errors(acquired).is_empty(), "{acquired}");
    let leases = leases(acquired);
    assert_eq!(leases.len(), 1, "{acquired}");
    leases[0].clone()
}

/// The provider's error for an abort.
const ABORTED: &str = "hostler: the device request was withdrawn (aborted)";

fn assert_aborted(error: &Value) {
    assert_eq!(error["name"], "AbortError", "{error}");
    assert_eq!(error["message"], ABORTED, "{error}");
}

/// The `log` lines among `events`.
fn log_lines(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|e| e["event"] == "log")
        .map(|e| e["line"].as_str().unwrap().to_owned())
        .collect()
}

/// None of `events` (logs, errors, recoveries, leases aside) holds any of `secrets`.
fn assert_never_shown(events: &[Value], secrets: &[&str]) {
    for e in events {
        let shown = match e["event"].as_str() {
            Some("log") => e["line"].to_string(),
            Some("acquired") => e["errors"].to_string(),
            Some("released") => e["errors"].to_string(),
            _ => continue,
        };
        for secret in secrets {
            assert!(!shown.contains(secret), "{secret} shown: {e}");
        }
    }
}

/// A named device is held by its alias, not by rank (the hook sees the lease with its facts and
/// sets `client.stateDir`); an `auto` acquire of the same workspace then takes the other one.
/// Progress names the device by its alias and the claim id, never by its UDID.
#[cfg(unix)]
#[test]
fn named_device_and_auto() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let state_dir = lab.path("ad-pro");
    let named_gate = lab.path("release-named");
    let mut named = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": lab.wrapper(Wrap::Plain)},
               "platform": "ios", "projectRoot": repo, "releaseGate": named_gate,
               "afterAcquire": "stateDir", "stateDir": state_dir}),
        &repo,
    );
    let mut events = named.collect("acquired");
    let hook = events
        .iter()
        .find(|e| e["event"] == "hook")
        .unwrap()
        .clone();
    let lease = the_lease(events.last().unwrap());
    assert_eq!(device_id(&lease), SIM_A, "the name, not the rank: {lease}");
    let facts = lab.sim_facts(SIM_A, &lease);
    assert_eq!(facts["alias"], "b-pro");
    assert_eq!(lease["hostler"], facts, "{lease}");
    assert_eq!(lease["client"], json!({"stateDir": state_dir}), "{lease}");
    // The hook got the lease before it changed it.
    assert_eq!(
        hook["lease"],
        json!({"id": lease["id"], "deviceId": SIM_A, "client": {}, "hostler": facts}),
        "{hook}"
    );
    assert!(
        log_lines(&events).contains(&format!(
            "holding device b-pro as {}",
            lease["id"].as_str().unwrap()
        )),
        "{events:?}"
    );
    let wrapped = lab.wrapped();
    assert_eq!(
        wrapped[0].2, "hold device b-pro --distinct --while-parent --json",
        "{wrapped:?}"
    );

    let auto_gate = lab.path("release-auto");
    let mut auto = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo, "releaseGate": auto_gate}),
        &repo,
    );
    let lease = the_lease(&auto.event("acquired"));
    assert_eq!(device_id(&lease), SIM_B, "{lease}");
    assert_eq!(lease["hostler"], lab.sim_facts(SIM_B, &lease), "{lease}");
    assert_eq!(lease["hostler"]["alias"], "a-max");
    assert_eq!(lab.all_claims().len(), 2);

    open(&named_gate);
    open(&auto_gate);
    events.extend(named.collect("released"));
    assert!(errors(events.last().unwrap()).is_empty());
    assert!(errors(&auto.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    assert_never_shown(&events, &[SIM_A, &sim_id(SIM_A)]);
    named.exits_ok();
    auto.exits_ok();
}

/// A device named by its id works too; a named device of another platform than the target's is
/// released at once and refused, and the hook never runs.
#[test]
fn named_by_id_and_a_platform_mismatch() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"device": sim_id(SIM_A), "hostler": BIN}, "platform": "android",
               "projectRoot": repo, "afterAcquire": "throw"}),
        &repo,
    );
    let events = h.collect("acquired");
    assert!(!events.iter().any(|e| e["event"] == "hook"), "{events:?}");
    let error = only_error(events.last().unwrap());
    assert_eq!(
        error["message"],
        "hostler: device b-pro is an ios device, not android; the hold was released",
        "{error}"
    );
    // Released by the provider while its runner (the hold's parent) still runs.
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    assert_never_shown(&events, &[SIM_A]);
    h.exits_ok();

    let mut h = lab.harness(
        json!({"options": {"device": sim_id(SIM_A), "hostler": BIN}, "platform": "ios",
               "projectRoot": repo}),
        &repo,
    );
    let lease = the_lease(&h.event("acquired"));
    assert_eq!(device_id(&lease), SIM_A);
    assert_eq!(lease["hostler"], lab.sim_facts(SIM_A, &lease), "{lease}");
    assert!(errors(&h.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// R1 H3-4: a provider `platform` that is not the target's is refused before anything is
/// spawned, so the hook never runs, even for a named device of the provider's platform.
#[cfg(unix)]
#[test]
fn a_conflicting_platform_override_is_refused_before_the_hold() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"platform": "ios", "device": "b-pro",
                           "hostler": lab.wrapper(Wrap::Plain)},
               "platform": "android", "projectRoot": repo, "afterAcquire": "throw"}),
        &repo,
    );
    let events = h.collect("acquired");
    assert!(!events.iter().any(|e| e["event"] == "hook"), "{events:?}");
    assert_eq!(
        only_error(events.last().unwrap()),
        json!({"name": "Error",
               "message": "hostler: the provider's platform ios is not the target's android; \
                           nothing was held"})
    );
    assert!(
        lab.wrapped().is_empty(),
        "nothing spawned: {:?}",
        lab.wrapped()
    );
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// Bad options fail at `hostlerProvider(…)`, before any hold. A name that only starts with
/// `auto` is a name.
#[test]
fn options_are_checked() {
    let Some(node) = node() else { return };
    let script = r#"
const { pathToFileURL } = await import('node:url');
const { hostlerProvider } = await import(pathToFileURL(process.argv[1]).href);
const messages = [];
for (const options of [{ device: '' }, { device: 'auto' }, { device: 'auto:android' },
                       { device: 'auto:ios:simulator' }, { device: 'autobahn' },
                       { device: 'a', kind: 'simulator' }, { afterAcquire: 1 }]) {
  try { hostlerProvider(options); messages.push('accepted'); } catch (e) { messages.push(`${e.name}: ${e.message}`); }
}
console.log(JSON.stringify(messages));
"#;
    let out = Command::new(node)
        .args(["--input-type=module", "-e", script])
        .arg(provider_file())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let messages: Value = serde_json::from_slice(&out.stdout).unwrap();
    let auto = "TypeError: hostlerProvider: `device` names one device, never auto: for a device \
                aliased auto, name it by its resource id (hostler devices list); for any free \
                device, leave `device` out";
    assert_eq!(
        messages,
        json!([
            "TypeError: hostlerProvider: `device` is a device alias or id",
            auto,
            auto,
            auto,
            "accepted",
            "TypeError: hostlerProvider: `device` names one device; leave out `kind`",
            "TypeError: hostlerProvider: `afterAcquire` is a function (lease, req) => void",
        ])
    );
}

/// Aborted while it waits for a named device another workspace holds: withdrawn. Aborted at the
/// grant: released by the provider. After both, the device is free and a plain acquire gets it.
#[cfg(unix)]
#[test]
fn named_abort_mid_acquire_and_release_after_abort() {
    let Some(lab) = named_sims() else { return };
    let other = lab.repo("other");
    let out = lab
        .home
        .hostler()
        .args(["hold", "device", "b-pro", "--ttl", "30", "--json"])
        .current_dir(&other)
        .env_remove("HOSTLER_CLAIM_TOKENS")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let held: Value = serde_json::from_slice(&out.stdout).unwrap();
    let held = held["data"]["id"].as_str().unwrap().to_owned();
    let repo = lab.repo("app");
    let gate = lab.path("abort");
    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo, "abortGate": gate}),
        &repo,
    );
    assert!(
        wait_for(LIMIT, || lab.waiting() == 1),
        "the provider's hold never waited"
    );
    open(&gate);
    assert_aborted(&only_error(&h.event("acquired")));
    assert!(
        wait_for(LIMIT, || lab.waiting() == 0),
        "the waiting request was withdrawn"
    );
    let ids: Vec<String> = lab.all_claims().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, [held.as_str()], "only the other workspace's hold");
    h.exits_ok();
    let out = lab
        .home
        .hostler()
        .args(["release", &held])
        .current_dir(&other)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));

    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo, "onGrant": "abort"}),
        &repo,
    );
    assert_aborted(&only_error(&h.event("acquired")));
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();

    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo}),
        &repo,
    );
    assert_eq!(device_id(&the_lease(&h.event("acquired"))), SIM_A);
    assert!(errors(&h.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// `afterAcquire` with `mode` on a named device (R1 H3-8, no race with the cleanup): the hook
/// says `hook` and waits at its gate; the claim is checked live; then the gate (and with `abort`
/// the abort gate) opens. The acquire rejects, and the claim is gone while the runner still runs.
/// Returns the events and the time from the gate to the rejection.
fn hook_fails(mode: &str, abort: bool, extra: Value) -> Option<(Vec<Value>, Duration)> {
    hook_fails_then(mode, abort, extra, None)
}

/// `hook_fails`, then (node still running) the events up to the next one named `then`.
fn hook_fails_then(
    mode: &str,
    abort: bool,
    extra: Value,
    then: Option<&str>,
) -> Option<(Vec<Value>, Duration)> {
    let lab = named_sims()?;
    let repo = lab.repo("app");
    let gate = lab.path("abort");
    let hook_gate = lab.path("hook");
    // For the `env` hooks: a file, not a home; a client pointed at it fails and starts nothing.
    let elsewhere = lab.path("not-a-home");
    std::fs::write(&elsewhere, "").unwrap();
    let mut config = json!({"options": {"device": "b-pro", "hostler": BIN}, "platform": "ios",
                            "projectRoot": repo, "afterAcquire": mode, "abortGate": gate,
                            "hookGate": hook_gate, "elsewhere": elsewhere});
    config
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let mut h = lab.harness(config, &repo);
    let mut events = h.collect("hook");
    let hook = events.last().unwrap().clone();
    assert_eq!(hook["lease"]["deviceId"], SIM_A, "{hook}");
    let claims = lab.all_claims();
    assert_eq!(claims.len(), 1, "held while the hook runs: {claims:?}");
    assert_eq!(claims[0].id, hook["lease"]["id"].as_str().unwrap());
    let opened = Instant::now();
    open(&hook_gate);
    if abort {
        open(&gate);
    }
    events.extend(h.collect("acquired"));
    let took = opened.elapsed();
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    // `then` may come before or after the rejection (the self-release takes its time).
    if let Some(then) = then.filter(|t| !events.iter().any(|e| e["event"] == *t)) {
        events.extend(h.collect(then));
    }
    h.exits_ok();
    Some((events, took))
}

fn the_error(events: &[Value]) -> Value {
    only_error(events.last().unwrap())
}

#[test]
fn after_acquire_that_throws_releases_and_rethrows() {
    let Some((events, _)) = hook_fails("throw", false, json!({})) else {
        return;
    };
    assert_eq!(
        the_error(&events),
        json!({"name": "Error", "message": "preflight failed"}),
        "the hook's own error"
    );
}

#[test]
fn after_acquire_that_is_aborted_releases_and_rethrows() {
    let Some((events, _)) = hook_fails("abort", true, json!({})) else {
        return;
    };
    assert_aborted(&the_error(&events));
}

/// A hook that ignores the abort and never ends does not hold the acquire: it rejects at the
/// abort and the self-release (bounded at 10 s; 20 s under load).
#[test]
fn after_acquire_that_is_slow_is_bounded_by_the_abort() {
    let Some((events, took)) = hook_fails("slow", true, json!({})) else {
        return;
    };
    assert_aborted(&the_error(&events));
    assert!(took < Duration::from_secs(20), "took {took:?}");
}

/// R1 H3-7, the README's pattern: a preflight that resolves after the abort checks the signal
/// and starts no watcher; its late rejection does not crash the runner (`exits_ok`).
#[test]
fn after_acquire_preflight_resolving_after_the_abort_starts_no_watcher() {
    let Some((events, _)) = hook_fails_then("late", true, json!({}), Some("watcher")) else {
        return;
    };
    let acquired = events.iter().find(|e| e["event"] == "acquired").unwrap();
    assert_aborted(&only_error(acquired));
    let watcher: Vec<&Value> = events.iter().filter(|e| e["event"] == "watcher").collect();
    assert_eq!(watcher, [&json!({"event": "watcher", "started": false})]);
}

/// R1 H3-1: a hook that adds a `device` (e2e would select by it) is refused; the claim is
/// released.
#[test]
fn after_acquire_that_adds_a_device_is_refused() {
    let Some((events, _)) = hook_fails("device", false, json!({})) else {
        return;
    };
    assert_eq!(
        the_error(&events),
        json!({"name": "Error",
               "message": "hostler: afterAcquire changed the lease's id, deviceId or device; \
                           only `client` may change. The hold was released"})
    );
}

/// R1 H3-1: two holds at once in one workspace; slot 1's hook copies slot 0's id and deviceId
/// over its lease. Slot 1 is refused and its own claim released; slot 0's claim is untouched
/// and its lease is released normally.
#[test]
fn a_hook_that_overwrites_identity_releases_only_its_own_claim() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let mut h = lab.harness(
        json!({"options": {"kind": "simulator", "hostler": BIN}, "platform": "ios", "slots": 2,
               "projectRoot": repo, "afterAcquire": "steal", "releaseGate": gate}),
        &repo,
    );
    let events = h.collect("acquired");
    let hooked = |slot: u64| -> Value {
        events
            .iter()
            .find(|e| e["event"] == "hook" && e["slot"] == slot)
            .unwrap()["lease"]
            .clone()
    };
    let (first, second) = (hooked(0), hooked(1));
    let acquired = events.last().unwrap();
    let leases = leases(acquired);
    assert_eq!(leases.len(), 1, "{acquired}");
    assert_eq!(leases[0]["id"], first["id"]);
    assert_eq!(leases[0]["deviceId"], first["deviceId"]);
    assert_eq!(
        errors(acquired),
        [json!({"name": "Error",
                "message": "hostler: afterAcquire changed the lease's id, deviceId or device; \
                            only `client` may change. The hold was released"})]
    );
    // Node still runs: only slot 0's claim is left, slot 1's was released by the provider.
    let ids: Vec<String> = lab.all_claims().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, [first["id"].as_str().unwrap()], "{second}");
    open(&gate);
    assert!(errors(&h.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// R1 H3-1: a hook that changes `req.projectRoot` and `req.env`, then throws: the self-release
/// runs in the original root without the injected variable, and the hook's error is rethrown.
#[cfg(unix)]
#[test]
fn a_hook_that_changes_the_request_and_throws_releases_in_the_original_root() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let elsewhere = lab.path("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": lab.wrapper(Wrap::Plain)},
               "platform": "ios", "projectRoot": repo, "afterAcquire": "reroot",
               "elsewhere": elsewhere}),
        &repo,
    );
    assert_eq!(
        only_error(&h.event("acquired")),
        json!({"name": "Error", "message": "preflight failed"})
    );
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    let wrapped = lab.wrapped();
    assert_eq!(wrapped.len(), 2, "{wrapped:?}");
    assert!(wrapped[1].2.starts_with("release "), "{wrapped:?}");
    for (cwd, tokens, _) in &wrapped {
        assert_eq!(Path::new(cwd), repo, "{wrapped:?}");
        assert!(!tokens, "{wrapped:?}");
    }
    h.exits_ok();
}

/// R1 H3-1: `release` of a lease this provider never acquired is refused before anything is
/// spawned; its own lease still releases.
#[cfg(unix)]
#[test]
fn release_of_a_foreign_lease_is_refused_unspawned() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": lab.wrapper(Wrap::Plain)},
               "platform": "ios", "projectRoot": repo, "releaseForeign": true}),
        &repo,
    );
    let lease = the_lease(&h.event("acquired"));
    assert_eq!(
        h.event("foreign")["error"],
        json!({"name": "Error",
               "message": "hostler: this provider did not acquire that lease; nothing was released"})
    );
    assert!(errors(&h.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    let releases: Vec<String> = lab
        .wrapped()
        .into_iter()
        .map(|(_, _, args)| args)
        .filter(|a| a.starts_with("release "))
        .collect();
    assert_eq!(
        releases,
        [format!("release {} --json", lease["id"].as_str().unwrap())]
    );
    h.exits_ok();
}

/// R1 H3-3: a selector hostler does not know (a synthetic serial) is never echoed: not in the
/// progress log, the message or the recovery; the code and exit code stay.
#[test]
fn an_unknown_named_device_is_not_echoed() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let sentinel = "SENTINEL0SERIAL01";
    let mut h = lab.harness(
        json!({"options": {"device": sentinel, "hostler": BIN}, "platform": "ios",
               "projectRoot": repo}),
        &repo,
    );
    let events = h.collect("acquired");
    let error = only_error(events.last().unwrap());
    assert_eq!(error["code"], "device_not_found", "{error}");
    assert_eq!(error["recovery"], "hostler devices list --all", "{error}");
    assert_eq!(
        error["message"],
        format!(
            "hostler: device_not_found (hostler exit {}): no device known to hostler matches \
             <device>. To fix: hostler devices list --all",
            error["exitCode"]
        ),
        "{error}"
    );
    assert_never_shown(&events, &[sentinel]);
    h.exits_ok();
}

/// R1 H3-3: a hook's error whose cleanup fails too. The displayed message holds neither the
/// hook's text nor the release's raw stderr; the release's progress line hides the UDID.
#[cfg(unix)]
#[test]
fn a_failed_cleanup_shows_no_project_text_or_identifiers() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let typed = "SENTINEL typed into the app";
    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": lab.wrapper(Wrap::FailRelease)},
               "platform": "ios", "projectRoot": repo, "afterAcquire": "throw",
               "hookError": typed}),
        &repo,
    );
    let events = h.collect("acquired");
    let id = events.iter().find(|e| e["event"] == "hook").unwrap()["lease"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        only_error(events.last().unwrap()),
        json!({"name": "AggregateError",
               "message": format!(
                   "hostler: the acquire failed after the grant; releasing hold {id} also \
                    failed: hostler: hostler release {id} failed (exit 1) without an answer; its \
                    output is in the progress log (hostler release {id})")})
    );
    assert!(
        log_lines(&events).contains(
            &"[hostler] agent-device session s1 is still open: agent-device close --session s1 \
              --platform ios --udid <device>"
                .to_owned()
        ),
        "{events:?}"
    );
    assert_never_shown(&events, &[SIM_A, "SENTINEL"]);
    // The failed release left the hold, bound to the runner: it ends with the runner.
    h.exits_ok();
    assert!(
        wait_for(LIMIT, || lab.all_claims().is_empty()),
        "{:?}",
        lab.all_claims()
    );
}

/// Two slots of two workspaces on one named device: the second waits, then gives up at
/// `maxWait` (0.1 min), with hostler's code in the message e2e shows.
#[test]
fn named_device_two_workspaces_second_waits_then_times_out() {
    let Some(lab) = named_sims() else { return };
    let other = lab.repo("other");
    let first_gate = lab.path("release-first");
    let mut first = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": BIN}, "platform": "ios",
               "projectRoot": other, "releaseGate": first_gate}),
        &other,
    );
    let held = the_lease(&first.event("acquired"));
    let repo = lab.repo("app");
    let started = Instant::now();
    let mut second = lab.harness(
        json!({"options": {"device": "b-pro", "maxWait": 0.1, "hostler": BIN},
               "platform": "ios", "projectRoot": repo}),
        &repo,
    );
    assert!(
        wait_for(LIMIT, || lab.waiting() == 1),
        "the second slot never waited"
    );
    let error = only_error(&second.event("acquired"));
    let took = started.elapsed();
    assert_eq!(
        error,
        json!({"name": "Error", "code": "queue_timeout", "exitCode": 75,
               "message": "hostler: queue_timeout (hostler exit 75): gave up after 6 s waiting \
                           for device <device>; the request was withdrawn"}),
    );
    assert!(took >= Duration::from_secs(6), "took {took:?}");
    assert_eq!(lab.waiting(), 0);
    let ids: Vec<String> = lab.all_claims().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, [held["id"].as_str().unwrap()], "only the first slot's");
    second.exits_ok();
    open(&first_gate);
    assert!(errors(&first.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    first.exits_ok();
}

/// Two `--distinct` slots of one workspace on one named device: one gets it, the other is
/// refused at once with `bad_request` (not after `maxWait`, 5 min).
#[test]
fn named_device_two_slots_one_workspace_second_refused() {
    let Some(lab) = named_sims() else { return };
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let started = Instant::now();
    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "maxWait": 5, "hostler": BIN}, "platform": "ios",
               "slots": 2, "projectRoot": repo, "releaseGate": gate}),
        &repo,
    );
    let acquired = h.event("acquired");
    let took = started.elapsed();
    assert!(took < Duration::from_secs(40), "took {took:?}");
    let leases = leases(&acquired);
    assert_eq!(leases.len(), 1, "{acquired}");
    assert_eq!(device_id(&leases[0]), SIM_A);
    assert_eq!(
        errors(&acquired),
        [
            json!({"name": "Error", "code": "bad_request", "exitCode": 2,
                "message": "hostler: bad_request (hostler exit 2): <device> is already claimed \
                            by this workspace; --distinct needs a resource it does not hold"})
        ],
    );
    open(&gate);
    assert!(errors(&h.event("released")).is_empty());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// The fake adb's listing: the phone on `serial` only.
fn phone_script(serial: &str) -> Value {
    json!([
        {"tool": "adb", "args_prefix": ["version"],
         "stdout": "Android Debug Bridge version 1.0.41\nVersion 35.0.2-12147458\n"},
        {"tool": "adb", "args_prefix": ["start-server"]},
        {"tool": "adb", "args_prefix": ["devices", "-l"],
         "stdout": format!("List of devices attached\n{serial}    device {}product:p model:SM_S937B \
                            device:d transport_id:1\n\n",
                           if serial == PHONE_USB { "usb:1-1 " } else { "" })},
        // The 8-line identity: empty qemu lines, then the manufacturer.
        {"tool": "adb", "args_prefix": ["-s", serial, "shell", IDENTITY],
         "stdout": format!("{PHONE_USB}\nSM-S937B\n15\n35\n\n\n\nsamsung\n")},
        {"tool": "xcrun", "args_prefix": ["simctl", "list", "devices"], "stdout": simctl(&[])},
    ])
}

/// `lease.hostler` of a physical phone on USB, then on Wi-Fi: the current transport's kind and
/// address, the hardware id and the manufacturer, exactly. Progress names it `galaxy`, never by
/// its serial or address.
#[test]
fn lease_facts_on_usb_and_wifi() {
    let Some(lab) = Lab::new(|_| phone_script(PHONE_USB)) else {
        return;
    };
    lab.register_as(PHONE_USB, PHONE_ID, Some("galaxy"), true);
    let repo = lab.repo("app");
    for (serial, transport_kind) in [(PHONE_USB, "usb"), (PHONE_WIFI, "wifi")] {
        lab.tools.script(phone_script(serial));
        lab.until(transport_kind, |s| {
            s.devices.iter().any(|d| {
                d.resource.0 == PHONE_ID
                    && d.connected
                    && d.manufacturer.as_deref() == Some("samsung")
                    && d.transports.len() == 1
                    && d.transports[0].address == serial
            })
        });
        let gate = lab.path(&format!("release-{transport_kind}"));
        let mut h = lab.harness(
            json!({"options": {"device": "galaxy", "hostler": BIN}, "platform": "android",
                   "projectRoot": repo, "releaseGate": gate}),
            &repo,
        );
        let mut events = h.collect("acquired");
        let lease = the_lease(events.last().unwrap());
        assert_eq!(device_id(&lease), serial, "{lease}");
        assert_eq!(
            lease["hostler"],
            json!({"claim": lease["id"], "alias": "galaxy", "hardware_id": PHONE_USB,
                   "resource": PHONE_ID, "platform": "android", "kind": "physical",
                   "transport_kind": transport_kind, "transport": serial,
                   "manufacturer": "samsung"}),
            "{lease}"
        );
        open(&gate);
        events.extend(h.collect("released"));
        assert!(errors(events.last().unwrap()).is_empty());
        assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
        assert_eq!(
            log_lines(&events)
                .iter()
                .filter(|l| l.starts_with("holding "))
                .collect::<Vec<_>>(),
            [&format!(
                "holding device galaxy as {}",
                lease["id"].as_str().unwrap()
            )]
        );
        assert_never_shown(&events, &[PHONE_USB, PHONE_WIFI]);
        h.exits_ok();
    }
}

// --- HR-4: the command environment is a snapshot; HR-5: forwarded lines hide identifiers -----

/// HR-4: a hook that points `req.env` and `process.env` (in place) at another home and throws:
/// the self-release still reaches this service and the claim is gone, the hook's error rethrown.
#[test]
fn a_hook_that_changes_the_environment_in_place_and_throws_releases_here() {
    let Some((events, _)) = hook_fails("envThrow", false, json!({})) else {
        return;
    };
    assert_eq!(
        the_error(&events),
        json!({"name": "Error", "message": "preflight failed"})
    );
}

/// HR-4: the same change by a hook that succeeds: the lease's normal release reaches this
/// service.
#[test]
fn a_hook_that_changes_the_environment_in_place_then_a_normal_release() {
    let Some(lab) = named_sims() else { return };
    let elsewhere = lab.path("not-a-home");
    std::fs::write(&elsewhere, "").unwrap();
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let mut h = lab.harness(
        json!({"options": {"device": "b-pro", "hostler": BIN}, "platform": "ios",
               "projectRoot": repo, "afterAcquire": "env", "elsewhere": elsewhere,
               "releaseGate": gate}),
        &repo,
    );
    let lease = the_lease(&h.event("acquired"));
    assert_eq!(device_id(&lease), SIM_A);
    assert_eq!(lab.all_claims().len(), 1);
    open(&gate);
    assert_eq!(errors(&h.event("released")), Vec::<Value>::new());
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

/// `device status --json` with one session per `(session, device id, kind, workspace)`, owned by
/// this test process (alive).
fn agent_status(sessions: &[(&str, &str, &str, &Path)]) -> String {
    let claims: Vec<Value> = sessions
        .iter()
        .map(|(session, id, kind, workspace)| {
            json!({
                "deviceKey": format!("local:android:none:{id}"),
                "classification": "live",
                "device": {"id": id, "kind": kind, "name": "a device", "platform": "android"},
                "owner": {"session": session, "workspace": workspace,
                          "stateDir": "/tmp/agent-device-state", "pid": std::process::id(),
                          "startTime": "Fri Jan  1 00:00:00 2100"}
            })
        })
        .collect();
    json!({"success": true, "data": {"claims": claims, "hiddenStaleClaims": 0}}).to_string()
}

/// `script` plus the fake agent-device's status (`status`) and version.
fn with_agent(tools: &FakeTools, mut script: Value, status: String) -> Value {
    let ad = tools.agent_device_script().to_str().unwrap().to_owned();
    let entries = script.as_array_mut().unwrap();
    entries
        .push(json!({"tool": "node", "args_prefix": [ad, "device", "status"], "stdout": status}));
    entries.push(json!({"tool": "node", "args_prefix": [ad, "--version"], "stdout": "0.21.46\n"}));
    script
}

/// HR-5: this workspace's own agent-device session on the only emulator; a distinct hold waits
/// for it, and hostler's waiting line suggests `agent-device close … --serial emulator-5554`.
/// Forwarded, that serial reads `<device>`, with auto selection and with the alias.
#[test]
fn own_session_wait_lines_hide_the_serial() {
    let Some(lab) =
        Lab::with_agent_device(|tools| with_agent(tools, avd_script(true), agent_status(&[])))
    else {
        return;
    };
    lab.register_as("Pixel_9", AVD_ID, Some("pix"), false);
    let repo = lab.repo("app");
    // A workspace already, so the session maps to it (its own session, not an unknown one).
    let ws = lab.home.workspace(&repo).unwrap().id;
    lab.tools.script(with_agent(
        &lab.tools,
        avd_script(true),
        agent_status(&[("s1", EMULATOR, "emulator", &repo)]),
    ));
    lab.until("our session on the AVD", |s| {
        s.devices.iter().any(|d| {
            d.resource.0 == AVD_ID
                && d.sessions.len() == 1
                && d.sessions[0].workspace_id.as_deref() == Some(ws.as_str())
        })
    });
    for options in [
        json!({"kind": "emulator", "maxWait": 0.1, "hostler": BIN}),
        json!({"device": "pix", "maxWait": 0.1, "hostler": BIN}),
    ] {
        let mut h = lab.harness(
            json!({"options": options, "platform": "android", "projectRoot": repo}),
            &repo,
        );
        let events = h.collect("acquired");
        let error = only_error(events.last().unwrap());
        assert_eq!(error["code"], "queue_timeout", "{error}");
        let close = "your own agent-device session s1; close it: agent-device close --session s1 \
                     --platform android --serial <device>";
        assert!(
            log_lines(&events).iter().any(|l| l.contains(close)),
            "{options}: {:?}",
            log_lines(&events)
        );
        assert_never_shown(&events, &[EMULATOR]);
        assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
        h.exits_ok();
    }
}

/// HR-5: held on USB; the phone then moves to Wi-Fi and this workspace opens an agent-device
/// session on the Wi-Fi address. The release warning suggests `--serial 192.0.2.10:5555`, a
/// transport the provider never saw: forwarded, it reads `<device>`.
#[test]
fn release_warning_with_a_changed_transport_hides_it() {
    let Some(lab) = Lab::with_agent_device(|tools| {
        with_agent(tools, phone_script(PHONE_USB), agent_status(&[]))
    }) else {
        return;
    };
    lab.register_as(PHONE_USB, PHONE_ID, Some("galaxy"), true);
    let repo = lab.repo("app");
    let gate = lab.path("release");
    let mut h = lab.harness(
        json!({"options": {"device": "galaxy", "hostler": BIN}, "platform": "android",
               "projectRoot": repo, "releaseGate": gate}),
        &repo,
    );
    let mut events = h.collect("acquired");
    let lease = the_lease(events.last().unwrap());
    assert_eq!(lease["hostler"]["transport"], PHONE_USB);
    lab.tools.script(with_agent(
        &lab.tools,
        phone_script(PHONE_WIFI),
        agent_status(&[("s1", PHONE_WIFI, "device", &repo)]),
    ));
    lab.until("our session on the phone over Wi-Fi", |s| {
        s.devices.iter().any(|d| {
            d.resource.0 == PHONE_ID
                && d.transports.len() == 1
                && d.transports[0].address == PHONE_WIFI
                && d.sessions.len() == 1
        })
    });
    open(&gate);
    events.extend(h.collect("released"));
    assert!(errors(events.last().unwrap()).is_empty(), "{events:?}");
    let warning = log_lines(&events)
        .into_iter()
        .find(|l| l.contains("agent-device session s1 is still open on galaxy"))
        .unwrap_or_else(|| panic!("no session warning: {events:?}"));
    assert!(
        warning.ends_with("--platform android --serial <device>"),
        "{warning}"
    );
    assert_never_shown(&events, &[PHONE_WIFI, PHONE_USB]);
    assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
    h.exits_ok();
}

// --- HR2-3: identifier arguments are scrubbed before the literals, which match whole tokens --

/// HR2-3: a phone (plain USB serial, no recognizable shape) carries this workspace's own session,
/// so a distinct hold of it by alias waits with `… --serial <serial>`. With the alias `s` (a
/// letter of `--serial`), `serial` (the flag's own word) and `agent` (inside `agent-device`), the
/// forwarded line keeps the flag and the words whole and hides the serial and the alias.
#[test]
fn an_alias_overlapping_a_flag_or_a_word_never_unmasks_the_serial() {
    let Some(lab) = Lab::with_agent_device(|tools| {
        with_agent(tools, phone_script(PHONE_USB), agent_status(&[]))
    }) else {
        return;
    };
    lab.register_as(PHONE_USB, PHONE_ID, Some("s"), true);
    let repo = lab.repo("app");
    let ws = lab.home.workspace(&repo).unwrap().id;
    lab.tools.script(with_agent(
        &lab.tools,
        phone_script(PHONE_USB),
        agent_status(&[("s1", PHONE_USB, "device", &repo)]),
    ));
    lab.until("our session on the phone", |s| {
        s.devices.iter().any(|d| {
            d.resource.0 == PHONE_ID
                && d.sessions.len() == 1
                && d.sessions[0].workspace_id.as_deref() == Some(ws.as_str())
        })
    });
    let mut current = "s".to_owned();
    for alias in ["s", "serial", "agent"] {
        if alias != current {
            lab.home
                .call(Request::DevicesRename {
                    device: current.clone(),
                    alias: alias.into(),
                    person: true,
                })
                .unwrap();
            current = alias.to_owned();
        }
        let mut h = lab.harness(
            json!({"options": {"device": alias, "maxWait": 0.1, "hostler": BIN},
                   "platform": "android", "projectRoot": repo}),
            &repo,
        );
        let events = h.collect("acquired");
        assert_eq!(
            only_error(events.last().unwrap())["code"],
            "queue_timeout",
            "{alias}"
        );
        let lines = log_lines(&events);
        let wait = "[hostler] Waiting for device <device>: held by agent-device: your own \
                    agent-device session s1; close it: agent-device close --session s1 --platform \
                    android --serial <device> (an external claim, ";
        assert!(
            lines.iter().any(|l| l.starts_with(wait)),
            "{alias}: {lines:?}"
        );
        // Words around the alias stay whole (`operator's`, not `operator'<device>`); a standalone
        // word equal to the alias is hidden like the alias (`An <device> uses` for `agent`).
        assert!(
            lines
                .iter()
                .any(|l| l.ends_with(" uses --force only with the operator's explicit permission.")),
            "{alias}: {lines:?}"
        );
        assert_never_shown(&events, &[PHONE_USB]);
        assert!(lab.all_claims().is_empty(), "{:?}", lab.all_claims());
        h.exits_ok();
    }
}
