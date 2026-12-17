//! Machines (P7): the person's other computers, declared in `machines.toml` in hostler's home.
//! The service reads each one over `ssh` on a schedule (CPU, memory, disks and their load) and
//! sends it power actions: wake (Wake-on-LAN, directly or through a relay host), sleep,
//! hibernate, shut down and reboot.
//!
//! Percentages are whole numbers (0–100) and sizes are bytes, so every contract type stays `Eq`.

use serde::{Deserialize, Serialize};

/// The operating system a machine runs; it picks the probe script and the default power
/// commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MachineOs {
    Linux,
    Macos,
    Windows,
}

impl MachineOs {
    pub fn as_str(self) -> &'static str {
        match self {
            MachineOs::Linux => "linux",
            MachineOs::Macos => "macos",
            MachineOs::Windows => "windows",
        }
    }
}

/// What the service last learned about a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MachineState {
    /// Not read yet since the service started or the configuration changed.
    Unknown,
    /// The last read answered.
    Online,
    /// The last read could not reach it (off, asleep, or no route).
    Offline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Wake,
    Sleep,
    Hibernate,
    Shutdown,
    Reboot,
}

impl PowerAction {
    pub const ALL: [PowerAction; 5] = [
        PowerAction::Wake,
        PowerAction::Sleep,
        PowerAction::Hibernate,
        PowerAction::Shutdown,
        PowerAction::Reboot,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            PowerAction::Wake => "wake",
            PowerAction::Sleep => "sleep",
            PowerAction::Hibernate => "hibernate",
            PowerAction::Shutdown => "shutdown",
            PowerAction::Reboot => "reboot",
        }
    }

    pub fn parse(s: &str) -> Option<PowerAction> {
        PowerAction::ALL.into_iter().find(|a| a.as_str() == s)
    }

    /// Leaves the machine unreachable until something wakes it.
    pub fn turns_off(self) -> bool {
        matches!(
            self,
            PowerAction::Sleep | PowerAction::Hibernate | PowerAction::Shutdown
        )
    }
}

/// One mounted file system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct DiskUsage {
    /// The mount point (`/`, `/home`) or the drive (`C:`).
    pub mount: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    /// Used share of `total_bytes`, 0–100.
    pub used_percent: u8,
    /// The OS disk identified by the probe.
    #[serde(default)]
    pub system: bool,
    /// Whether this disk raises alerts under the current configuration.
    #[serde(default)]
    pub alerts: bool,
}

/// One read of a machine.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MachineMetrics {
    pub hostname: Option<String>,
    /// `Ubuntu 22.04.5 LTS`, `macOS 26.1`, `Windows 11 Pro 10.0.26200`.
    pub os_name: Option<String>,
    pub uptime_s: Option<u64>,
    pub cpus: Option<u32>,
    /// Busy share of all CPUs over about one second, 0–100.
    pub cpu_percent: Option<u8>,
    /// The 1, 5 and 15 minute load averages times 100 (Linux and macOS).
    pub load_x100: Option<Vec<u32>>,
    pub memory_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    /// Used share of memory (total minus available), 0–100.
    pub memory_percent: Option<u8>,
    pub swap_total_bytes: Option<u64>,
    pub swap_used_bytes: Option<u64>,
    pub disks: Vec<DiskUsage>,
    /// The busiest disk's busy share over about one second, 0–100 (Linux and Windows).
    pub disk_busy_percent: Option<u8>,
    /// Bytes read and written per second, every disk together, over about one second.
    pub disk_read_bps: Option<u64>,
    pub disk_write_bps: Option<u64>,
}

impl MachineMetrics {
    /// The fullest disk.
    pub fn fullest_disk(&self) -> Option<&DiskUsage> {
        self.disks.iter().max_by_key(|d| d.used_percent)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    Disk,
    Memory,
    Cpu,
    /// A machine marked `always_on` did not answer.
    Unreachable,
}

/// A threshold the last read crossed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MachineAlert {
    pub kind: AlertKind,
    pub message: String,
    /// The disk of a `disk` alert.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<String>,
    /// The threshold that fired, for `disk`, `memory` and `cpu` alerts: what
    /// `machines.thresholds` changes to make the alert go away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<AlertLimit>,
}

/// The threshold an alert crossed. A disk alerts when it is at least `percent` full **and** has
/// less than `free_bytes` free; memory and CPU alert at `percent`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct AlertLimit {
    pub percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
}

/// The thresholds a machine's alerts follow: `machines.toml`'s `[thresholds]`, the machine's
/// own `thresholds` over them, and per disk its `disks` entry over those.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MachineThresholds {
    pub disk_percent: u8,
    pub disk_free_bytes: u64,
    pub memory_percent: u8,
    pub cpu_percent: u8,
    /// Disks with an alert switch or thresholds of their own, by mount point.
    #[serde(default)]
    pub disks: Vec<DiskThresholds>,
}

/// One disk's own thresholds (the machine's where the disk sets none).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct DiskThresholds {
    pub mount: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<bool>,
    /// At least one threshold is set on the disk itself.
    #[serde(default)]
    pub own_thresholds: bool,
    pub disk_percent: u8,
    pub disk_free_bytes: u64,
}

/// One point of a machine's recent history (the last hour by default).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MachineSample {
    pub at_ms: i64,
    pub online: bool,
    pub cpu_percent: Option<u8>,
    pub memory_percent: Option<u8>,
    /// The main disk's used share.
    pub disk_percent: Option<u8>,
    pub disk_busy_percent: Option<u8>,
}

/// A power action the service sent and is still watching.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PendingPower {
    pub action: PowerAction,
    pub since_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PowerResult {
    /// The machine reached the action's end state (awake again, or gone).
    Done,
    /// It did not within the watch window.
    TimedOut,
    /// The command itself failed.
    Failed,
}

/// The last power action's outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PowerRecord {
    pub action: PowerAction,
    pub at_ms: i64,
    pub result: PowerResult,
    pub message: String,
}

/// One machine as the service sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MachineView {
    pub name: String,
    /// A longer label from the configuration (`title`).
    pub title: Option<String>,
    /// A free grouping word (`vps`, `t3`, …).
    pub group: Option<String>,
    /// The `ssh` destination (an alias from `~/.ssh/config` works), or `local`.
    pub host: String,
    pub os: MachineOs,
    /// Expected to answer at all times: not answering is an alert.
    pub always_on: bool,
    /// The power actions configured for it, in `PowerAction::ALL` order.
    pub actions: Vec<PowerAction>,
    pub state: MachineState,
    pub last_seen_ms: Option<i64>,
    pub last_probe_ms: Option<i64>,
    /// Why the last read failed.
    pub probe_error: Option<String>,
    pub metrics: Option<MachineMetrics>,
    /// The mount shown in the list and history.
    pub main_disk: Option<String>,
    /// The configured mount, even when absent from the last read.
    pub main_disk_setting: Option<String>,
    pub alerts: Vec<MachineAlert>,
    /// The thresholds its alerts follow.
    pub thresholds: MachineThresholds,
    pub pending: Option<PendingPower>,
    pub last_power: Option<PowerRecord>,
    pub history: Vec<MachineSample>,
}

/// `machines.snapshot`'s and `machines.refresh`'s answer and `machines.changed`'s data.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MachinesSnapshot {
    /// `machines.toml` in hostler's home.
    pub config_path: String,
    /// Whether that file exists.
    pub configured: bool,
    /// Why the file could not be used; the machines of the last good read stay listed.
    pub config_error: Option<String>,
    /// Seconds between two reads of a machine.
    pub interval_s: u32,
    pub machines: Vec<MachineView>,
    pub at_ms: i64,
    /// The last event `seq` assigned when it was read; in a `machines.changed` event, that
    /// event's own `seq` (spec §6.2).
    pub as_of_seq: u64,
}

/// `machines.power`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PowerRequest {
    pub machine: String,
    pub action: PowerAction,
    /// Needed to put a machine to sleep or shut it down when no wake method is configured for
    /// it: nothing in hostler could bring it back.
    #[serde(default)]
    pub force: bool,
    /// Answer once the checks passed, before the command is sent (the app: a long send never
    /// holds its connection). A failure to send is then only in `last_power`.
    #[serde(default)]
    pub background: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DiskAlert {
    On,
    Off,
    Default,
}

/// `machines.main_disk`: omit the mount to restore the system disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct MainDiskRequest {
    pub machine: String,
    pub mount: Option<String>,
}

/// `machines.thresholds`' params: changes one machine's thresholds in `machines.toml` (comments
/// and layout kept). With `mount`, the disk's thresholds and alert switch; without it,
/// the machine's thresholds. `reset` clears thresholds only, before writing the given values.
/// The answer is the snapshot after the file was re-read, with alerts recomputed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ThresholdsRequest {
    pub machine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_percent: Option<u8>,
    /// Written to the file in GB (`disk_free_gb`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<u8>,
    #[serde(default)]
    pub reset: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<DiskAlert>,
}

/// `machines.power`'s answer: the command was sent (or, with `background`, is being sent). The
/// service then watches the machine and reports the end in `last_power`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PowerOutcome {
    pub machine: String,
    pub action: PowerAction,
    pub message: String,
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn metrics() -> MachineMetrics {
        MachineMetrics {
            hostname: Some("vps1".into()),
            os_name: Some("Ubuntu 22.04.5 LTS".into()),
            uptime_s: Some(7_717_950),
            cpus: Some(1),
            cpu_percent: Some(3),
            load_x100: Some(vec![39, 17, 6]),
            memory_total_bytes: Some(1_003_831_296),
            memory_available_bytes: Some(466_685_952),
            memory_percent: Some(54),
            swap_total_bytes: Some(1_073_737_728),
            swap_used_bytes: Some(92_798_976),
            disks: vec![DiskUsage {
                mount: "/".into(),
                total_bytes: 10_477_203_456,
                free_bytes: 3_700_011_008,
                used_percent: 63,
                system: true,
                alerts: true,
            }],
            disk_busy_percent: Some(1),
            disk_read_bps: Some(8192),
            disk_write_bps: Some(0),
        }
    }

    pub fn snapshot() -> MachinesSnapshot {
        MachinesSnapshot {
            config_path: "/home/u/.hostler/machines.toml".into(),
            configured: true,
            config_error: None,
            interval_s: 60,
            machines: vec![MachineView {
                name: "vps1".into(),
                title: Some("VPS in Amsterdam".into()),
                group: Some("vps".into()),
                host: "vps1".into(),
                os: MachineOs::Linux,
                always_on: true,
                actions: vec![PowerAction::Shutdown, PowerAction::Reboot],
                state: MachineState::Online,
                last_seen_ms: Some(1_700_000_000_000),
                last_probe_ms: Some(1_700_000_000_000),
                probe_error: None,
                metrics: Some(metrics()),
                main_disk: Some("/".into()),
                main_disk_setting: Some("/".into()),
                alerts: vec![MachineAlert {
                    kind: AlertKind::Disk,
                    message: "/ is 91% full (0.9 GB free)".into(),
                    mount: Some("/".into()),
                    limit: Some(AlertLimit {
                        percent: 80,
                        free_bytes: Some(20_000_000_000),
                    }),
                }],
                thresholds: MachineThresholds {
                    disk_percent: 80,
                    disk_free_bytes: 20_000_000_000,
                    memory_percent: 95,
                    cpu_percent: 95,
                    disks: vec![DiskThresholds {
                        mount: "/data".into(),
                        alert: Some(false),
                        own_thresholds: true,
                        disk_percent: 97,
                        disk_free_bytes: 20_000_000_000,
                    }],
                },
                pending: Some(PendingPower {
                    action: PowerAction::Reboot,
                    since_ms: 1_699_999_990_000,
                }),
                last_power: Some(PowerRecord {
                    action: PowerAction::Reboot,
                    at_ms: 1_699_999_000_000,
                    result: PowerResult::Done,
                    message: "back after 41 s".into(),
                }),
                history: vec![MachineSample {
                    at_ms: 1_700_000_000_000,
                    online: true,
                    cpu_percent: Some(3),
                    memory_percent: Some(54),
                    disk_percent: Some(63),
                    disk_busy_percent: Some(1),
                }],
            }],
            at_ms: 1_700_000_000_000,
            as_of_seq: 7,
        }
    }

    pub fn power_outcome() -> PowerOutcome {
        PowerOutcome {
            machine: "vps1".into(),
            action: PowerAction::Reboot,
            message: "reboot sent to vps1".into(),
        }
    }

    pub fn thresholds_request() -> ThresholdsRequest {
        ThresholdsRequest {
            machine: "vps1".into(),
            mount: Some("/".into()),
            disk_percent: Some(95),
            disk_free_bytes: None,
            memory_percent: None,
            cpu_percent: None,
            reset: false,
            alert: Some(DiskAlert::On),
        }
    }
}
