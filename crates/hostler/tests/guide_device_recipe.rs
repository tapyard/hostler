//! P8a HR2-4: the devices guide's agent-device recipe, run exactly as written against the real
//! binary, a test service and the fake device tools, with a fake `agent-device` that only logs
//! its arguments. It drives the device only while the lease is on the pinned emulator: a refusal
//! (another workspace has it), a device lost between two actions, and an alias moved to another
//! device each issue no agent-device command.
//!
//! The recipe uses `hostler run --device` (one lease per action, pinned by `HOSTLER_DEVICE_ID`),
//! so there is no hold to expire mid-session; the "lost between two actions" case is the
//! equivalent: the next action stops.
//!
//! Debug builds only (as `tests/devices_virtual_only.rs`): a release build ignores the fake-tool
//! hooks, so this target would start a real service that finds the real SDK or Xcode and reads
//! real phones. Unix only: the recipe is a POSIX shell script.
#![cfg(all(unix, debug_assertions))]

mod common;
#[path = "common/fake_tools.rs"]
mod fake_tools;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use common::{BIN, Home, stderr, stdout};
use fake_tools::FakeTools;
use hostler::contract::claims::{
    ClaimOutcome, ClaimRelease, ClaimRequest, Purpose, ResourceId, Selector,
};
use hostler::contract::wire::Request;
use hostler::procs::{SysProcessTable, current_identity};
use serde_json::{Value, json};

const PHONE: &str = "SERIAL0001";
const EMULATOR: &str = "emulator-5554";
const AVD_ID: &str = "device:android:avd:Pixel_9";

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

/// The guide's Android recipe: the first `sh` block of "## agent-device sessions".
fn recipe() -> String {
    let devices = hostler::guide::TOPICS
        .iter()
        .find(|t| t.name == "devices")
        .unwrap()
        .text;
    let section = &devices[devices.find("## agent-device sessions").unwrap()..];
    let start = section.find("```sh\n").unwrap() + "```sh\n".len();
    let end = start + section[start..].find("```").unwrap();
    section[start..end].to_owned()
}

/// The recipe's preamble (everything before its first `hostler run`) and its `hostler run`
/// commands, each with its continuation lines, verbatim.
fn split(recipe: &str) -> (String, Vec<String>) {
    let mut preamble = String::new();
    let mut runs: Vec<String> = Vec::new();
    let mut continuing = false;
    for line in recipe.lines() {
        if line.starts_with("hostler run ") {
            runs.push(format!("{line}\n"));
            continuing = line.ends_with('\\');
        } else if continuing {
            runs.last_mut().unwrap().push_str(&format!("{line}\n"));
            continuing = line.ends_with('\\');
        } else if runs.is_empty() {
            preamble.push_str(&format!("{line}\n"));
        }
    }
    (preamble, runs)
}

struct Rig {
    home: Home,
    _tools: FakeTools,
    bin: PathBuf,
    log: PathBuf,
    repo: PathBuf,
}

impl Rig {
    fn new() -> Rig {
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
        while !home
            .hostler()
            .args(["devices", "add", "Pixel_9", "--alias", "pixel-9-emu"])
            .current_dir(home.dir.path())
            .output()
            .unwrap()
            .status
            .success()
        {
            assert!(Instant::now() < deadline, "the AVD never showed up");
            std::thread::sleep(Duration::from_millis(200));
        }
        // The fake driver: logs its arguments, nothing else.
        let bin = home.dir.path().join("fake-driver");
        std::fs::create_dir_all(&bin).unwrap();
        let log = home.dir.path().join("agent-device.log");
        let driver = bin.join("agent-device");
        std::fs::write(
            &driver,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o755)).unwrap();
        let repo = home.make_repo("app");
        home.workspace(&repo).unwrap();
        Rig {
            home,
            _tools: tools,
            bin,
            log,
            repo,
        }
    }

    /// `script` run with `sh` in the checkout, `hostler` and the fake driver first on `PATH`.
    fn run(&self, script: &str) -> Output {
        let file = self
            .home
            .dir
            .path()
            .join(format!("recipe-{}.sh", uuid::Uuid::new_v4()));
        std::fs::write(&file, script).unwrap();
        let hostler_dir = Path::new(BIN).parent().unwrap();
        let mut sh = Command::new("sh");
        // The sanitized environment `Home::hostler` gives every command.
        let template = self.home.hostler();
        for (name, value) in template.get_envs() {
            match value {
                Some(value) => sh.env(name, value),
                None => sh.env_remove(name),
            };
        }
        sh.env(
            "PATH",
            format!(
                "{}:{}:/usr/bin:/bin",
                self.bin.display(),
                hostler_dir.display()
            ),
        )
        .arg(&file)
        .current_dir(&self.repo)
        .output()
        .unwrap()
    }

    fn commands(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Another workspace takes the emulator.
    fn taken_elsewhere(&self) -> (String, String) {
        let other = self.home.make_repo("other");
        let ws = self.home.workspace(&other).unwrap().id;
        let request = ClaimRequest {
            id: uuid::Uuid::new_v4().to_string(),
            selector: Selector::Exact {
                resource: ResourceId(AVD_ID.into()),
            },
            workspace_id: ws.clone(),
            requester: current_identity(&SysProcessTable::new().unwrap()).unwrap(),
            purpose: Purpose::Hold {
                ttl_ms: Some(120_000),
                bound_to: None,
                distinct: false,
            },
            reentrant_tokens: Vec::new(),
            no_wait: true,
        };
        let outcome: ClaimOutcome =
            serde_json::from_value(self.home.call(Request::ClaimsAcquire(request)).unwrap())
                .unwrap();
        let ClaimOutcome::Granted { claim } = outcome else {
            panic!("the emulator is free: {outcome:?}");
        };
        (claim.id, ws)
    }
}

#[test]
fn the_recipe_drives_the_pinned_emulator_and_nothing_else() {
    let recipe = recipe();
    let (preamble, runs) = split(&recipe);
    assert!(preamble.contains("set -e"), "{preamble}");
    assert_eq!(runs.len(), 2, "{recipe}");

    // As written: both actions on the emulator.
    let rig = Rig::new();
    let out = rig.run(&recipe);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    assert_eq!(
        rig.commands(),
        [
            format!("open com.example.app --serial {EMULATOR}"),
            format!("close --session default --platform android --serial {EMULATOR}"),
        ]
    );
}

#[test]
fn a_refusal_issues_no_command() {
    let rig = Rig::new();
    rig.taken_elsewhere();
    let out = rig.run(&recipe());
    assert_eq!(out.status.code(), Some(75), "{}", stderr(&out));
    assert!(rig.commands().is_empty(), "{:?}", rig.commands());
}

#[test]
fn a_device_lost_between_two_actions_gets_no_second_command() {
    let rig = Rig::new();
    let (preamble, runs) = split(&recipe());
    let out = rig.run(&format!("{preamble}{}", runs[0]));
    assert!(out.status.success(), "{}", stderr(&out));
    let (claim, ws) = rig.taken_elsewhere();
    let out = rig.run(&format!("{preamble}{}", runs[1]));
    assert_eq!(out.status.code(), Some(75), "{}", stderr(&out));
    assert_eq!(
        rig.commands(),
        [format!("open com.example.app --serial {EMULATOR}")]
    );
    rig.home
        .call(Request::ClaimsRelease(ClaimRelease {
            claim_id: claim,
            workspace_id: ws,
            requester: current_identity(&SysProcessTable::new().unwrap()).unwrap(),
            exit_code: None,
        }))
        .unwrap();
}

#[test]
fn an_alias_moved_to_another_device_issues_no_command() {
    let rig = Rig::new();
    // The emulator gets another alias; the physical phone (a person's registration) gets the
    // recipe's alias.
    let out = rig
        .home
        .hostler()
        .args(["devices", "rename", "pixel-9-emu", "old-emu"])
        .current_dir(rig.home.dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    rig.home
        .call(Request::DevicesAdd {
            device: PHONE.into(),
            alias: Some("pixel-9-emu".into()),
            person: true,
        })
        .unwrap();
    let out = rig.run(&recipe());
    assert!(
        !out.status.success(),
        "the recipe went on: {}",
        stdout(&out)
    );
    assert!(rig.commands().is_empty(), "{:?}", rig.commands());
}
