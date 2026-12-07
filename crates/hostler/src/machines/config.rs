//! `machines.toml` (P7): the person's machines, how to reach them and how to power them.
//!
//! ```toml
//! interval = 60                 # seconds between two reads of a machine
//!
//! [thresholds]                  # defaults for every machine
//! disk_percent = 90
//!
//! [[machine]]
//! name = "desktop"
//! host = "desktop"              # an ssh destination; aliases from ~/.ssh/config work
//! os = "windows"
//! wake = { via = "router", mac = "02:00:00:00:00:01", interface = "br-lan" }
//! ```

use std::collections::BTreeSet;
use std::path::Path;

use serde::Deserialize;

use crate::contract::machines::{MachineOs, PowerAction};

/// Seconds between reads unless `interval` says otherwise.
pub const DEFAULT_INTERVAL_S: u32 = 60;
pub const MIN_INTERVAL_S: u32 = 15;
pub const MAX_INTERVAL_S: u32 = 3600;
/// Reads kept per machine unless `history` says otherwise (an hour at the default interval).
pub const DEFAULT_HISTORY: u32 = 60;
pub const MAX_HISTORY: u32 = 360;
pub const MAX_MACHINES: usize = 64;

/// The file's text as written, before defaults.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    interval: Option<u32>,
    history: Option<u32>,
    #[serde(default)]
    thresholds: RawThresholds,
    #[serde(default)]
    machine: Vec<RawMachine>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawThresholds {
    disk_percent: Option<u8>,
    disk_free_gb: Option<f64>,
    memory_percent: Option<u8>,
    cpu_percent: Option<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMachine {
    name: String,
    title: Option<String>,
    group: Option<String>,
    host: String,
    os: Option<MachineOs>,
    #[serde(default)]
    always_on: bool,
    wake: Option<RawWake>,
    #[serde(default)]
    power: RawPower,
    #[serde(default)]
    thresholds: RawThresholds,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWake {
    via: Option<String>,
    mac: Option<String>,
    interface: Option<String>,
    broadcast: Option<String>,
    command: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPower {
    sleep: Option<String>,
    hibernate: Option<String>,
    shutdown: Option<String>,
    reboot: Option<String>,
}

/// The configuration the service runs with.
#[derive(Clone, Debug, PartialEq)]
pub struct MachinesConfig {
    pub interval_s: u32,
    pub history: u32,
    pub machines: Vec<MachineSpec>,
}

impl Default for MachinesConfig {
    fn default() -> MachinesConfig {
        MachinesConfig {
            interval_s: DEFAULT_INTERVAL_S,
            history: DEFAULT_HISTORY,
            machines: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Thresholds {
    pub disk_percent: u8,
    pub disk_free_bytes: u64,
    pub memory_percent: u8,
    pub cpu_percent: u8,
}

impl Default for Thresholds {
    fn default() -> Thresholds {
        Thresholds {
            disk_percent: 90,
            disk_free_bytes: 20_000_000_000,
            memory_percent: 95,
            cpu_percent: 95,
        }
    }
}

/// Where the host is: `local` reads this machine without ssh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Local,
    Ssh(String),
}

impl Host {
    pub fn label(&self) -> &str {
        match self {
            Host::Local => "local",
            Host::Ssh(h) => h,
        }
    }
}

/// How a machine is woken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wake {
    /// A magic packet sent from this machine to `broadcast` (UDP port 9).
    Packet { mac: [u8; 6], broadcast: String },
    /// A command run on `via` over ssh, or here when `via` is `None`.
    Command {
        via: Option<String>,
        command: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct MachineSpec {
    pub name: String,
    pub title: Option<String>,
    pub group: Option<String>,
    pub host: Host,
    pub os: MachineOs,
    pub always_on: bool,
    pub wake: Option<Wake>,
    /// The command of each configured action except wake; a person's override or the OS
    /// default. An action set to `""` in the file is absent.
    pub power: Vec<(PowerAction, String)>,
    pub thresholds: Thresholds,
}

impl MachineSpec {
    /// Configured actions in `PowerAction::ALL` order. The machine the service runs on
    /// (`local`) is never powered off by it, so it offers wake at most.
    pub fn actions(&self) -> Vec<PowerAction> {
        PowerAction::ALL
            .into_iter()
            .filter(|a| match a {
                PowerAction::Wake => self.wake.is_some(),
                _ if self.host == Host::Local => false,
                other => self.power.iter().any(|(p, _)| p == other),
            })
            .collect()
    }

    pub fn command(&self, action: PowerAction) -> Option<&str> {
        self.power
            .iter()
            .find(|(a, _)| *a == action)
            .map(|(_, c)| c.as_str())
    }
}

/// The default command of an action on an OS, run in `sh` (Linux, macOS) or PowerShell
/// (Windows) on the machine. `None`: no default; the person may still configure one.
pub fn default_command(os: MachineOs, action: PowerAction) -> Option<&'static str> {
    use PowerAction as A;
    match (os, action) {
        (_, A::Wake) => None,
        (MachineOs::Linux, A::Sleep) => {
            Some("systemctl suspend --no-ask-password || sudo -n systemctl suspend")
        }
        (MachineOs::Linux, A::Hibernate) => {
            Some("systemctl hibernate --no-ask-password || sudo -n systemctl hibernate")
        }
        (MachineOs::Linux, A::Shutdown) => {
            Some("systemctl poweroff --no-ask-password || sudo -n systemctl poweroff")
        }
        (MachineOs::Linux, A::Reboot) => {
            Some("systemctl reboot --no-ask-password || sudo -n systemctl reboot")
        }
        (MachineOs::Macos, A::Sleep) => Some("pmset sleepnow"),
        (MachineOs::Macos, A::Hibernate) => None,
        (MachineOs::Macos, A::Shutdown) => Some("sudo -n shutdown -h now"),
        (MachineOs::Macos, A::Reboot) => Some("sudo -n shutdown -r now"),
        // SetSuspendState with `Suspend` sleeps even where hibernation is on (the rundll32
        // route hibernates there).
        (MachineOs::Windows, A::Sleep) => Some(
            "Add-Type -AssemblyName System.Windows.Forms; \
             [void][System.Windows.Forms.Application]::SetSuspendState('Suspend', $false, $false)",
        ),
        (MachineOs::Windows, A::Hibernate) => Some("shutdown.exe /h"),
        (MachineOs::Windows, A::Shutdown) => Some("shutdown.exe /s /t 5"),
        (MachineOs::Windows, A::Reboot) => Some("shutdown.exe /r /t 5"),
    }
}

/// Reads and checks the file. `Ok(None)`: there is no file.
pub fn load(path: &Path) -> Result<Option<MachinesConfig>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    parse(&text).map(Some)
}

pub fn parse(text: &str) -> Result<MachinesConfig, String> {
    let raw: RawFile = toml::from_str(text)
        .map_err(|e| format!("machines.toml is not valid: {}", e.to_string().trim_end()))?;
    let interval_s = raw.interval.unwrap_or(DEFAULT_INTERVAL_S);
    if !(MIN_INTERVAL_S..=MAX_INTERVAL_S).contains(&interval_s) {
        return Err(format!(
            "interval = {interval_s}: it must be {MIN_INTERVAL_S}–{MAX_INTERVAL_S} seconds"
        ));
    }
    let history = raw.history.unwrap_or(DEFAULT_HISTORY);
    if !(1..=MAX_HISTORY).contains(&history) {
        return Err(format!("history = {history}: it must be 1–{MAX_HISTORY}"));
    }
    if raw.machine.len() > MAX_MACHINES {
        return Err(format!("at most {MAX_MACHINES} machines"));
    }
    let defaults = apply_thresholds(Thresholds::default(), &raw.thresholds, "[thresholds]")?;
    let mut names = BTreeSet::new();
    let mut machines = Vec::new();
    for m in raw.machine {
        let spec = machine(m, &defaults)?;
        if !names.insert(spec.name.clone()) {
            return Err(format!("machine {:?} is declared twice", spec.name));
        }
        machines.push(spec);
    }
    Ok(MachinesConfig {
        interval_s,
        history,
        machines,
    })
}

fn apply_thresholds(
    mut t: Thresholds,
    raw: &RawThresholds,
    at: &str,
) -> Result<Thresholds, String> {
    let percent = |v: Option<u8>, name: &str, into: &mut u8| -> Result<(), String> {
        if let Some(v) = v {
            if !(1..=100).contains(&v) {
                return Err(format!("{at} {name} = {v}: it must be 1–100"));
            }
            *into = v;
        }
        Ok(())
    };
    percent(raw.disk_percent, "disk_percent", &mut t.disk_percent)?;
    percent(raw.memory_percent, "memory_percent", &mut t.memory_percent)?;
    percent(raw.cpu_percent, "cpu_percent", &mut t.cpu_percent)?;
    if let Some(gb) = raw.disk_free_gb {
        if !(0.0..=100_000.0).contains(&gb) {
            return Err(format!("{at} disk_free_gb = {gb}: it must be 0–100000"));
        }
        t.disk_free_bytes = (gb * 1e9) as u64;
    }
    Ok(t)
}

fn machine(m: RawMachine, defaults: &Thresholds) -> Result<MachineSpec, String> {
    if !valid_name(&m.name) {
        return Err(format!(
            "machine name {:?}: use 1–32 lowercase letters, digits, '.', '_' or '-', starting \
             with a letter or digit",
            m.name
        ));
    }
    let at = format!("machine {:?}", m.name);
    let host = if m.host == "local" {
        Host::Local
    } else if valid_destination(&m.host) {
        Host::Ssh(m.host.clone())
    } else {
        return Err(format!(
            "{at}: host {:?} is not an ssh destination (no spaces, not starting with '-')",
            m.host
        ));
    };
    let os = match (m.os, &host) {
        (Some(os), _) => os,
        (None, Host::Local) => local_os(),
        (None, Host::Ssh(_)) => MachineOs::Linux,
    };
    for (field, value) in [("title", &m.title), ("group", &m.group)] {
        if let Some(v) = value
            && (v.is_empty() || v.chars().count() > 80 || v.chars().any(char::is_control))
        {
            return Err(format!("{at}: {field} must be 1–80 characters on one line"));
        }
    }
    let wake = m.wake.map(|w| wake(w, &at)).transpose()?;
    let mut power = Vec::new();
    for (action, value) in [
        (PowerAction::Sleep, m.power.sleep),
        (PowerAction::Hibernate, m.power.hibernate),
        (PowerAction::Shutdown, m.power.shutdown),
        (PowerAction::Reboot, m.power.reboot),
    ] {
        let command = match value {
            Some(c) if c.trim().is_empty() => None,
            Some(c) => {
                if c.contains('\0') || c.len() > 2000 {
                    return Err(format!(
                        "{at}: power.{} must be one command of at most 2000 bytes",
                        action.as_str()
                    ));
                }
                Some(c)
            }
            None => default_command(os, action).map(str::to_owned),
        };
        if let Some(command) = command {
            power.push((action, command));
        }
    }
    let thresholds =
        apply_thresholds(defaults.clone(), &m.thresholds, &format!("{at} thresholds"))?;
    Ok(MachineSpec {
        name: m.name,
        title: m.title,
        group: m.group,
        host,
        os,
        always_on: m.always_on,
        wake,
        power,
        thresholds,
    })
}

fn wake(w: RawWake, at: &str) -> Result<Wake, String> {
    let misplaced = if w.command.is_some() && w.interface.is_some() {
        Some("interface does not go with command (the command names its own)")
    } else if w.command.is_some() && w.broadcast.is_some() {
        Some("broadcast does not go with command (the command names its own)")
    } else if w.interface.is_some() && w.via.is_none() {
        Some("interface needs via (etherwake runs on the relay host)")
    } else if w.broadcast.is_some() && w.via.is_some() {
        Some("broadcast does not go with via (the relay runs etherwake on an interface)")
    } else {
        None
    };
    if let Some(why) = misplaced {
        return Err(format!("{at}: wake.{why}"));
    }
    if let Some(via) = &w.via
        && !valid_destination(via)
    {
        return Err(format!(
            "{at}: wake.via {via:?} is not an ssh destination (no spaces, not starting with '-')"
        ));
    }
    let mac = w
        .mac
        .as_deref()
        .map(|m| parse_mac(m).ok_or_else(|| format!("{at}: wake.mac {m:?} is not a MAC address")))
        .transpose()?;
    if let Some(command) = w.command {
        if command.trim().is_empty() || command.contains('\0') || command.len() > 2000 {
            return Err(format!("{at}: wake.command must be one non-empty command"));
        }
        let command = match mac {
            Some(mac) => command.replace("{mac}", &format_mac(&mac)),
            None => command,
        };
        return Ok(Wake::Command {
            via: w.via,
            command,
        });
    }
    let Some(mac) = mac else {
        return Err(format!("{at}: wake needs mac (or a command)"));
    };
    match w.via {
        Some(via) => {
            let interface = w.interface.unwrap_or_else(|| "br-lan".into());
            if interface.is_empty()
                || interface.len() > 64
                || interface.starts_with('-')
                || !interface
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err(format!(
                    "{at}: wake.interface {interface:?} is not an interface name"
                ));
            }
            Ok(Wake::Command {
                via: Some(via),
                command: format!("etherwake -i {interface} {}", format_mac(&mac)),
            })
        }
        None => {
            let broadcast = w.broadcast.unwrap_or_else(|| "255.255.255.255".into());
            if broadcast.parse::<std::net::Ipv4Addr>().is_err() {
                return Err(format!(
                    "{at}: wake.broadcast {broadcast:?} is not an IPv4 address"
                ));
            }
            Ok(Wake::Packet { mac, broadcast })
        }
    }
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    (1..=32).contains(&name.len())
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// An ssh destination: `alias`, `user@host`, `ssh://user@host:port`. Never an option.
pub fn valid_destination(host: &str) -> bool {
    (1..=255).contains(&host.len())
        && !host.starts_with('-')
        && !host.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub fn parse_mac(text: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = text.split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (byte, part) in mac.iter_mut().zip(parts) {
        if part.len() != 2 {
            return None;
        }
        *byte = u8::from_str_radix(part, 16).ok()?;
    }
    Some(mac)
}

pub fn format_mac(mac: &[u8; 6]) -> String {
    mac.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn local_os() -> MachineOs {
    if cfg!(windows) {
        MachineOs::Windows
    } else if cfg!(target_os = "macos") {
        MachineOs::Macos
    } else {
        MachineOs::Linux
    }
}

/// The commented example `hostler machines config --example` prints.
pub const EXAMPLE: &str = r#"# hostler machines: computers hostler watches and powers (hostler guide machines).
# Each machine is read over ssh with BatchMode: its key must work without a prompt.

interval = 60          # seconds between two reads of a machine (15–3600)
history = 60           # reads kept per machine for the charts

[thresholds]           # alerts, for every machine unless it sets its own
disk_percent = 90      # a disk alerts when it is this full (used share)
disk_free_gb = 20      # and has less free space than this
memory_percent = 95    # memory this full
cpu_percent = 95       # CPU this busy for three reads in a row

# A Linux server: always on, so not answering is an alert. Shutting it down needs --force:
# hostler cannot wake it again.
[[machine]]
name = "vps1"
title = "VPS in Amsterdam"
group = "vps"
host = "vps1"          # an ssh destination; aliases from ~/.ssh/config work
os = "linux"
always_on = true

# A Windows PC woken by the router, which sends the magic packet (etherwake).
[[machine]]
name = "desktop"
group = "home"
host = "desktop"
os = "windows"
wake = { via = "router", mac = "02:00:00:00:00:01", interface = "br-lan" }

# A Mac in the same network, woken by a packet from this machine.
[[machine]]
name = "mini"
host = "user@mini.local"
os = "macos"
wake = { mac = "a0:b1:c2:00:00:02", broadcast = "192.168.1.255" }
power = { shutdown = "" }   # "" removes an action; any other text replaces the command

# This machine itself, read without ssh.
[[machine]]
name = "this-mac"
host = "local"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_parses() {
        let config = parse(EXAMPLE).unwrap();
        assert_eq!(config.interval_s, 60);
        assert_eq!(config.machines.len(), 4);
        let desktop = &config.machines[1];
        assert_eq!(
            desktop.wake,
            Some(Wake::Command {
                via: Some("router".into()),
                command: "etherwake -i br-lan 02:00:00:00:00:01".into()
            })
        );
        assert_eq!(
            desktop.actions(),
            vec![
                PowerAction::Wake,
                PowerAction::Sleep,
                PowerAction::Hibernate,
                PowerAction::Shutdown,
                PowerAction::Reboot
            ]
        );
        let mini = &config.machines[2];
        assert!(matches!(mini.wake, Some(Wake::Packet { .. })));
        assert_eq!(
            mini.actions(),
            vec![PowerAction::Wake, PowerAction::Sleep, PowerAction::Reboot]
        );
        assert_eq!(config.machines[3].host, Host::Local);
        assert!(config.machines[3].actions().is_empty());
        assert_eq!(config.machines[0].thresholds.disk_percent, 90);
        assert_eq!(
            config.machines[0].thresholds.disk_free_bytes,
            20_000_000_000
        );
    }

    #[test]
    fn empty_file_is_no_machines() {
        assert_eq!(parse("").unwrap(), MachinesConfig::default());
    }

    #[test]
    fn rejects_bad_input() {
        for (text, needle) in [
            ("[[machine]]\nname = \"A\"\nhost = \"h\"", "machine name"),
            (
                "[[machine]]\nname = \"a\"\nhost = \"-oProxyCommand=x\"",
                "not an ssh destination",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\n[[machine]]\nname = \"a\"\nhost = \"g\"",
                "twice",
            ),
            ("interval = 1", "interval"),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { mac = \"zz\" }",
                "MAC",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { via = \"r\" }",
                "needs mac",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nhots = 1",
                "not valid",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nos = \"bsd\"",
                "not valid",
            ),
            ("[thresholds]\ndisk_percent = 0", "disk_percent"),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { via = \"r\", mac = \"00:11:22:33:44:55\", interface = \"a b\" }",
                "interface",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { via = \"r\", mac = \"00:11:22:33:44:55\", interface = \"-x\" }",
                "not an interface name",
            ),
            (
                &format!(
                    "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = {{ via = \"r\", mac = \"00:11:22:33:44:55\", interface = \"{}\" }}",
                    "e".repeat(65)
                ),
                "not an interface name",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { mac = \"00:11:22:33:44:55\", interface = \"eth0\" }",
                "interface needs via",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { via = \"r\", mac = \"00:11:22:33:44:55\", broadcast = \"10.0.0.255\" }",
                "broadcast does not go with via",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { via = \"r\", command = \"wol\", interface = \"eth0\" }",
                "interface does not go with command",
            ),
            (
                "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { command = \"wol\", broadcast = \"10.0.0.255\" }",
                "broadcast does not go with command",
            ),
            ("history = 361", "history"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(needle), "{text:?}: {e}");
        }
    }

    #[test]
    fn wake_command_takes_the_mac() {
        let config = parse(
            "[[machine]]\nname = \"a\"\nhost = \"h\"\nwake = { mac = \"00-11-22-AA-BB-CC\", command = \"wol {mac}\" }",
        )
        .unwrap();
        assert_eq!(
            config.machines[0].wake,
            Some(Wake::Command {
                via: None,
                command: "wol 00:11:22:aa:bb:cc".into()
            })
        );
    }

    #[test]
    fn per_machine_thresholds_override_defaults() {
        let config = parse(
            "[thresholds]\ndisk_percent = 80\n[[machine]]\nname = \"a\"\nhost = \"h\"\nthresholds = { memory_percent = 70 }",
        )
        .unwrap();
        let t = &config.machines[0].thresholds;
        assert_eq!((t.disk_percent, t.memory_percent), (80, 70));
    }

    #[test]
    fn os_defaults() {
        let config = parse("[[machine]]\nname = \"a\"\nhost = \"h\"").unwrap();
        assert_eq!(config.machines[0].os, MachineOs::Linux);
        assert_eq!(
            config.machines[0].command(PowerAction::Reboot),
            Some("systemctl reboot --no-ask-password || sudo -n systemctl reboot")
        );
        assert!(config.machines[0].wake.is_none());
    }
}
