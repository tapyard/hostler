//! P8a H1c: device facts against the real binary and service on the fake device tools. No real
//! adb, emulator or xcrun runs here; every call the fakes logged must pass the exact allowlist
//! (`FakeTools`' drop check).
//!
//! The fake adb lists one phone on three transports (USB `R5CT000TEST`, `192.0.2.10:5555` and an
//! mDNS wireless-debugging name) whose 8-line IDENTITY answer ends with `samsung`, and a running
//! emulator whose answer has the older seven lines. The fake simctl lists simulators. Then the
//! phone goes away: `devices.list` and `devices.show` show its stored manufacturer and its
//! remembered wireless endpoints, never its USB serial.
//!
//! Debug builds only (P8 H0a-4): a release build ignores the fake-tool hooks, so this target's
//! "off" cases would start a real service that finds the real SDK or Xcode and reads real phones.
#![cfg(debug_assertions)]

mod common;
#[path = "common/fake_tools.rs"]
mod fake_tools;

use std::time::{Duration, Instant};

use common::{Home, stderr, stdout};
use fake_tools::FakeTools;
use hostler::contract::claims::ResourceInfo;
use hostler::contract::devices::{DeviceInfo, DevicesSnapshot};
use hostler::contract::wire::Request;
use hostler::devices::tools::{BOOT_COMPLETED, IDENTITY};
use serde_json::{Value, json};

const USB: &str = "R5CT000TEST";
const WIFI: &str = "192.0.2.10:5555";
const MDNS: &str = "adb-R5CT000TEST-AbCdEf._adb-tls-connect._tcp";
const EMULATOR: &str = "emulator-5554";
const PHONE_ID: &str = "device:android:R5CT000TEST";
const AVD_ID: &str = "device:android:avd:Pixel_9";
/// simctl-list-devices.json's booted simulator.
const SIM_ID: &str = "device:ios:00000000-0000-4000-8000-0000000000D0";

/// `adb devices -l`: the phone on USB, Wi-Fi and mDNS, and the emulator.
fn connected() -> String {
    format!(
        "List of devices attached\n\
        {USB}             device usb:1-1 product:p model:SM_S937B device:d transport_id:1\n\
        {WIFI}       device product:p model:SM_S937B device:d transport_id:2\n\
        {MDNS}       device product:p model:SM_S937B device:d transport_id:3\n\
        {EMULATOR}          device product:sdk model:sdk_gphone64 device:emu64a transport_id:4\n\n"
    )
}

/// `adb devices -l` once the phone is gone: the emulator only.
fn phone_gone() -> String {
    format!(
        "List of devices attached\n\
        {EMULATOR}          device product:sdk model:sdk_gphone64 device:emu64a transport_id:4\n\n"
    )
}

fn script(tools: &FakeTools, listing: &str) -> Value {
    let simctl = tools.fixture("simctl-list-devices.json");
    let mut entries = vec![
        json!({"tool": "adb", "args_prefix": ["version"],
               "stdout": "Android Debug Bridge version 1.0.41\nVersion 35.0.2-12147458\n"}),
        json!({"tool": "adb", "args_prefix": ["start-server"]}),
        json!({"tool": "adb", "args_prefix": ["devices", "-l"], "stdout": listing}),
        // The older 7-line answer: no manufacturer.
        json!({"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell", IDENTITY],
               "stdout": "EMULATOR35X1X1X0\nsdk_gphone64_arm64\n15\n35\nPixel_9\n1\n\n"}),
        json!({"tool": "adb", "args_prefix": ["-s", EMULATOR, "shell", BOOT_COMPLETED],
               "stdout": "1\n"}),
        json!({"tool": "emulator", "args_prefix": ["-list-avds"], "stdout": "Pixel_9\n"}),
        json!({"tool": "xcrun", "args_prefix": ["simctl", "list", "devices", "--json"],
               "stdout_file": simctl}),
    ];
    // The phone's qemu lines are empty (never trimmed); the 8th is the manufacturer.
    for serial in [USB, WIFI, MDNS] {
        entries.push(
            json!({"tool": "adb", "args_prefix": ["-s", serial, "shell", IDENTITY],
                            "stdout": format!("{USB}\nSM-S937B\n15\n35\n\n\n\nsamsung\n")}),
        );
    }
    Value::Array(entries)
}

fn start(home: &Home, tools: &FakeTools) {
    let mut start = home.hostler();
    start.envs(tools.env());
    start.env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
    start.env("HOSTLER_TEST_CLAIMS_TICK_MS", "100");
    // simctl runs against the fake xcrun on every system.
    start.env("HOSTLER_TEST_PLATFORM_IOS", "1");
    let out = start.args(["service", "start"]).output().unwrap();
    assert!(out.status.success(), "service start: {}", stderr(&out));
}

fn list(home: &Home) -> DevicesSnapshot {
    serde_json::from_value(
        home.call(Request::DevicesList {
            all: true,
            workspace_id: None,
        })
        .unwrap(),
    )
    .unwrap()
}

fn device<'a>(snapshot: &'a DevicesSnapshot, id: &str) -> Option<&'a DeviceInfo> {
    snapshot.devices.iter().find(|d| d.resource.0 == id)
}

/// Polls `devices.list --all` until `done` holds, at most 30 s.
fn until(home: &Home, what: &str, done: impl Fn(&DevicesSnapshot) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot = list(home);
        if done(&snapshot) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: {snapshot:#?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The claims catalog's entry of `id`, polled for at most 30 s.
fn catalog_entry(home: &Home, id: &str, done: impl Fn(&ResourceInfo) -> bool) -> ResourceInfo {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snapshot = home.snapshot();
        let entry = snapshot
            .resources
            .iter()
            .map(|r| &r.resource)
            .find(|r| r.id.0 == id);
        if let Some(entry) = entry.filter(|e| done(e)) {
            return entry.clone();
        }
        assert!(Instant::now() < deadline, "{id} in the catalog: {entry:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `hostler ARGS… --json`'s envelope.
fn json_of(home: &Home, args: &[&str]) -> Value {
    let out = home
        .hostler()
        .args(args)
        .current_dir(home.dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {}", stderr(&out));
    let envelope: Value = serde_json::from_str(&stdout(&out))
        .unwrap_or_else(|e| panic!("{args:?}: not JSON ({e}): {}", stdout(&out)));
    assert_eq!(envelope["ok"], true, "{envelope}");
    envelope
}

fn listed(envelope: &Value, id: &str) -> Value {
    envelope["data"]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["resource"] == id)
        .unwrap_or_else(|| panic!("{id} not listed: {envelope}"))
        .clone()
}

#[test]
fn manufacturer_and_wireless_endpoints_reach_list_and_show() {
    let mut tools = FakeTools::new();
    let home = Home::new();
    tools.adb_server(41);
    tools.script(script(&tools, &connected()));
    start(&home, &tools);

    // ---- Connected on three transports.
    until(
        &home,
        "the phone on three transports, the AVD, the simulator",
        |s| {
            device(s, PHONE_ID)
                .is_some_and(|d| d.connected && d.transports.len() == 3 && d.manufacturer.is_some())
                && device(s, AVD_ID).is_some_and(|d| d.connected)
                && device(s, SIM_ID).is_some()
        },
    );
    let all = json_of(&home, &["devices", "list", "--all", "--json"]);
    let phone = listed(&all, PHONE_ID);
    assert_eq!(phone["manufacturer"], "samsung", "{phone}");
    assert_eq!(phone["connected"], true, "{phone}");
    // Connected: the live transports show how it is reached; no remembered endpoints.
    assert_eq!(phone["endpoints"], json!([]), "{phone}");
    let avd = listed(&all, AVD_ID);
    assert_eq!(avd["manufacturer"], Value::Null, "a 7-line identity: {avd}");
    assert_eq!(avd["endpoints"], json!([]), "{avd}");
    let sim = listed(&all, SIM_ID);
    assert_eq!(sim["manufacturer"], "Apple", "{sim}");
    assert_eq!(sim["endpoints"], json!([]), "{sim}");

    let shown = json_of(&home, &["devices", "show", USB, "--json"]);
    assert_eq!(shown["data"]["info"]["resource"], PHONE_ID, "{shown}");
    assert_eq!(shown["data"]["info"]["manufacturer"], "samsung", "{shown}");

    // Registered: the hold attributes carry the hardware id and the manufacturer.
    home.call(Request::DevicesAdd {
        device: USB.into(),
        alias: Some("galaxy".into()),
        person: true,
    })
    .unwrap();
    let entry = catalog_entry(&home, PHONE_ID, |e| e.attributes.contains_key("serial"));
    assert_eq!(entry.attributes["hardware_id"], USB, "{entry:?}");
    assert_eq!(entry.attributes["manufacturer"], "samsung", "{entry:?}");

    // ---- The phone is gone: disconnected, its stored manufacturer and wireless endpoints.
    tools.script(script(&tools, &phone_gone()));
    until(&home, "the phone disconnected", |s| {
        device(s, PHONE_ID).is_some_and(|d| !d.connected)
    });
    let expected = json!([WIFI, MDNS]);
    let all = json_of(&home, &["devices", "list", "--all", "--json"]);
    let phone = listed(&all, PHONE_ID);
    assert_eq!(phone["connected"], false, "{phone}");
    assert_eq!(phone["manufacturer"], "samsung", "{phone}");
    assert_eq!(phone["endpoints"], expected, "{phone}");
    // Without `--all`, as the agents see it: the same facts.
    let plain = json_of(&home, &["devices", "list", "--json"]);
    assert_eq!(listed(&plain, PHONE_ID)["endpoints"], expected);

    let shown = json_of(&home, &["devices", "show", "galaxy", "--json"]);
    let info = &shown["data"]["info"];
    assert_eq!(info["resource"], PHONE_ID, "{shown}");
    assert_eq!(info["manufacturer"], "samsung", "{shown}");
    assert_eq!(info["endpoints"], expected, "{shown}");
    let endpoints: Vec<&str> = info["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap())
        .collect();
    assert!(
        !endpoints.contains(&USB),
        "never the USB serial: {endpoints:?}"
    );
    assert!(!endpoints.contains(&EMULATOR), "{endpoints:?}");

    // The running emulator remembers `emulator-5554`, but it is connected: none.
    let avd = listed(&all, AVD_ID);
    assert_eq!(avd["endpoints"], json!([]), "{avd}");

    // Disconnected, the catalog still has both facts (from the store).
    let entry = catalog_entry(&home, PHONE_ID, |e| !e.attributes.contains_key("serial"));
    assert_eq!(entry.attributes["transport"], "none", "{entry:?}");
    assert_eq!(entry.attributes["hardware_id"], USB, "{entry:?}");
    assert_eq!(entry.attributes["manufacturer"], "samsung", "{entry:?}");
}

/// P8a H1c-4: an endpoint needs positive Wi-Fi provenance. The phone's USB transport carries a
/// serial shaped like an endpoint (`unit:1234`), with a `usb:` field and distinct from its
/// hardware id: once it is gone, only its real Wi-Fi address is an endpoint, and so after the
/// service restarts (a reload of the store) too. (Two USB transports of one phone would make it
/// unidentified; the mDNS-shaped USB serial is in the store's unit test.)
#[test]
fn usb_serials_shaped_like_endpoints_are_never_endpoints() {
    const USB_PORT: &str = "unit:1234";
    let mut tools = FakeTools::new();
    let home = Home::new();
    tools.adb_server(41);
    let listing = format!(
        "List of devices attached\n\
        {USB_PORT}            device usb:1-1 product:p model:SM_S937B device:d transport_id:1\n\
        {WIFI}       device product:p model:SM_S937B device:d transport_id:3\n\n"
    );
    let entries = |listing: &str| -> Value {
        let mut all = script(&tools, listing).as_array().unwrap().clone();
        all.push(
            json!({"tool": "adb", "args_prefix": ["-s", USB_PORT, "shell", IDENTITY],
                        "stdout": format!("{USB}\nSM-S937B\n15\n35\n\n\n\nsamsung\n")}),
        );
        Value::Array(all)
    };
    tools.script(entries(&listing));
    start(&home, &tools);
    until(&home, "the phone on its two transports", |s| {
        device(s, PHONE_ID).is_some_and(|d| d.connected && d.transports.len() == 2)
    });
    tools.script(entries(&phone_gone()));
    until(&home, "the phone disconnected", |s| {
        device(s, PHONE_ID).is_some_and(|d| !d.connected)
    });
    let phone = listed(
        &json_of(&home, &["devices", "list", "--all", "--json"]),
        PHONE_ID,
    );
    assert_eq!(phone["endpoints"], json!([WIFI]), "{phone}");

    let out = home.hostler().args(["service", "stop"]).output().unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    start(&home, &tools);
    until(&home, "the phone, remembered after the restart", |s| {
        device(s, PHONE_ID).is_some_and(|d| !d.connected)
    });
    let phone = listed(
        &json_of(&home, &["devices", "list", "--all", "--json"]),
        PHONE_ID,
    );
    assert_eq!(phone["endpoints"], json!([WIFI]), "after a reload: {phone}");
}
