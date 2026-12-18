//! P8 H0a: `HOSTLER_VIRTUAL_ONLY=1`, against the real binary and service on the fake device
//! tools. No real adb, emulator, xcrun, plutil or ideviceinfo runs here; every call the fakes
//! logged must pass the exact allowlist (`FakeTools`' drop check).
//!
//! The fake adb lists a running emulator (`emulator-5554`), an `emulator-5556` line **with a
//! `usb:` field**, a USB phone and a Wi-Fi phone; the fake xcrun answers devicectl (a wired,
//! paired iPhone and a network one) and simctl (simulators). With the variable set, the service
//! reads none of the physical ones from its first tick: no `-s` other than the emulator's, no
//! devicectl, no ideviceinfo. Without it, every one of them is read as before. The listing also
//! carries serials that only look like emulators (`emulator-lab:5555`, `emulator-5554:5555`,
//! `emulator-`, `emulator-abc`) and an `emulator-5558` whose identity is a phone's (not QEMU).
//!
//! Debug builds only (P8 H0a-4): a release build ignores the fake-tool hooks, so this target's
//! "off" cases would start a real service that finds the real SDK or Xcode and reads real phones.
#![cfg(debug_assertions)]

mod common;
#[path = "common/fake_tools.rs"]
mod fake_tools;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::time::{Duration, Instant};

use common::{Home, stderr};
use fake_tools::{FakeCall, FakeTools};
use hostler::contract::devices::{DeviceDetail, DevicesSnapshot};
use hostler::contract::wire::Request;
use hostler::devices::service::VIRTUAL_ONLY_ENV as VIRTUAL_ONLY;
use hostler::devices::tools::{BOOT_COMPLETED, IDENTITY, SNAPSHOT, TELEMETRY};
use serde_json::{Value, json};

const EMULATOR: &str = "emulator-5554";
/// An `emulator-<n>` serial with a `usb:` field: a USB transport, never virtual.
const USB_EMULATOR: &str = "emulator-5556";
const USB_PHONE: &str = "SERIAL0001";
const WIFI_PHONE: &str = "192.168.0.2:5555";
const AVD_ID: &str = "device:android:avd:Pixel_9";
const USB_PHONE_ID: &str = "device:android:SERIAL0001";
const WIFI_PHONE_ID: &str = "device:android:SERIAL0002";
const USB_EMULATOR_ID: &str = "device:android:SERIAL0003";
/// devicectl-list.json's wired, paired iPhone, and its network one.
const IPHONE: &str = "00008101-000A00000000001E";
const IPHONE_ID: &str = "device:ios:00008101-000A00000000001E";
const NETWORK_IPHONE: &str = "00008101-000A00000000000E";
/// simctl-list-devices.json's booted simulator.
const SIM: &str = "00000000-0000-4000-8000-0000000000D0";
const SIM_ID: &str = "device:ios:00000000-0000-4000-8000-0000000000D0";

/// A wireless phone whose host name starts like an emulator's serial, and one whose host
/// looks like an emulator serial with a port: neither is `emulator-<digits>`. (Next to a listed
/// `emulator-5560` it would be that one's twin: `virtual_only_refuses_an_emulator_with_a_twin`.)
const LAB_PHONE: &str = "emulator-lab:5555";
const PORT_PHONE: &str = "emulator-5560:5555";
/// The fixture's pair (H0a-3): the emulator's serial is also the host of a wireless serial.
const TWIN: &str = "emulator-5554:5555";
/// Neither is `emulator-<digits>` either (no identity answer: unidentified when off).
const EMPTY_SUFFIX: &str = "emulator-";
const LETTERS: &str = "emulator-abc";
/// `emulator-<digits>`, no `usb:` field, but its identity is a phone's (not QEMU).
const NOT_QEMU: &str = "emulator-5558";
const NOT_QEMU_ID: &str = "device:android:SERIAL0004";

/// Every physical id the fakes know: none may reach a tool's arguments under virtual-only
/// (`emulator-5558` is read once, for its identity, and then never again).
const PHYSICAL: [&str; 11] = [
    USB_PHONE,
    "SERIAL0002",
    "SERIAL0003",
    "SERIAL0004",
    "SERIAL0005",
    WIFI_PHONE,
    USB_EMULATOR,
    LAB_PHONE,
    PORT_PHONE,
    IPHONE,
    NETWORK_IPHONE,
];

/// The fakes' answers: each transport's identity, snapshot, telemetry and boot read; the AVD;
/// devicectl's devices and apps; simctl's devices and apps; ideviceinfo's battery.
/// The default `adb devices -l` answer: every kind of transport above.
fn listing() -> String {
    format!(
        "List of devices attached\n\
        {EMULATOR}          device product:sdk model:sdk_gphone64 device:emu64a transport_id:1\n\
        {USB_EMULATOR}          device usb:1-2 product:p model:Pixel_7 device:d transport_id:2\n\
        {USB_PHONE}             device usb:1-1 product:p model:Pixel_9 device:d transport_id:3\n\
        {WIFI_PHONE}       device product:p model:Pixel_8 device:d transport_id:4\n\
        {LAB_PHONE}       device product:p model:Phone device:d transport_id:5\n\
        {PORT_PHONE}       device product:p model:Phone device:d transport_id:6\n\
        {EMPTY_SUFFIX}       device product:p model:Phone device:d transport_id:7\n\
        {LETTERS}       device product:p model:Phone device:d transport_id:8\n\
        {NOT_QEMU}          device product:p model:Phone device:d transport_id:9\n\n"
    )
}

fn script(tools: &FakeTools, listing: &str) -> Value {
    let devicectl = tools.fixture("devicectl-list.json");
    let devicectl_apps = tools.fixture("devicectl-apps.json");
    let simctl = tools.fixture("simctl-list-devices.json");
    let battery = tools.fixture("ideviceinfo-battery.txt");
    let apps = tools.file("apps.txt", apps_text());
    let listapps = tools.file(
        "listapps.json",
        // A booted simulator always lists a System app; a read without one is a failed one.
        json!({"com.apple.Preferences": {"CFBundleIdentifier": "com.apple.Preferences",
               "ApplicationType": "System", "CFBundleVersion": "1"},
               "com.example.sim0": {"CFBundleIdentifier": "com.example.sim0",
               "ApplicationType": "User", "CFBundleVersion": "1"}})
        .to_string(),
    );
    let mut entries = vec![
        json!({"tool": "adb", "args_prefix": ["version"],
               "stdout": "Android Debug Bridge version 1.0.41\nVersion 35.0.2-12147458\n"}),
        json!({"tool": "adb", "args_prefix": ["start-server"]}),
        json!({"tool": "adb", "args_prefix": ["devices", "-l"], "stdout": listing}),
        json!({"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell", IDENTITY],
               "stdout": "EMULATOR35X1X1X0\nsdk_gphone64_arm64\n15\n35\nPixel_9\n1\n\n"}),
        json!({"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell", BOOT_COMPLETED],
               "stdout": "1\n"}),
        json!({"tool": "emulator", "args_prefix": ["-list-avds"], "stdout": "Pixel_9\n"}),
        json!({"tool": "emulator", "args_prefix": ["-avd", "Pixel_9"], "delay_ms": 3000}),
        json!({"tool": "xcrun", "args_prefix": ["devicectl", "list", "devices"],
               "json_output_file": devicectl}),
        json!({"tool": "xcrun", "args_prefix": ["devicectl", "device", "info", "apps"],
               "json_output_file": devicectl_apps}),
        json!({"tool": "xcrun", "args_prefix": ["simctl", "list", "devices", "--json"],
               "stdout_file": simctl}),
        json!({"tool": "xcrun", "args_prefix": ["simctl", "listapps", SIM],
               "stdout": "{ \"plist\" = 1; }"}),
        json!({"tool": "plutil", "args_prefix": ["-convert", "json"], "stdout_file": listapps}),
        json!({"tool": "plutil", "args_prefix": ["-extract"], "stdout": "1.0\n"}),
        json!({"tool": "ideviceinfo", "args_prefix": ["-u", IPHONE], "stdout_file": battery}),
    ];
    // The phones' last three getprop lines are empty (never trimmed).
    for (serial, serialno, model) in [
        (USB_PHONE, "SERIAL0001", "Pixel 9"),
        (WIFI_PHONE, "SERIAL0002", "Pixel 8"),
        (USB_EMULATOR, "SERIAL0003", "Pixel 7"),
        (NOT_QEMU, "SERIAL0004", "Pixel 6"),
        (LAB_PHONE, "SERIAL0005", "Pixel 5"),
    ] {
        entries.push(
            json!({"tool": "adb", "args_prefix": ["-s", serial, "shell", IDENTITY],
                            "stdout": format!("{serialno}\n{model}\n15\n35\n\n\n\n")}),
        );
    }
    for serial in [EMULATOR, USB_EMULATOR, USB_PHONE, WIFI_PHONE] {
        entries.push(
            json!({"tool": "adb", "args_prefix": ["-s", serial, "shell", SNAPSHOT],
                            "stdout_file": apps}),
        );
        entries.push(json!({"tool": "adb", "args_prefix": ["-s", serial, "shell", TELEMETRY],
                            "stdout": "Current Battery Service state:\n  level: 80\n  scale: 100\n"}));
    }
    Value::Array(entries)
}

/// The SNAPSHOT script's output: the clock (`@NOW_S@`, +0000), the `pm` list, the dump.
fn apps_text() -> String {
    "@NOW_S@\n+0000\npackage:com.example.old versionCode:7\n===\nPackages:\n  \
     Package [com.example.old] (abc):\n    versionCode=7 minSdk=24 targetSdk=35\n    \
     versionName=1.0\n    firstInstallTime=2026-01-01 00:00:00\n    \
     lastUpdateTime=2026-01-01 00:00:00\n"
        .to_owned()
}

/// The fakes, fast polling, iOS discovery on every system, the agent-device sessions as a file,
/// and a lockdown record for the wired iPhone (so `ideviceinfo` is asked when allowed).
struct Lab {
    home: Home,
    tools: FakeTools,
    env: Vec<(String, OsString)>,
}

impl Lab {
    fn new() -> Lab {
        Lab::with(true, &listing())
    }

    /// `server`: a fake adb server answers; else its port is closed (nothing listens). `listing`
    /// is what `adb devices -l` answers.
    fn with(server: bool, listing: &str) -> Lab {
        let home = Home::new();
        let mut tools = FakeTools::new();
        let closed = (!server).then(|| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        });
        if server {
            tools.adb_server(41);
        }
        tools.lockdown(&[IPHONE]);
        tools.script(script(&tools, listing));
        let sessions = home.dir.path().join("sessions.json");
        std::fs::write(&sessions, r#"{"readable": true, "sessions": []}"#).unwrap();
        let mut env = tools.env();
        for (k, v) in [
            ("HOSTLER_TEST_DEVICES_POLL_MS", "200"),
            ("HOSTLER_TEST_CLAIMS_TICK_MS", "100"),
            ("HOSTLER_TEST_PLATFORM_IOS", "1"),
            ("HOSTLER_TEST_BOOT_TIMEOUT_MS", "3000"),
        ] {
            env.push((k.to_owned(), v.into()));
        }
        env.push((
            "HOSTLER_TEST_FAKE_SESSIONS".into(),
            sessions.into_os_string(),
        ));
        if let Some(port) = closed {
            env.push((
                fake_tools::ADB_SERVER_PORT_ENV.into(),
                port.to_string().into(),
            ));
        }
        Lab { home, tools, env }
    }

    /// `hostler ARGS…` with the lab's environment; `virtual_only` sets `HOSTLER_VIRTUAL_ONLY`
    /// to that value, `None` removes it (whatever the test process carries).
    fn hostler(&self, virtual_only: Option<&str>, args: &[&str]) {
        let mut c = self.home.hostler();
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
        match virtual_only {
            Some(v) => c.env(VIRTUAL_ONLY, v),
            None => c.env_remove(VIRTUAL_ONLY),
        };
        let out = c.args(args).output().unwrap();
        assert!(out.status.success(), "hostler {args:?}: {}", stderr(&out));
    }

    /// `hostler hold device <device> --boot --json` in a fresh checkout: (success, output).
    fn hold_boot(&self, device: &str) -> (bool, String) {
        let repo = self.home.make_repo("app");
        let out = self
            .home
            .hostler()
            .args(["hold", "device", device, "--boot", "--json"])
            .current_dir(&repo)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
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

    fn device(&self, id: &str) -> Option<hostler::contract::devices::DeviceInfo> {
        self.list().devices.into_iter().find(|d| d.resource.0 == id)
    }

    fn show(&self, id: &str) -> DeviceDetail {
        serde_json::from_value(
            self.home
                .call(Request::DevicesShow {
                    device: id.into(),
                    fresh_sessions: false,
                    workspace_id: None,
                })
                .unwrap(),
        )
        .unwrap()
    }

    /// Seen, then registered (`person` for a physical one) and checked.
    fn register(&self, device: &str, id: &str, alias: &str, person: bool) {
        until(&format!("{id} seen"), || self.device(id).is_some());
        self.home
            .call(Request::DevicesAdd {
                device: device.into(),
                alias: Some(alias.into()),
                person,
            })
            .unwrap();
        until(&format!("{id} registered and checked"), || {
            self.device(id)
                .is_some_and(|d| d.registered && !d.checking_sessions)
        });
    }

    /// The calls that started at or after `since_ms`.
    fn calls_since(&self, since_ms: i64) -> Vec<FakeCall> {
        self.tools
            .calls()
            .into_iter()
            .filter(|c| c.at_ms >= since_ms)
            .collect()
    }

    /// How many calls since `since_ms` of `tool` start with `prefix`.
    fn count(&self, since_ms: i64, tool: &str, prefix: &[&str]) -> usize {
        self.calls_since(since_ms)
            .iter()
            .filter(|c| c.tool == tool && starts(c, prefix))
            .count()
    }
}

fn starts(call: &FakeCall, prefix: &[&str]) -> bool {
    call.args.len() >= prefix.len() && call.args.iter().zip(prefix).all(|(a, p)| a == p)
}

/// Polls `done` every 100 ms for at most 30 s.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Without the variable every physical device is read as before (identity, telemetry, installs,
/// devicectl, ideviceinfo) and registered. Then a service the client starts itself with
/// `HOSTLER_VIRTUAL_ONLY=1`, on the same home: from its first call through discovery, the AVD's
/// and the simulator's seeding snapshots and the AVD's telemetry, no tool gets a physical id,
/// adb's only `-s` is the emulator's, and neither devicectl nor ideviceinfo runs.
#[test]
fn virtual_only_reads_no_physical_device_from_the_first_tick() {
    let lab = Lab::new();

    // ---- Off: the behaviour as before.
    let off = now_ms();
    lab.hostler(None, &["service", "start"]);
    lab.register(USB_PHONE, USB_PHONE_ID, "usb-phone", true);
    lab.register(WIFI_PHONE, WIFI_PHONE_ID, "wifi-phone", true);
    lab.register(USB_EMULATOR, USB_EMULATOR_ID, "usb-emulator", true);
    lab.register(IPHONE, IPHONE_ID, "iphone", true);
    for serial in [USB_PHONE, WIFI_PHONE, USB_EMULATOR] {
        for (script, name) in [
            (IDENTITY, "identity"),
            (SNAPSHOT, "snapshot"),
            (TELEMETRY, "telemetry"),
        ] {
            until(&format!("{serial}'s {name}"), || {
                lab.count(off, "adb", &["-s", serial, "shell", script]) >= 1
            });
        }
    }
    until("the iPhone's apps", || {
        lab.count(off, "xcrun", &["devicectl", "device", "info", "apps"]) >= 1
    });
    until("the iPhone's battery", || {
        lab.count(off, "ideviceinfo", &["-u", IPHONE]) >= 1
    });
    assert!(lab.count(off, "xcrun", &["devicectl", "list", "devices"]) >= 1);
    // The serials that only look like emulators are read as before.
    for serial in [LAB_PHONE, PORT_PHONE, EMPTY_SUFFIX, LETTERS, NOT_QEMU] {
        until(&format!("{serial}'s identity"), || {
            lab.count(off, "adb", &["-s", serial, "shell", IDENTITY]) >= 1
        });
    }
    until("the phones behind them", || {
        lab.device("device:android:SERIAL0005").is_some() && lab.device(NOT_QEMU_ID).is_some()
    });
    let snapshot = lab.list();
    for id in [USB_PHONE_ID, WIFI_PHONE_ID, USB_EMULATOR_ID, IPHONE_ID] {
        let d = snapshot
            .devices
            .iter()
            .find(|d| d.resource.0 == id)
            .unwrap();
        assert!(d.registered && d.connected, "{id}: {d:?}");
    }
    lab.hostler(None, &["service", "stop"]);

    // ---- On: auto-started by the client (`devices list`), the variable in the caller's
    // environment only. Every call this service makes starts after `on`; the old service's
    // last calls started before its stop returned.
    let on = now_ms();
    lab.hostler(Some("1"), &["devices", "list", "--all", "--json"]);
    lab.register("Pixel_9", AVD_ID, "pixel", false);
    lab.register(SIM, SIM_ID, "sim", false);
    until("the AVD's seeding snapshot", || {
        lab.show(AVD_ID).snapshot_at_ms.is_some()
    });
    until("the simulator's seeding snapshot", || {
        lab.show(SIM_ID).snapshot_at_ms.is_some()
    });
    until("the AVD's telemetry", || {
        lab.device(AVD_ID).is_some_and(|d| d.telemetry.is_some())
    });
    // Several full discovery rounds after all that, so a late physical read would show.
    let settled = now_ms();
    until("three more discovery rounds", || {
        lab.count(settled, "adb", &["devices", "-l"]) >= 3
            && lab.count(settled, "xcrun", &["simctl", "list", "devices", "--json"]) >= 3
    });
    assert!(lab.count(on, "emulator", &["-list-avds"]) >= 1);

    let calls = lab.calls_since(on);
    for call in &calls {
        for id in PHYSICAL {
            assert!(
                !call.args.iter().any(|a| a.contains(id)),
                "{id} reached a tool: {call:?}"
            );
        }
    }
    let tools: BTreeSet<&str> = calls.iter().map(|c| c.tool.as_str()).collect();
    assert!(!tools.contains("ideviceinfo"), "{tools:?}");
    let serials: BTreeSet<&str> = calls
        .iter()
        .filter(|c| c.tool == "adb" && starts(c, &["-s"]))
        .map(|c| c.args[1].as_str())
        .collect();
    assert_eq!(serials, BTreeSet::from([EMULATOR, NOT_QEMU]));
    // The not-QEMU one: its identity once, and nothing after it answered.
    let not_qemu: Vec<&FakeCall> = calls
        .iter()
        .filter(|c| c.tool == "adb" && starts(c, &["-s", NOT_QEMU]))
        .collect();
    assert_eq!(not_qemu.len(), 1, "{not_qemu:?}");
    assert_eq!(not_qemu[0].args, ["-s", NOT_QEMU, "shell", IDENTITY]);
    let plain_adb: BTreeSet<Vec<String>> = calls
        .iter()
        .filter(|c| c.tool == "adb" && !starts(c, &["-s"]))
        .map(|c| c.args.clone())
        .collect();
    assert!(
        plain_adb.contains(&vec!["devices".to_owned(), "-l".to_owned()]),
        "{plain_adb:?}"
    );
    assert!(
        plain_adb.iter().all(|args| matches!(
            args.iter().map(String::as_str).collect::<Vec<_>>()[..],
            ["devices", "-l"] | ["version"]
        )),
        "{plain_adb:?}"
    );
    let xcrun: BTreeSet<&str> = calls
        .iter()
        .filter(|c| c.tool == "xcrun")
        .map(|c| c.args[0].as_str())
        .collect();
    assert_eq!(xcrun, BTreeSet::from(["simctl"]));
    // The emulator's reads all ran: identity, boot, installs.
    for (script, name) in [
        (IDENTITY, "identity"),
        (BOOT_COMPLETED, "boot read"),
        (SNAPSHOT, "snapshot"),
    ] {
        assert!(
            lab.count(on, "adb", &["-s", EMULATOR, "shell", script]) >= 1,
            "the emulator's {name}"
        );
    }
    assert!(lab.count(on, "xcrun", &["simctl", "listapps", SIM]) >= 1);

    // The registered physical devices stay registered and are not connected; no physical
    // transport is listed, not even as unidentified.
    let snapshot = lab.list();
    for id in [USB_PHONE_ID, WIFI_PHONE_ID, USB_EMULATOR_ID, IPHONE_ID] {
        let d = snapshot
            .devices
            .iter()
            .find(|d| d.resource.0 == id)
            .unwrap();
        assert!(d.registered && !d.connected, "{id}: {d:?}");
    }
    // Seen (unregistered) in the off phase, never connected now.
    for id in [NOT_QEMU_ID, "device:android:SERIAL0005"] {
        assert!(
            snapshot
                .devices
                .iter()
                .all(|d| d.resource.0 != id || !d.connected),
            "{id}"
        );
    }
    assert_eq!(snapshot.unidentified, vec![]);
    let avd = snapshot
        .devices
        .iter()
        .find(|d| d.resource.0 == AVD_ID)
        .unwrap();
    assert!(avd.connected && avd.ready, "{avd:?}");
    assert_eq!(avd.transports.len(), 1);
    assert_eq!(avd.transports[0].address, EMULATOR);
    // devicectl not running is no problem; the not-QEMU emulator serial is one.
    assert_eq!(
        snapshot.tools.problems,
        [format!(
            "virtual-only: {NOT_QEMU} answered as a physical device, not an emulator; hostler \
             does not read it"
        )]
    );
    // P8a H1a: the tool status says so.
    assert!(snapshot.tools.virtual_only);
}

/// P8 H0a-2: virtual-only with the adb server's port closed at startup: no adb command at all
/// (not `start-server`, not `version`, not `devices -l`: an adb client would start a server),
/// through several rounds, and the problem says so. iOS discovery goes on.
#[test]
fn virtual_only_without_an_adb_server_runs_no_adb() {
    let lab = Lab::with(false, &listing());
    let start = now_ms();
    lab.hostler(Some("1"), &["service", "start"]);
    // The first Android round ends with the problem. Its port check is bounded, not instant: on
    // Windows a closed loopback port is refused only after about 2 s, so that check times out
    // (1 s) while the iOS rounds go on, and a count of rounds alone may come first.
    let no_server = ["virtual-only: no adb server is running; hostler will not start one"];
    until("the no-server problem", || {
        lab.list().tools.problems == no_server
    });
    let settled = now_ms();
    until("several discovery rounds after it", || {
        lab.count(settled, "xcrun", &["simctl", "list", "devices", "--json"]) >= 5
    });
    let snapshot = lab.list();
    assert_eq!(snapshot.tools.problems, no_server);
    assert_eq!(
        snapshot.tools.adb_state,
        hostler::contract::devices::AdbState::Missing
    );
    let adb: Vec<FakeCall> = lab
        .calls_since(start)
        .into_iter()
        .filter(|c| c.tool == "adb")
        .collect();
    assert_eq!(adb, vec![]);
    assert!(
        snapshot
            .devices
            .iter()
            .any(|d| d.resource.0 == SIM_ID && d.connected)
    );
}

/// Only `1` turns it on: with `HOSTLER_VIRTUAL_ONLY=0` the phones and devicectl are read.
#[test]
fn virtual_only_is_off_for_another_value() {
    let lab = Lab::new();
    let start = now_ms();
    lab.hostler(Some("0"), &["service", "start"]);
    until("the phones' identities and devicectl", || {
        lab.count(start, "adb", &["-s", USB_PHONE, "shell", IDENTITY]) >= 1
            && lab.count(start, "adb", &["-s", WIFI_PHONE, "shell", IDENTITY]) >= 1
            && lab.count(start, "adb", &["-s", USB_EMULATOR, "shell", IDENTITY]) >= 1
            && lab.count(start, "xcrun", &["devicectl", "list", "devices"]) >= 1
    });
    until("the phones listed", || {
        let s = lab.list();
        [USB_PHONE_ID, WIFI_PHONE_ID, USB_EMULATOR_ID, IPHONE_ID]
            .iter()
            .all(|id| s.devices.iter().any(|d| d.resource.0 == *id))
    });
    // P8a H1a: and the tool status does not claim virtual-only.
    assert!(!lab.list().tools.virtual_only);
}

/// P8 H0a-3: in the fixture's pair, `emulator-5554` is also the host of `emulator-5554:5555`
/// (a phone reached by a host name, say): adb may resolve `-s emulator-5554` to either, so
/// virtual-only reads neither, for as long as the listing shows both, and says why.
#[test]
fn virtual_only_refuses_an_emulator_with_a_twin() {
    let lab = Lab::with(
        true,
        &format!(
            "List of devices attached\n\
             {EMULATOR}          device product:sdk model:sdk_gphone64 device:emu64a transport_id:1\n\
             {TWIN}       device product:p model:Phone device:d transport_id:2\n\n"
        ),
    );
    let start = now_ms();
    lab.hostler(Some("1"), &["service", "start"]);
    until("several discovery rounds", || {
        lab.count(start, "adb", &["devices", "-l"]) >= 5
    });
    let reads: Vec<FakeCall> = lab
        .calls_since(start)
        .into_iter()
        .filter(|c| c.tool == "adb" && starts(c, &["-s"]))
        .collect();
    assert_eq!(reads, vec![]);
    let snapshot = lab.list();
    assert_eq!(
        snapshot.tools.problems,
        [format!(
            "virtual-only: {EMULATOR} is also the host of {TWIN}; adb may pick either, so \
             hostler does not read {EMULATOR}"
        )]
    );
    assert_eq!(snapshot.unidentified, vec![]);
    // The AVD is listed (from `emulator -list-avds`) but not running: no transport, not ready.
    let avd = snapshot
        .devices
        .iter()
        .find(|d| d.resource.0 == AVD_ID)
        .unwrap();
    assert!(!avd.ready && avd.transports.is_empty(), "{avd:?}");
}

/// P8 H0a-2-1: virtual-only boots no AVD while no adb server listens: a stopped AVD with the
/// adb port closed is refused with the reason, and no emulator is spawned. Off, the same boot
/// spawns it.
#[test]
fn virtual_only_boots_no_avd_without_an_adb_server() {
    for virtual_only in [true, false] {
        // Nothing running: the AVD is stopped.
        let lab = Lab::with(false, "List of devices attached\n\n");
        let start = now_ms();
        lab.hostler(virtual_only.then_some("1"), &["service", "start"]);
        lab.register("Pixel_9", AVD_ID, "pixel", false);
        let (ok, out) = lab.hold_boot("pixel");
        assert!(!ok, "{out}");
        let spawned = lab.count(start, "emulator", &["-avd"]);
        if virtual_only {
            assert!(
                out.contains(
                    "virtual-only: no adb server is running; start one before booting an AVD"
                ),
                "{out}"
            );
            assert_eq!(spawned, 0);
        } else {
            // Off: spawned, then not ready within the test's 3 s bound (no adb answers it).
            assert!(!out.contains("virtual-only"), "{out}");
            assert_eq!(spawned, 1);
        }
    }
}

/// P8 HR-8 (P8-L25): a home that remembers a physical iPhone and a physical Android phone,
/// restarted with `HOSTLER_VIRTUAL_ONLY=1`, a good agent-device status carrying another
/// workspace's session on each. A forced takeover of either is refused before any plan, so no
/// `agent-device close` runs; the sessions stay listed. Off, the same takeovers close them.
#[cfg(unix)]
mod takeover {
    use std::path::{Path, PathBuf};
    use std::process::Output;

    use super::*;

    const PHONE: &str = "SERIAL0001";
    const PHONE_ID: &str = "device:android:SERIAL0001";

    /// agent-device's `device status --json` with `sessions` (`(session, platform, id)`), each
    /// owned by `workspace` and this (alive) test process.
    fn status(sessions: &[(&str, &str, &str)], workspace: &str) -> String {
        let claims: Vec<Value> = sessions
            .iter()
            .map(|(session, platform, id)| {
                let key = if *platform == "ios" {
                    format!("local:apple:ios:{id}")
                } else {
                    format!("local:android:none:{id}")
                };
                json!({
                    "deviceKey": key,
                    "classification": "live",
                    "device": {"id": id, "kind": "device", "name": "Phone", "platform": platform},
                    "owner": {"session": session, "workspace": workspace,
                              "stateDir": "/tmp/agent-device-state",
                              "pid": std::process::id(),
                              "startTime": "Fri Jan  1 00:00:00 2100"}
                })
            })
            .collect();
        json!({"success": true, "data": {"claims": claims, "hiddenStaleClaims": 0}}).to_string()
    }

    /// The fakes: a USB phone, devicectl's iPhones, simctl; agent-device answering `status`, and
    /// `close` (when `close_then` is given) switching the script to that one.
    fn script(
        tools: &FakeTools,
        sessions: &[(&str, &str, &str)],
        workspace: &str,
        close_then: Option<Value>,
    ) -> Value {
        let node = tools.agent_device_script().to_str().unwrap().to_owned();
        let mut entries = vec![
            json!({"tool": "adb", "args_prefix": ["version"],
                   "stdout": "Android Debug Bridge version 1.0.41\nVersion 35.0.2-12147458\n"}),
            json!({"tool": "adb", "args_prefix": ["start-server"]}),
            json!({"tool": "adb", "args_prefix": ["devices", "-l"],
                   "stdout": format!("List of devices attached\n{PHONE}             device usb:1-1 product:p model:Pixel_9 device:d transport_id:3\n\n")}),
            json!({"tool": "adb", "args_prefix": ["-s", PHONE, "shell", IDENTITY],
                   "stdout": format!("{PHONE}\nPixel 9\n15\n35\n\n\n\n")}),
            json!({"tool": "emulator", "args_prefix": ["-list-avds"], "stdout": ""}),
            json!({"tool": "xcrun", "args_prefix": ["devicectl", "list", "devices"],
                   "json_output_file": "devicectl-list.json"}),
            json!({"tool": "xcrun", "args_prefix": ["simctl", "list", "devices", "--json"],
                   "stdout_file": "simctl-list-devices.json"}),
            json!({"tool": "node", "args_prefix": [node, "device", "status"],
                   "stdout": status(sessions, workspace)}),
            json!({"tool": "node", "args_prefix": [node, "--version"], "stdout": "0.21.46\n"}),
        ];
        if let Some(next) = close_then {
            entries.insert(
                0,
                json!({"tool": "node", "args_prefix": [node, "close"],
                       "stdout": "{\"success\": true}", "then_write": next}),
            );
        }
        Value::Array(entries)
    }

    struct Takeover {
        home: Home,
        tools: FakeTools,
        env: Vec<(String, OsString)>,
    }

    impl Takeover {
        /// The home after a first service (flag off) saw and registered both phones.
        fn remembered() -> Takeover {
            let home = Home::new();
            let mut tools = FakeTools::new();
            tools.adb_server(41);
            tools.lockdown(&[]);
            tools.fixture("devicectl-list.json");
            tools.fixture("simctl-list-devices.json");
            tools.script(script(&tools, &[], "", None));
            let agent = home.dir.path().join("agent-device");
            std::fs::create_dir_all(agent.join("device-claims")).unwrap();
            let mut env = tools.env();
            for (k, v) in [
                ("HOSTLER_TEST_DEVICES_POLL_MS", "200"),
                ("HOSTLER_TEST_CLAIMS_TICK_MS", "100"),
                ("HOSTLER_TEST_PLATFORM_IOS", "1"),
            ] {
                env.push((k.to_owned(), v.into()));
            }
            env.push((
                "HOSTLER_TEST_AGENT_DEVICE_HOME".into(),
                agent.into_os_string(),
            ));
            let lab = Takeover { home, tools, env };
            lab.start(None);
            for (device, id, alias) in [(PHONE, PHONE_ID, "phone"), (IPHONE, IPHONE_ID, "iphone")] {
                lab.register(device, id, alias);
            }
            lab.hostler_ok(&["service", "stop"]);
            lab
        }

        fn start(&self, virtual_only: Option<&str>) {
            let mut c = self.home.hostler();
            c.envs(self.env.iter().map(|(k, v)| (k, v)));
            match virtual_only {
                Some(v) => c.env(VIRTUAL_ONLY, v),
                None => c.env_remove(VIRTUAL_ONLY),
            };
            let out = c.args(["service", "start"]).output().unwrap();
            assert!(out.status.success(), "service start: {}", stderr(&out));
        }

        fn hostler_ok(&self, args: &[&str]) {
            let out = self.home.hostler().args(args).output().unwrap();
            assert!(out.status.success(), "hostler {args:?}: {}", stderr(&out));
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

        fn device(&self, id: &str) -> Option<hostler::contract::devices::DeviceInfo> {
            self.list().devices.into_iter().find(|d| d.resource.0 == id)
        }

        fn register(&self, device: &str, id: &str, alias: &str) {
            until(&format!("{id} seen"), || self.device(id).is_some());
            self.home
                .call(Request::DevicesAdd {
                    device: device.into(),
                    alias: Some(alias.into()),
                    person: true,
                })
                .unwrap();
            until(&format!("{id} registered and checked"), || {
                self.device(id)
                    .is_some_and(|d| d.registered && !d.checking_sessions)
            });
        }

        fn repo(&self, name: &str) -> PathBuf {
            std::fs::canonicalize(self.home.make_repo(name)).unwrap()
        }

        /// `hostler hold device <alias> --force --confirmation <alias>` in `repo`.
        fn force(&self, repo: &Path, alias: &str) -> Output {
            self.home
                .hostler()
                .args(["hold", "device", alias, "--force", "--confirmation", alias])
                .current_dir(repo)
                .env_remove("HOSTLER_CLAIM_TOKENS")
                .output()
                .unwrap()
        }

        fn closes(&self) -> Vec<FakeCall> {
            self.tools
                .calls()
                .into_iter()
                .filter(|c| c.tool == "node" && c.args.get(1).map(String::as_str) == Some("close"))
                .collect()
        }
    }

    fn run(virtual_only: bool) {
        let lab = Takeover::remembered();
        // The service first, with the fakes (a `Home` call would start one without them).
        lab.start(virtual_only.then_some("1"));
        let (a, b) = (lab.repo("a"), lab.repo("b"));
        let a_path = lab.home.workspace(&a).unwrap().path;
        let both = [("s1", "android", PHONE), ("s2", "ios", IPHONE)];
        // Off: the phone's close leaves the iPhone's session; the iPhone's leaves none.
        let none = script(&lab.tools, &[], &a_path, None);
        let ios_left = script(&lab.tools, &both[1..], &a_path, Some(none));
        lab.tools
            .script(script(&lab.tools, &both, &a_path, Some(ios_left)));
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let s = lab.list();
            let listed = [PHONE_ID, IPHONE_ID].iter().all(|id| {
                s.devices
                    .iter()
                    .any(|d| d.resource.0 == *id && d.sessions.len() == 1)
            });
            if listed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "both sessions listed: {s:#?} {:#?}",
                lab.tools
                    .calls()
                    .iter()
                    .filter(|c| c.tool == "node")
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        for (alias, flag, id) in [("phone", "--serial", PHONE), ("iphone", "--udid", IPHONE)] {
            let out = lab.force(&b, alias);
            if virtual_only {
                assert_ne!(out.status.code(), Some(0), "{}", stderr(&out));
                assert!(
                    stderr(&out).contains(
                        "virtual-only: hostler takes over only emulators and simulators, and \
                         stops no session on a physical device"
                    ),
                    "{}",
                    stderr(&out)
                );
            } else {
                assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
                assert!(
                    stderr(&out).contains(&format!("Took {alias} over")),
                    "{}",
                    stderr(&out)
                );
                let last = lab.closes().pop().unwrap();
                assert_eq!(&last.args[6..8], [flag, id]);
            }
        }
        if virtual_only {
            assert_eq!(lab.closes(), vec![]);
            // The sessions stay listed: they still block.
            let s = lab.list();
            for id in [PHONE_ID, IPHONE_ID] {
                let d = s.devices.iter().find(|d| d.resource.0 == id).unwrap();
                assert_eq!(d.sessions.len(), 1, "{id}: {d:?}");
            }
        } else {
            assert_eq!(lab.closes().len(), 2);
        }
    }

    #[test]
    fn virtual_only_refuses_a_takeover_of_a_physical_device() {
        run(true);
    }

    #[test]
    fn without_virtual_only_the_same_takeover_closes_the_sessions() {
        run(false);
    }
}
