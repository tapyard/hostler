//! `hostler machines …` (P7): the person's other computers — their state, load and disks, and
//! power actions. Every read has `--json` = the contract's `Envelope<…>`.

use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Subcommand};

use crate::cli::output::{call, columns, errln, outln, report};
use crate::contract::machines::{
    DiskAlert, MachineState, MachineThresholds, MachineView, MachinesSnapshot, MainDiskRequest,
    PowerAction, PowerOutcome, PowerRequest, PowerResult, ThresholdsRequest,
};
use crate::contract::wire::Request;
use crate::contract::{ErrorCode, HostlerError};
use crate::machines::config;
use crate::machines::service::{human_bytes, now_ms};
use crate::secrets::sanitize_for_terminal as safe;

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct MachinesArgs {
    #[command(subcommand)]
    pub command: Option<MachinesCommand>,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum MachinesCommand {
    /// Every machine: state, CPU, memory, the main disk, disk load, alerts (the default).
    List {
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// One machine: every disk, swap, load averages, the last power action, recent history.
    Show {
        machine: String,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// Read the machine (or every machine) now instead of on the interval.
    Refresh {
        machine: Option<String>,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// Wake a machine: a magic packet from here, or a command on its relay host.
    Wake(PowerArgs),
    /// Put a machine to sleep.
    Sleep(PowerArgs),
    /// Hibernate a machine.
    Hibernate(PowerArgs),
    /// Shut a machine down.
    Shutdown(PowerArgs),
    /// Reboot a machine.
    Reboot(PowerArgs),
    /// Change when a machine's alerts fire: its own thresholds, or with --disk one disk's.
    /// Writes machines.toml (comments kept); alerts follow at once.
    Threshold(ThresholdArgs),
    /// Switch one disk's alerts on or off; `default`: only the system disk alerts.
    /// Writes machines.toml (comments kept); alerts follow at once.
    Alerts(AlertsArgs),
    /// The disk the machines list shows; without a mount, the system disk again.
    /// Writes machines.toml (comments kept).
    MainDisk(MainDiskArgs),
    /// Where `machines.toml` is and whether it is valid; `--example` prints a commented one.
    Config {
        /// Print a commented example configuration.
        #[arg(long)]
        example: bool,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct PowerArgs {
    pub machine: String,
    /// Sleep, hibernate or shut down a machine that has no wake method.
    #[arg(long)]
    pub force: bool,
    /// Wait until the machine is up again (wake, reboot) or gone (sleep, hibernate, shutdown).
    #[arg(long)]
    pub wait: bool,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ThresholdArgs {
    pub machine: String,
    /// One disk, by its mount point as `hostler machines show` lists it (`/`, `/Volumes/Backup`,
    /// `D:`); only --disk-percent and --disk-free-gb apply to it.
    #[arg(long, value_name = "MOUNT")]
    pub disk: Option<String>,
    /// A disk alerts when it is at least this full (1–100) …
    #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u8).range(1..=100))]
    pub disk_percent: Option<u8>,
    /// … and has less free space than this, in GB (0: never).
    #[arg(long, value_name = "GB")]
    pub disk_free_gb: Option<f64>,
    /// Memory alerts at this share used (1–100).
    #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u8).range(1..=100))]
    pub memory_percent: Option<u8>,
    /// CPU alerts at this load for three reads in a row (1–100).
    #[arg(long, value_name = "PERCENT", value_parser = clap::value_parser!(u8).range(1..=100))]
    pub cpu_percent: Option<u8>,
    /// Remove what the machine (or with --disk, the disk) set, back to the defaults; values
    /// given with it are written after.
    #[arg(long)]
    pub reset: bool,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct AlertsArgs {
    pub machine: String,
    /// The disk's mount point as `hostler machines show` lists it (`/`, `D:`).
    pub mount: String,
    #[arg(value_enum)]
    pub switch: AlertSwitch,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum AlertSwitch {
    On,
    Off,
    /// On for the system disk only.
    Default,
}

#[derive(Debug, Args)]
pub struct MainDiskArgs {
    pub machine: String,
    /// The disk's mount point as `hostler machines show` lists it; omit it for the system disk.
    pub mount: Option<String>,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

fn runtime() -> Option<tokio::runtime::Runtime> {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => Some(rt),
        Err(e) => {
            errln!("[hostler] cannot start the async runtime: {e}");
            None
        }
    }
}

pub fn main(args: MachinesArgs) -> ExitCode {
    let command = args
        .command
        .unwrap_or(MachinesCommand::List { json: args.json });
    if let MachinesCommand::Config { example, json } = command {
        return config_main(example, json);
    }
    let Some(rt) = runtime() else {
        return ExitCode::FAILURE;
    };
    rt.block_on(async move {
        match command {
            MachinesCommand::List { json } => report(
                call::<MachinesSnapshot>(Request::MachinesSnapshot).await,
                json,
                print_list,
            ),
            MachinesCommand::Refresh { machine, json } => report(
                call::<MachinesSnapshot>(Request::MachinesRefresh {
                    machine,
                    wait: true,
                })
                .await,
                json,
                print_list,
            ),
            MachinesCommand::Show { machine, json } => {
                let result = call::<MachinesSnapshot>(Request::MachinesSnapshot)
                    .await
                    .and_then(|s| {
                        s.machines
                            .into_iter()
                            .find(|m| m.name == machine)
                            .ok_or_else(|| unknown(&machine))
                    });
                report(result, json, print_show)
            }
            MachinesCommand::Wake(a) => power(PowerAction::Wake, a).await,
            MachinesCommand::Sleep(a) => power(PowerAction::Sleep, a).await,
            MachinesCommand::Hibernate(a) => power(PowerAction::Hibernate, a).await,
            MachinesCommand::Shutdown(a) => power(PowerAction::Shutdown, a).await,
            MachinesCommand::Reboot(a) => power(PowerAction::Reboot, a).await,
            MachinesCommand::Threshold(a) => threshold(a).await,
            MachinesCommand::Alerts(a) => alerts(a).await,
            MachinesCommand::MainDisk(a) => main_disk(a).await,
            MachinesCommand::Config { .. } => unreachable!("handled above"),
        }
    })
}

fn unknown(name: &str) -> HostlerError {
    HostlerError {
        code: ErrorCode::UnknownResource,
        message: format!("no machine named {name:?} in machines.toml"),
        details: serde_json::json!({ "machine": name }),
        recovery: Some("hostler machines".into()),
    }
}

/// `machines config`: read here, without the service.
#[derive(serde::Serialize)]
struct ConfigReport {
    path: String,
    exists: bool,
    error: Option<String>,
    machines: Vec<String>,
}

fn config_main(example: bool, json: bool) -> ExitCode {
    if example {
        crate::cli::output::out!("{}", config::EXAMPLE);
        return ExitCode::SUCCESS;
    }
    let paths = match crate::client::resolve_paths() {
        Ok(p) => p,
        Err(e) => return report::<ConfigReport>(Err(e), json, |_| {}),
    };
    let path = crate::project::display_path(&paths.machines);
    let (exists, error, machines) = match config::load(&paths.machines) {
        Ok(None) => (false, None, Vec::new()),
        Ok(Some(c)) => (true, None, c.machines.into_iter().map(|m| m.name).collect()),
        Err(e) => (true, Some(e), Vec::new()),
    };
    let failed = error.is_some();
    let code = report(
        Ok::<_, HostlerError>(ConfigReport {
            path,
            exists,
            error,
            machines,
        }),
        json,
        |r| {
            outln!("{}", safe(&r.path));
            match (&r.error, r.exists) {
                (Some(e), _) => outln!("invalid: {}", safe(e)),
                (None, false) => outln!(
                    "not created yet; start from `hostler machines config --example > \"{}\"`",
                    safe(&r.path)
                ),
                (None, true) if r.machines.is_empty() => outln!("valid, no machines"),
                (None, true) => outln!("valid: {}", r.machines.join(", ")),
            }
        },
    );
    if failed { ExitCode::FAILURE } else { code }
}

async fn threshold(args: ThresholdArgs) -> ExitCode {
    let disk_free_bytes = match args.disk_free_gb {
        Some(gb) if !(0.0..=config::MAX_FREE_GB).contains(&gb) => {
            let e = HostlerError {
                code: ErrorCode::BadRequest,
                message: format!("--disk-free-gb {gb}: it must be 0–100000"),
                details: serde_json::Value::Null,
                recovery: None,
            };
            return report::<MachineView>(Err(e), args.json, |_| {});
        }
        Some(gb) => Some((gb * 1e9).round() as u64),
        None => None,
    };
    let result = call::<MachinesSnapshot>(Request::MachinesThresholds(ThresholdsRequest {
        machine: args.machine.clone(),
        mount: args.disk.clone(),
        disk_percent: args.disk_percent,
        disk_free_bytes,
        memory_percent: args.memory_percent,
        cpu_percent: args.cpu_percent,
        reset: args.reset,
        alert: None,
    }))
    .await
    .and_then(|s| machine_of(s, &args.machine));
    if let (Ok(m), Some(mount)) = (&result, &args.disk) {
        note_unseen(m, mount, "the threshold applies");
    }
    report(result, args.json, |m| {
        print_thresholds(&m.thresholds);
        if m.alerts.is_empty() {
            outln!("  alerts   none");
        }
        for a in &m.alerts {
            outln!("  alert    {}", safe(&a.message));
        }
    })
}

fn machine_of(s: MachinesSnapshot, name: &str) -> Result<MachineView, HostlerError> {
    s.machines
        .into_iter()
        .find(|m| m.name == name)
        .ok_or_else(|| unknown(name))
}

/// A mount point the last read did not see is likely a typo; the change is written anyway (the
/// disk may be unplugged now).
fn note_unseen(m: &MachineView, mount: &str, what: &str) {
    if let Some(x) = &m.metrics
        && !x.disks.iter().any(|d| d.mount == mount)
    {
        let seen: Vec<&str> = x.disks.iter().map(|d| d.mount.as_str()).collect();
        errln!(
            "[hostler] note: {} had no disk {} at its last read (it had {}); {what} once it \
             shows up",
            safe(&m.name),
            safe(mount),
            safe(&seen.join(", "))
        );
    }
}

async fn alerts(args: AlertsArgs) -> ExitCode {
    let alert = match args.switch {
        AlertSwitch::On => DiskAlert::On,
        AlertSwitch::Off => DiskAlert::Off,
        AlertSwitch::Default => DiskAlert::Default,
    };
    let result = call::<MachinesSnapshot>(Request::MachinesThresholds(ThresholdsRequest {
        machine: args.machine.clone(),
        mount: Some(args.mount.clone()),
        disk_percent: None,
        disk_free_bytes: None,
        memory_percent: None,
        cpu_percent: None,
        reset: false,
        alert: Some(alert),
    }))
    .await
    .and_then(|s| machine_of(s, &args.machine));
    let state = match args.switch {
        AlertSwitch::On => "on",
        AlertSwitch::Off => "off",
        AlertSwitch::Default => "back to the default (on for the system disk only)",
    };
    if let Ok(m) = &result {
        if !args.json {
            outln!(
                "{}: disk {} alerts {state}",
                safe(&m.name),
                safe(&args.mount)
            );
        }
        note_unseen(m, &args.mount, "the switch applies");
    }
    report(result, args.json, |_| {})
}

async fn main_disk(args: MainDiskArgs) -> ExitCode {
    let result = call::<MachinesSnapshot>(Request::MachinesMainDisk(MainDiskRequest {
        machine: args.machine.clone(),
        mount: args.mount.clone(),
    }))
    .await
    .and_then(|s| machine_of(s, &args.machine));
    if let Ok(m) = &result {
        match &args.mount {
            Some(mount) => {
                if !args.json {
                    outln!("{}: the main disk is {}", safe(&m.name), safe(mount));
                }
                note_unseen(m, mount, "the list shows it");
            }
            None if !args.json => {
                outln!("{}: the main disk is the system disk again", safe(&m.name))
            }
            None => {}
        }
    }
    report(result, args.json, |_| {})
}

/// `90% full and under 20.0 GB free`.
fn disk_rule(percent: u8, free_bytes: u64) -> String {
    if free_bytes == 0 {
        "never (free space limit 0)".to_owned()
    } else {
        format!("{percent}% full and under {} free", human_bytes(free_bytes))
    }
}

fn print_thresholds(t: &MachineThresholds) {
    outln!(
        "  limits   disk {} · memory {}% · CPU {}%",
        disk_rule(t.disk_percent, t.disk_free_bytes),
        t.memory_percent,
        t.cpu_percent
    );
    for d in t.disks.iter().filter(|d| d.own_thresholds) {
        outln!(
            "  limit    {} {}",
            safe(&d.mount),
            disk_rule(d.disk_percent, d.disk_free_bytes)
        );
    }
}

async fn power(action: PowerAction, args: PowerArgs) -> ExitCode {
    let started = now_ms();
    let sent = call::<PowerOutcome>(Request::MachinesPower(PowerRequest {
        machine: args.machine.clone(),
        action,
        force: args.force,
        background: false,
    }))
    .await;
    let Ok(outcome) = sent else {
        return report(sent, args.json, |_| {});
    };
    if !args.wait {
        return report(Ok::<_, HostlerError>(outcome), args.json, |o| {
            outln!("{}: {}", safe(&o.machine), safe(&o.message));
        });
    }
    if !args.json {
        outln!("{}: {}", safe(&outcome.machine), safe(&outcome.message));
        outln!("waiting for {} …", safe(&outcome.machine));
    }
    // The service watches for up to 10 min (reboot); a little longer here.
    let deadline = started + 11 * 60_000;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let snapshot = match call::<MachinesSnapshot>(Request::MachinesSnapshot).await {
            Ok(s) => s,
            Err(e) => return report::<MachineView>(Err(e), args.json, |_| {}),
        };
        let Some(m) = snapshot
            .machines
            .into_iter()
            .find(|m| m.name == args.machine)
        else {
            return report::<MachineView>(Err(unknown(&args.machine)), args.json, |_| {});
        };
        let watched = m.pending.as_ref().is_some_and(|p| p.action == action);
        let timed_out = now_ms() > deadline;
        if watched && !timed_out {
            continue;
        }
        // The watch of this action has ended: its record, or nothing when another action took
        // its place or the watch was dropped (a service restart, a changed machines.toml).
        let record = m
            .last_power
            .as_ref()
            .filter(|r| r.action == action && r.at_ms >= started);
        let ok = record.is_some_and(|r| r.result == PowerResult::Done);
        let replaced_by = m.pending.as_ref().map(|p| p.action).or(m
            .last_power
            .as_ref()
            .filter(|r| r.action != action && r.at_ms >= started)
            .map(|r| r.action));
        if args.json {
            report(Ok::<_, HostlerError>(m), true, |_| {});
        } else {
            match (record, replaced_by) {
                (Some(r), _) => outln!(
                    "{}: {} {}: {}",
                    safe(&m.name),
                    r.action.as_str(),
                    result_word(r.result),
                    safe(&r.message)
                ),
                (None, _) if timed_out => {
                    outln!("{}: still waiting; giving up here", safe(&m.name))
                }
                (None, Some(other)) => outln!(
                    "{}: {} was replaced by {} before it finished",
                    safe(&m.name),
                    action.as_str(),
                    other.as_str()
                ),
                (None, None) => outln!(
                    "{}: the service stopped watching {} without a result (restarted, or \
                     machines.toml changed)",
                    safe(&m.name),
                    action.as_str()
                ),
            }
        }
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
}

fn result_word(r: PowerResult) -> &'static str {
    match r {
        PowerResult::Done => "done",
        PowerResult::TimedOut => "timed out",
        PowerResult::Failed => "failed",
    }
}

fn state_word(m: &MachineView) -> String {
    if let Some(p) = &m.pending {
        return match p.action {
            PowerAction::Wake => "waking".into(),
            PowerAction::Reboot => "rebooting".into(),
            PowerAction::Sleep => "going to sleep".into(),
            PowerAction::Hibernate => "hibernating".into(),
            PowerAction::Shutdown => "shutting down".into(),
        };
    }
    match m.state {
        MachineState::Unknown => "not read yet".into(),
        MachineState::Online => "online".into(),
        MachineState::Offline => "offline".into(),
    }
}

/// `3d`, `5h`, `12m`, `40s`.
pub fn short_duration(seconds: u64) -> String {
    match seconds {
        s if s >= 86_400 => format!("{}d", s / 86_400),
        s if s >= 3600 => format!("{}h", s / 3600),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

fn ago(at_ms: i64) -> String {
    let s = ((now_ms() - at_ms) / 1000).max(0) as u64;
    format!("{} ago", short_duration(s))
}

fn pct(v: Option<u8>) -> String {
    v.map_or("-".into(), |p| format!("{p}%"))
}

fn print_list(s: &MachinesSnapshot) {
    if let Some(e) = &s.config_error {
        errln!("[hostler] machines.toml: {}", safe(e));
    }
    if !s.configured {
        outln!(
            "No machines yet. Create {} — `hostler machines config --example` prints a start.",
            safe(&s.config_path)
        );
        return;
    }
    if s.machines.is_empty() {
        outln!("No machines in {}.", safe(&s.config_path));
        return;
    }
    let mut rows = vec![
        [
            "MACHINE", "STATE", "CPU", "MEMORY", "DISK", "DISK I/O", "UPTIME",
        ]
        .map(String::from)
        .to_vec(),
    ];
    for m in &s.machines {
        let mut row = vec![safe(&m.name), state_word(m)];
        match (&m.metrics, m.state) {
            (Some(x), MachineState::Online) => {
                row.push(pct(x.cpu_percent));
                row.push(match (x.memory_percent, x.memory_total_bytes) {
                    (Some(p), Some(t)) => format!("{p}% of {}", human_bytes(t)),
                    _ => "-".into(),
                });
                let main = m
                    .main_disk
                    .as_ref()
                    .and_then(|mount| x.disks.iter().find(|d| &d.mount == mount));
                row.push(match main {
                    Some(d) => format!(
                        "{}% {} ({} free)",
                        d.used_percent,
                        safe(&d.mount),
                        human_bytes(d.free_bytes)
                    ),
                    None => "-".into(),
                });
                row.push(
                    match (x.disk_busy_percent, x.disk_read_bps, x.disk_write_bps) {
                        (Some(b), _, _) => format!("{b}%"),
                        (None, Some(r), w) => format!("{}/s", human_bytes(r + w.unwrap_or(0))),
                        _ => "-".into(),
                    },
                );
                row.push(x.uptime_s.map_or("-".into(), short_duration));
            }
            _ => {
                row.extend(["-", "-", "-", "-"].map(String::from));
                row.push(match m.last_seen_ms {
                    Some(at) => format!("seen {}", ago(at)),
                    None => "-".into(),
                });
            }
        }
        rows.push(row);
    }
    for line in columns(&rows) {
        outln!("{line}");
    }
    for m in &s.machines {
        for a in &m.alerts {
            outln!("! {}: {}", safe(&m.name), safe(&a.message));
        }
        if let Some(r) = &m.last_power
            && r.result != PowerResult::Done
            && now_ms() - r.at_ms < 3_600_000
        {
            outln!(
                "! {}: {} {} {}: {}",
                safe(&m.name),
                r.action.as_str(),
                result_word(r.result),
                ago(r.at_ms),
                safe(&r.message)
            );
        }
    }
}

/// `hostler status`'s machines line: `Machines: 3 online, 1 offline; 2 alerts (hostler machines)`.
pub fn status_line(s: &MachinesSnapshot) -> Option<String> {
    if s.machines.is_empty() {
        return s
            .config_error
            .as_ref()
            .map(|e| format!("Machines: machines.toml is invalid: {}", safe(e)));
    }
    let count = |state: MachineState| s.machines.iter().filter(|m| m.state == state).count();
    let mut parts = vec![format!("{} online", count(MachineState::Online))];
    let offline = count(MachineState::Offline);
    if offline > 0 {
        parts.push(format!("{offline} offline"));
    }
    let unknown = count(MachineState::Unknown);
    if unknown > 0 {
        parts.push(format!("{unknown} not read yet"));
    }
    let alerts: usize = s.machines.iter().map(|m| m.alerts.len()).sum();
    let mut line = format!("Machines: {}", parts.join(", "));
    if alerts > 0 {
        line.push_str(&format!(
            "; {alerts} alert{} (hostler machines)",
            if alerts == 1 { "" } else { "s" }
        ));
    }
    if s.config_error.is_some() {
        line.push_str("; machines.toml is invalid");
    }
    Some(line)
}

fn print_show(m: &MachineView) {
    let label = match &m.title {
        Some(t) => format!("{} ({})", safe(&m.name), safe(t)),
        None => safe(&m.name),
    };
    outln!("{label}");
    outln!("  host     {} · {}", safe(&m.host), m.os.as_str());
    if let Some(g) = &m.group {
        outln!("  group    {}", safe(g));
    }
    outln!("  state    {}", state_word(m));
    if let Some(at) = m.last_probe_ms {
        outln!("  read     {}", ago(at));
    }
    if let Some(e) = &m.probe_error {
        outln!("  error    {}", safe(e));
    }
    let actions: Vec<&str> = m.actions.iter().map(|a| a.as_str()).collect();
    outln!(
        "  actions  {}",
        if actions.is_empty() {
            "none".into()
        } else {
            actions.join(", ")
        }
    );
    if let Some(x) = &m.metrics {
        if let Some(n) = &x.os_name {
            outln!(
                "  system   {}{}",
                safe(n),
                x.hostname
                    .as_deref()
                    .map_or(String::new(), |h| format!(" · {}", safe(h)))
            );
        }
        if let Some(u) = x.uptime_s {
            outln!("  uptime   {}", short_duration(u));
        }
        outln!(
            "  cpu      {}{}{}",
            pct(x.cpu_percent),
            x.cpus.map_or(String::new(), |c| format!(" of {c} CPUs")),
            x.load_x100.as_ref().map_or(String::new(), |l| format!(
                ", load {}",
                l.iter()
                    .map(|v| format!("{:.2}", f64::from(*v) / 100.0))
                    .collect::<Vec<_>>()
                    .join(" ")
            ))
        );
        if let (Some(t), Some(a)) = (x.memory_total_bytes, x.memory_available_bytes) {
            outln!(
                "  memory   {} used of {} ({} available)",
                pct(x.memory_percent),
                human_bytes(t),
                human_bytes(a)
            );
        }
        if let (Some(t), Some(u)) = (x.swap_total_bytes, x.swap_used_bytes)
            && t > 0
        {
            outln!("  swap     {} used of {}", human_bytes(u), human_bytes(t));
        }
        for d in &x.disks {
            outln!(
                "  disk     {} {}% used, {} free of {}{}{} · alerts {}",
                safe(&d.mount),
                d.used_percent,
                human_bytes(d.free_bytes),
                human_bytes(d.total_bytes),
                if d.system { " · system" } else { "" },
                if m.main_disk.as_ref() == Some(&d.mount) {
                    " · main"
                } else {
                    ""
                },
                if d.alerts { "on" } else { "off" }
            );
        }
        let mut io = Vec::new();
        if let Some(b) = x.disk_busy_percent {
            io.push(format!("{b}% busy"));
        }
        if let Some(r) = x.disk_read_bps {
            io.push(format!("{}/s read", human_bytes(r)));
        }
        if let Some(w) = x.disk_write_bps {
            io.push(format!("{}/s written", human_bytes(w)));
        }
        if !io.is_empty() {
            outln!("  disk i/o {}", io.join(", "));
        }
    }
    for a in &m.alerts {
        outln!("  alert    {}", safe(&a.message));
    }
    print_thresholds(&m.thresholds);
    if let Some(p) = &m.pending {
        outln!("  power    {} sent {}", p.action.as_str(), ago(p.since_ms));
    }
    if let Some(r) = &m.last_power {
        outln!(
            "  power    {} {} {}: {}",
            r.action.as_str(),
            result_word(r.result),
            ago(r.at_ms),
            safe(&r.message)
        );
    }
    if !m.history.is_empty() {
        let spark = |f: &dyn Fn(&crate::contract::machines::MachineSample) -> Option<u8>| {
            m.history
                .iter()
                .map(|s| sparkline_char(f(s)))
                .collect::<String>()
        };
        outln!("  history  last {} reads", m.history.len());
        outln!("    cpu    {}", spark(&|s| s.cpu_percent));
        outln!("    memory {}", spark(&|s| s.memory_percent));
        outln!("    disk   {}", spark(&|s| s.disk_percent));
    }
}

fn sparkline_char(v: Option<u8>) -> char {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    match v {
        None => '·',
        Some(p) => BARS[(usize::from(p.min(100)) * 7).div_ceil(100).min(7)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_bars() {
        assert_eq!(short_duration(40), "40s");
        assert_eq!(short_duration(7_717_950), "89d");
        assert_eq!(sparkline_char(Some(0)), '▁');
        assert_eq!(sparkline_char(Some(100)), '█');
        assert_eq!(sparkline_char(None), '·');
    }

    #[test]
    fn list_prints_alerts_and_offline_rows() {
        let s = crate::contract::machines::fixtures::snapshot();
        // A smoke test of the printers: no panic on a full view.
        print_list(&s);
        print_show(&s.machines[0]);
    }
}
