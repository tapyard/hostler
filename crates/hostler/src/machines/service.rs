//! The service side of machines (P7): reads `machines.toml` whenever it changes, reads every
//! machine on its interval (every 10 s while a power action is watched), keeps an hour of
//! history, raises alerts and sends power actions. Its state lives under one mutex, held only
//! for short in-memory work; ssh runs outside it. Every change is a `machines.changed`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::Notify;

use super::config::{self, Host, MachineSpec, MachinesConfig, Thresholds};
use super::{edit, power, probe, run};
use crate::contract::machines::{
    AlertKind, AlertLimit, DiskThresholds, DiskUsage, MachineAlert, MachineMetrics, MachineSample,
    MachineState, MachineThresholds, MachineView, MachinesSnapshot, MainDiskRequest, PendingPower,
    PowerAction, PowerOutcome, PowerRecord, PowerRequest, PowerResult, ThresholdsRequest,
};
use crate::contract::{ErrorCode, HostlerError};
use crate::service::events::EventBus;

/// One read may take this long (Windows' CIM reads take several seconds).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(40);
/// While a power action is watched, the machine is read this often.
const WATCH_EVERY_MS: i64 = 10_000;

/// `WATCH_EVERY_MS`, or `HOSTLER_TEST_MACHINES_WATCH_MS` in debug builds (tests).
fn watch_every_ms() -> i64 {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("HOSTLER_TEST_MACHINES_WATCH_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return ms;
    }
    WATCH_EVERY_MS
}
/// How often the poller looks for due machines and a changed file.
const POLL_EVERY: Duration = Duration::from_secs(2);
/// At most this many reads at once.
const PARALLEL_PROBES: usize = 8;
/// Reads in a row over the CPU threshold before it is an alert.
const CPU_STREAK: u32 = 3;
/// Failed reads in a row before an `always_on` machine is an alert.
const UNREACHABLE_STREAK: u32 = 2;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// How long a power action is watched before it times out.
fn watch_window_ms(action: PowerAction) -> i64 {
    match action {
        PowerAction::Reboot => 10 * 60_000,
        _ => 5 * 60_000,
    }
}

#[derive(Clone, Debug)]
struct Pending {
    action: PowerAction,
    since_ms: i64,
    /// When the send succeeded; `None` while it is sent. Only reads started at or after it
    /// count for the watch: an earlier read says nothing about the action.
    sent_at_ms: Option<i64>,
    saw_offline: bool,
}

impl Pending {
    fn watches(&self, probe_started_ms: i64) -> bool {
        self.sent_at_ms.is_some_and(|t| probe_started_ms >= t)
    }
}

#[derive(Clone, Debug)]
struct Entry {
    spec: MachineSpec,
    state: MachineState,
    last_seen_ms: Option<i64>,
    last_probe_ms: Option<i64>,
    probe_error: Option<String>,
    metrics: Option<MachineMetrics>,
    alerts: Vec<MachineAlert>,
    pending: Option<Pending>,
    last_power: Option<PowerRecord>,
    history: VecDeque<MachineSample>,
    probing: bool,
    failures: u32,
    cpu_high: u32,
}

impl Entry {
    fn new(spec: MachineSpec) -> Entry {
        Entry {
            spec,
            state: MachineState::Unknown,
            last_seen_ms: None,
            last_probe_ms: None,
            probe_error: None,
            metrics: None,
            alerts: Vec::new(),
            pending: None,
            last_power: None,
            history: VecDeque::new(),
            probing: false,
            failures: 0,
            cpu_high: 0,
        }
    }

    fn due(&self, now: i64, interval_ms: i64) -> bool {
        if self.probing {
            return false;
        }
        let every = match &self.pending {
            Some(p) if p.sent_at_ms.is_some() => watch_every_ms(),
            _ => interval_ms,
        };
        self.last_probe_ms.is_none_or(|last| now - last >= every)
    }

    /// One read's result; `started` is when the read began.
    fn apply(
        &mut self,
        result: Result<MachineMetrics, String>,
        started: i64,
        now: i64,
        history: usize,
    ) {
        self.last_probe_ms = Some(now);
        let sample = match result {
            Ok(metrics) => {
                self.state = MachineState::Online;
                self.last_seen_ms = Some(now);
                self.probe_error = None;
                self.failures = 0;
                let busy = metrics
                    .cpu_percent
                    .is_some_and(|p| p >= self.spec.thresholds.cpu_percent);
                self.cpu_high = if busy { self.cpu_high + 1 } else { 0 };
                self.alerts = alerts(&metrics, &self.spec.thresholds, self.cpu_high);
                if let Some(p) = &self.pending
                    && p.watches(started)
                {
                    let elapsed_s = ((now - p.since_ms) / 1000).max(0);
                    let done = match p.action {
                        PowerAction::Wake => Some(format!("awake after {elapsed_s} s")),
                        PowerAction::Reboot
                            if p.saw_offline
                                || metrics.uptime_s.is_some_and(|u| (u as i64) < elapsed_s) =>
                        {
                            Some(format!("back after {elapsed_s} s"))
                        }
                        _ => None,
                    };
                    if let Some(message) = done {
                        self.finish(PowerResult::Done, message, now);
                    }
                }
                let sample = MachineSample {
                    at_ms: now,
                    online: true,
                    cpu_percent: metrics.cpu_percent,
                    memory_percent: metrics.memory_percent,
                    disk_percent: main_disk(&metrics, &self.spec.thresholds)
                        .map(|d| d.used_percent),
                    disk_busy_percent: metrics.disk_busy_percent,
                };
                self.metrics = Some(metrics);
                sample
            }
            Err(error) => {
                self.state = MachineState::Offline;
                self.probe_error = Some(error);
                self.failures += 1;
                self.cpu_high = 0;
                // Figures of a machine that does not answer are stale.
                self.alerts.clear();
                // A machine being powered may well not answer: no alert for that.
                if self.spec.always_on
                    && self.failures >= UNREACHABLE_STREAK
                    && self.pending.is_none()
                {
                    self.alerts.push(MachineAlert {
                        kind: AlertKind::Unreachable,
                        message: format!(
                            "{} has not answered {} reads in a row",
                            self.spec.name, self.failures
                        ),
                        mount: None,
                        limit: None,
                    });
                }
                if let Some(p) = &mut self.pending
                    && p.watches(started)
                {
                    let elapsed_s = ((now - p.since_ms) / 1000).max(0);
                    if p.action.turns_off() {
                        self.finish(
                            PowerResult::Done,
                            format!("stopped answering after {elapsed_s} s"),
                            now,
                        );
                    } else if p.action == PowerAction::Reboot {
                        p.saw_offline = true;
                    }
                }
                MachineSample {
                    at_ms: now,
                    online: false,
                    cpu_percent: None,
                    memory_percent: None,
                    disk_percent: None,
                    disk_busy_percent: None,
                }
            }
        };
        self.history.push_back(sample);
        while self.history.len() > history {
            self.history.pop_front();
        }
    }

    fn finish(&mut self, result: PowerResult, message: String, now: i64) {
        if let Some(p) = self.pending.take() {
            self.last_power = Some(PowerRecord {
                action: p.action,
                at_ms: now,
                result,
                message,
            });
        }
    }

    /// A watched action past its window. True when it changed.
    fn expire(&mut self, now: i64) -> bool {
        let Some(p) = &self.pending else {
            return false;
        };
        if now - p.since_ms < watch_window_ms(p.action) {
            return false;
        }
        let what = match p.action {
            PowerAction::Wake => "it did not answer",
            PowerAction::Reboot => "it did not come back",
            _ => "it still answers",
        };
        let minutes = watch_window_ms(p.action) / 60_000;
        self.finish(
            PowerResult::TimedOut,
            format!("{what} within {minutes} min"),
            now,
        );
        true
    }

    fn view(&self) -> MachineView {
        let t = &self.spec.thresholds;
        MachineView {
            name: self.spec.name.clone(),
            title: self.spec.title.clone(),
            group: self.spec.group.clone(),
            host: self.spec.host.label().to_owned(),
            os: self.spec.os,
            always_on: self.spec.always_on,
            actions: self.spec.actions(),
            state: self.state,
            last_seen_ms: self.last_seen_ms,
            last_probe_ms: self.last_probe_ms,
            probe_error: self.probe_error.clone(),
            metrics: self.metrics.clone().map(|mut m| {
                for d in &mut m.disks {
                    d.alerts = t.disk_alerts(&d.mount, d.system);
                }
                m
            }),
            main_disk: self
                .metrics
                .as_ref()
                .and_then(|m| main_disk(m, t))
                .map(|d| d.mount.clone()),
            main_disk_setting: t.main_disk.clone(),
            alerts: self.alerts.clone(),
            thresholds: thresholds_view(t),
            pending: self.pending.as_ref().map(|p| PendingPower {
                action: p.action,
                since_ms: p.since_ms,
            }),
            last_power: self.last_power.clone(),
            history: self.history.iter().cloned().collect(),
        }
    }
}

/// The disk the list and the history show: `main_disk` when the read has it, else the system
/// disk, else the fullest.
fn main_disk<'a>(m: &'a MachineMetrics, t: &Thresholds) -> Option<&'a DiskUsage> {
    t.main_disk
        .as_ref()
        .and_then(|mount| m.disks.iter().find(|d| &d.mount == mount))
        .or_else(|| m.disks.iter().find(|d| d.system))
        .or_else(|| m.fullest_disk())
}

/// Alerts of one good read.
fn alerts(m: &MachineMetrics, t: &Thresholds, cpu_high: u32) -> Vec<MachineAlert> {
    let mut out = Vec::new();
    for d in m.disks.iter().filter(|d| t.disk_alerts(&d.mount, d.system)) {
        // Both: a big disk 95% full with 300 GB free is fine, a small one with 1 GB free at 70%
        // is too.
        let (percent, free_bytes) = t.disk(&d.mount);
        if d.used_percent >= percent && d.free_bytes < free_bytes {
            out.push(MachineAlert {
                kind: AlertKind::Disk,
                message: format!(
                    "{} is {}% full ({} free)",
                    d.mount,
                    d.used_percent,
                    human_bytes(d.free_bytes)
                ),
                mount: Some(d.mount.clone()),
                limit: Some(AlertLimit {
                    percent,
                    free_bytes: Some(free_bytes),
                }),
            });
        }
    }
    if let Some(p) = m.memory_percent
        && p >= t.memory_percent
    {
        out.push(MachineAlert {
            kind: AlertKind::Memory,
            message: format!(
                "memory is {p}% used ({} available)",
                human_bytes(m.memory_available_bytes.unwrap_or(0))
            ),
            mount: None,
            limit: Some(AlertLimit {
                percent: t.memory_percent,
                free_bytes: None,
            }),
        });
    }
    // The streak was counted against the threshold of its reads; a raised one ends it at once.
    if cpu_high >= CPU_STREAK
        && let Some(p) = m.cpu_percent
        && p >= t.cpu_percent
    {
        out.push(MachineAlert {
            kind: AlertKind::Cpu,
            message: format!("CPU is {p}% busy for {cpu_high} reads in a row"),
            mount: None,
            limit: Some(AlertLimit {
                percent: t.cpu_percent,
                free_bytes: None,
            }),
        });
    }
    out
}

fn thresholds_view(t: &Thresholds) -> MachineThresholds {
    MachineThresholds {
        disk_percent: t.disk_percent,
        disk_free_bytes: t.disk_free_bytes,
        memory_percent: t.memory_percent,
        cpu_percent: t.cpu_percent,
        disks: t
            .disks
            .iter()
            .map(|d| DiskThresholds {
                mount: d.mount.clone(),
                alert: d.alert,
                own_thresholds: d.own,
                disk_percent: d.percent,
                disk_free_bytes: d.free_bytes,
            })
            .collect(),
    }
}

/// `3.4 GB`, `950 MB`: decimal units, as disks are sold.
pub fn human_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1e12 {
        format!("{:.1} TB", b / 1e12)
    } else if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.0} KB", b / 1e3)
    }
}

/// The file's identity: a changed size or modification time is a re-read.
type Stamp = Option<(SystemTime, u64)>;

struct State {
    configured: bool,
    config_error: Option<String>,
    stamp: Stamp,
    read_once: bool,
    config: MachinesConfig,
    entries: Vec<Entry>,
}

pub struct MachinesService {
    path: PathBuf,
    events: EventBus,
    state: Mutex<State>,
    kick: Notify,
    /// Notified after every read is applied (`refresh` waits on reads already running).
    probed: Notify,
    probes: Arc<tokio::sync::Semaphore>,
    /// Where ssh keeps the connections it shares between reads; unset: nothing is shared.
    ssh_control: OnceLock<PathBuf>,
    /// The last ssh-folder problem that was logged: logged again only when it changes.
    ssh_problem: Mutex<Option<String>>,
    /// Held while `machines.toml` is changed: one change at a time.
    edits: Mutex<()>,
}

fn internal(message: String) -> HostlerError {
    HostlerError {
        code: ErrorCode::Internal,
        message,
        details: serde_json::Value::Null,
        recovery: None,
    }
}

/// Writes `text` to `path` through a file beside it and a rename: a reader sees the old file or
/// the new one, never half of one. The new file keeps the old one's permissions.
fn write_replacing(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_file_name(format!(
        ".{}.hostler-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("machines.toml"),
        std::process::id()
    ));
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        if let Ok(meta) = std::fs::metadata(path) {
            std::fs::set_permissions(&tmp, meta.permissions())?;
        }
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn not_found(name: &str) -> HostlerError {
    HostlerError {
        code: ErrorCode::UnknownResource,
        message: format!("no machine named {name:?} in machines.toml"),
        details: serde_json::json!({ "machine": name }),
        recovery: Some("hostler machines".into()),
    }
}

impl MachinesService {
    pub fn new(path: PathBuf, events: EventBus) -> Arc<MachinesService> {
        let service = Arc::new(MachinesService {
            path,
            events,
            state: Mutex::new(State {
                configured: false,
                config_error: None,
                stamp: None,
                read_once: false,
                config: MachinesConfig::default(),
                entries: Vec::new(),
            }),
            kick: Notify::new(),
            probed: Notify::new(),
            probes: Arc::new(tokio::sync::Semaphore::new(PARALLEL_PROBES)),
            ssh_control: OnceLock::new(),
            ssh_problem: Mutex::new(None),
            edits: Mutex::new(()),
        });
        service.reload(false);
        service
    }

    /// Shares ssh connections between reads through sockets in `dir`; called once, at start.
    pub fn share_ssh_connections(&self, dir: PathBuf) {
        let _ = self.ssh_control.set(dir);
    }

    /// The ssh options for the next read or power command. The folder is checked each time:
    /// one deleted while the service runs would fail every read. Whatever goes wrong here
    /// costs only the sharing.
    fn control(&self) -> run::Control {
        let Some(dir) = self.ssh_control.get() else {
            return run::Control::default();
        };
        if let Err(e) = crate::paths::ensure_ssh_control_dir(dir) {
            let problem = format!("{e:#}");
            if self.is_new_ssh_problem(Some(&problem)) {
                tracing::warn!("machines: ssh connections are not shared: {problem}");
            }
            return run::Control::default();
        }
        self.is_new_ssh_problem(None);
        run::Control::new(dir, self.lock().config.interval_s)
    }

    /// Whether `problem` differs from the last one seen (`None`: the folder is fine again).
    fn is_new_ssh_problem(&self, problem: Option<&str>) -> bool {
        let mut last = self
            .ssh_problem
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let new = problem.is_some() && last.as_deref() != problem;
        *last = problem.map(str::to_owned);
        new
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Re-reads the file when it changed and, with `publish`, publishes the change under the
    /// same lock that applies it.
    fn reload(&self, publish: bool) {
        let stamp: Stamp = std::fs::metadata(&self.path)
            .ok()
            .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()));
        {
            let state = self.lock();
            if state.read_once && state.stamp == stamp {
                return;
            }
        }
        let loaded = config::load(&self.path);
        let mut state = self.lock();
        state.read_once = true;
        state.stamp = stamp;
        match loaded {
            Ok(None) => {
                state.configured = false;
                state.config_error = None;
                state.config = MachinesConfig::default();
                state.entries.clear();
            }
            Ok(Some(config)) => {
                state.configured = true;
                state.config_error = None;
                let mut old = std::mem::take(&mut state.entries);
                state.entries = config
                    .machines
                    .iter()
                    .map(|spec| {
                        match old.iter().position(|e| {
                            e.spec.name == spec.name
                                && e.spec.host == spec.host
                                && e.spec.os == spec.os
                        }) {
                            Some(i) => {
                                let mut e = old.swap_remove(i);
                                let changed = e.spec.thresholds != spec.thresholds;
                                e.spec = spec.clone();
                                // New thresholds apply to the last read at once, not at the
                                // next one.
                                if changed
                                    && e.state == MachineState::Online
                                    && let Some(m) = &e.metrics
                                {
                                    e.alerts = alerts(m, &e.spec.thresholds, e.cpu_high);
                                }
                                e
                            }
                            None => Entry::new(spec.clone()),
                        }
                    })
                    .collect();
                state.config = config;
            }
            Err(e) => {
                tracing::warn!("machines.toml: {e}");
                state.configured = true;
                state.config_error = Some(e);
            }
        }
        if publish {
            self.publish(&state);
        }
    }

    fn capture(&self, state: &State) -> MachinesSnapshot {
        MachinesSnapshot {
            config_path: crate::project::display_path(&self.path),
            configured: state.configured,
            config_error: state.config_error.clone(),
            interval_s: state.config.interval_s,
            machines: state.entries.iter().map(Entry::view).collect(),
            at_ms: now_ms(),
            as_of_seq: 0,
        }
    }

    /// Captures and commits a `machines.changed` under the state lock (the publisher rule of
    /// `service::events`).
    fn publish(&self, state: &State) {
        let snapshot = self.capture(state);
        self.events.publish_snapshot(snapshot);
    }

    /// `machines.snapshot`: the state now, the file re-read first if it changed.
    pub fn snapshot(&self) -> MachinesSnapshot {
        self.reload(true);
        let state = self.lock();
        let mut snapshot = self.capture(&state);
        snapshot.as_of_seq = self.events.current_seq();
        snapshot
    }

    /// Runs forever: re-reads the file, reads due machines, expires watched actions.
    pub async fn run_poller(self: Arc<Self>) {
        loop {
            self.reload(true);
            let now = now_ms();
            let due: Vec<MachineSpec> = {
                let mut state = self.lock();
                let interval_ms = i64::from(state.config.interval_s) * 1000;
                let mut expired = false;
                for e in &mut state.entries {
                    expired |= e.expire(now);
                }
                if expired {
                    self.publish(&state);
                }
                state
                    .entries
                    .iter_mut()
                    .filter(|e| e.due(now, interval_ms))
                    .map(|e| {
                        e.probing = true;
                        e.spec.clone()
                    })
                    .collect()
            };
            for spec in due {
                let svc = self.clone();
                tokio::spawn(async move { svc.probe_and_apply(spec).await });
            }
            tokio::select! {
                _ = tokio::time::sleep(POLL_EVERY) => {}
                _ = self.kick.notified() => {}
            }
        }
    }

    /// Reads a machine whose entry the caller marked `probing`, and applies the result.
    async fn probe_and_apply(self: Arc<Self>, spec: MachineSpec) {
        let (started, result) = {
            let _permit = self.probes.clone().acquire_owned().await;
            let started = now_ms();
            (started, probe_machine(&spec, &self.control()).await)
        };
        let mut state = self.lock();
        let history = state.config.history as usize;
        // A machine replaced in the file (another host or OS) is a new entry with its own reads.
        if let Some(e) = state
            .entries
            .iter_mut()
            .find(|e| e.spec.name == spec.name && e.spec.host == spec.host && e.spec.os == spec.os)
        {
            e.probing = false;
            e.apply(result, started, now_ms(), history);
        }
        self.publish(&state);
        drop(state);
        self.probed.notify_waiters();
    }

    /// `machines.main_disk`: sets or clears a machine's `main_disk` in `machines.toml`, as
    /// `set_thresholds` does. The mount need not be in the last read (a disk may be unplugged).
    pub fn set_main_disk(&self, req: &MainDiskRequest) -> Result<MachinesSnapshot, HostlerError> {
        self.edit_file(&req.machine, "the main disk", |text| {
            edit::set_main_disk(text, &req.machine, req.mount.as_deref())
        })
    }

    /// `machines.thresholds`: changes a machine's or a disk's thresholds or a disk's alert
    /// switch in `machines.toml` (comments and layout kept), then re-reads the file; alerts
    /// follow at once. The answer is the snapshot after that.
    pub fn set_thresholds(
        &self,
        req: &ThresholdsRequest,
    ) -> Result<MachinesSnapshot, HostlerError> {
        self.edit_file(&req.machine, "thresholds", |text| {
            edit::set_thresholds(text, req)
        })
    }

    /// Applies `change` to `machines.toml` in place and re-reads it; the answer is the
    /// snapshot after that.
    fn edit_file(
        &self,
        machine: &str,
        what: &str,
        change: impl FnOnce(&str) -> Result<String, edit::EditError>,
    ) -> Result<MachinesSnapshot, HostlerError> {
        let _edit = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        let config_error = |message: String, recovery: &str| HostlerError {
            code: ErrorCode::ConfigInvalid,
            message,
            details: serde_json::json!({ "path": crate::project::display_path(&self.path) }),
            recovery: Some(recovery.into()),
        };
        // A link (a dotfiles repository, say) is followed: the file it points to is changed.
        let target = std::fs::canonicalize(&self.path).unwrap_or_else(|_| self.path.clone());
        let text = match std::fs::read_to_string(&target) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(config_error(
                    format!("there is no {}", crate::project::display_path(&self.path)),
                    "hostler machines config --example",
                ));
            }
            Err(e) => return Err(internal(format!("cannot read {}: {e}", target.display()))),
        };
        if let Err(e) = config::parse(&text) {
            return Err(config_error(
                format!("{e}; fix the file before changing {what}"),
                "hostler machines config",
            ));
        }
        let out = change(&text).map_err(|e| match e {
            edit::EditError::UnknownMachine => not_found(machine),
            edit::EditError::Invalid(message) => HostlerError {
                code: ErrorCode::BadRequest,
                message,
                details: serde_json::json!({ "machine": machine }),
                recovery: Some("hostler guide machines".into()),
            },
        })?;
        if out != text {
            write_replacing(&target, &out)
                .map_err(|e| internal(format!("cannot write {}: {e}", target.display())))?;
        }
        // The file's stamp may not show a change made within the same tick: re-read it anyway.
        self.lock().read_once = false;
        self.reload(true);
        let state = self.lock();
        let mut snapshot = self.capture(&state);
        snapshot.as_of_seq = self.events.current_seq();
        Ok(snapshot)
    }

    /// `machines.refresh`: reads the named machine (or every machine) now; a machine being
    /// read already is not read twice. With `wait` it answers once those reads are in, or
    /// after `2 × PROBE_TIMEOUT` (inside `MACHINES_REFRESH_MS`); without, at once.
    pub async fn refresh(
        self: &Arc<Self>,
        machine: Option<String>,
        wait: bool,
    ) -> Result<MachinesSnapshot, HostlerError> {
        self.reload(true);
        let (start, running): (Vec<MachineSpec>, Vec<String>) = {
            let mut state = self.lock();
            if let Some(name) = &machine
                && !state.entries.iter().any(|e| &e.spec.name == name)
            {
                return Err(not_found(name));
            }
            let mut start = Vec::new();
            let mut running = Vec::new();
            for e in &mut state.entries {
                if machine.as_ref().is_some_and(|name| &e.spec.name != name) {
                    continue;
                }
                if e.probing {
                    running.push(e.spec.name.clone());
                } else {
                    e.probing = true;
                    start.push(e.spec.clone());
                }
            }
            (start, running)
        };
        // Detached: a refresh that is dropped must not cancel a read its entry waits for.
        let reads: Vec<_> = start
            .into_iter()
            .map(|spec| tokio::spawn(self.clone().probe_and_apply(spec)))
            .collect();
        if wait {
            let all_in = async {
                for read in reads {
                    let _ = read.await;
                }
                self.until_read(&running).await;
            };
            let _ = tokio::time::timeout(2 * PROBE_TIMEOUT, all_in).await;
        }
        Ok(self.snapshot())
    }

    /// Returns once none of these machines is being read.
    async fn until_read(&self, names: &[String]) {
        loop {
            let probed = self.probed.notified();
            tokio::pin!(probed);
            // Registered before the check: a read that ends in between still wakes it.
            probed.as_mut().enable();
            if !self
                .lock()
                .entries
                .iter()
                .any(|e| e.probing && names.contains(&e.spec.name))
            {
                return;
            }
            probed.await;
        }
    }

    /// The checks of a power request, before anything is sent.
    fn check_power(&self, req: &PowerRequest) -> Result<MachineSpec, HostlerError> {
        let spec = {
            let state = self.lock();
            state
                .entries
                .iter()
                .find(|e| e.spec.name == req.machine)
                .map(|e| e.spec.clone())
                .ok_or_else(|| not_found(&req.machine))?
        };
        if matches!(spec.host, Host::Local) && req.action != PowerAction::Wake {
            return Err(HostlerError {
                code: ErrorCode::BadRequest,
                message: format!(
                    "{} is this machine; hostler does not power it off from its own service",
                    spec.name
                ),
                details: serde_json::json!({ "machine": spec.name }),
                recovery: None,
            });
        }
        if !spec.actions().contains(&req.action) {
            return Err(HostlerError {
                code: ErrorCode::BadRequest,
                message: match req.action {
                    PowerAction::Wake => format!(
                        "{} has no wake method; add `wake` to its entry in machines.toml",
                        spec.name
                    ),
                    other => format!("{} is not configured for {}", other.as_str(), spec.name),
                },
                details: serde_json::json!({ "machine": spec.name, "action": req.action }),
                recovery: Some("hostler machines config".into()),
            });
        }
        if req.action.turns_off() && spec.wake.is_none() && !req.force {
            return Err(HostlerError {
                code: ErrorCode::ForceRequired,
                message: format!(
                    "{} has no wake method: after {} nothing in hostler can bring it back. {}",
                    spec.name,
                    req.action.as_str(),
                    crate::contract::claims::FORCE_SENTENCE
                ),
                details: serde_json::json!({ "machine": spec.name, "action": req.action }),
                recovery: Some(format!(
                    "hostler machines {} {} --force",
                    req.action.as_str(),
                    spec.name
                )),
            });
        }
        Ok(spec)
    }

    /// `machines.power`: sends the action and watches the machine until it reaches the
    /// action's end state. The machine is `pending` from the start of the send.
    pub async fn power(self: &Arc<Self>, req: PowerRequest) -> Result<PowerOutcome, HostlerError> {
        self.reload(true);
        let spec = self.check_power(&req)?;
        let since = now_ms();
        {
            let mut state = self.lock();
            if let Some(e) = state.entries.iter_mut().find(|e| e.spec.name == spec.name) {
                e.pending = Some(Pending {
                    action: req.action,
                    since_ms: since,
                    sent_at_ms: None,
                    saw_offline: false,
                });
                e.last_power = None;
            }
            self.publish(&state);
        }
        let svc = self.clone();
        let action = req.action;
        let control = self.control();
        let send = tokio::spawn(async move {
            let sent = match action {
                PowerAction::Wake => power::wake(&spec, &control).await,
                other => power::send(&spec, other, &control).await,
            };
            svc.sent(&spec.name, action, since, &sent);
            sent.map(|message| PowerOutcome {
                machine: spec.name.clone(),
                action,
                message,
            })
            .map_err(|message| HostlerError {
                code: ErrorCode::PowerFailed,
                message: format!("{} {}: {message}", action.as_str(), spec.name),
                details: serde_json::json!({ "machine": spec.name, "action": action }),
                recovery: Some(format!("hostler machines show {}", spec.name)),
            })
        });
        if req.background {
            return Ok(PowerOutcome {
                machine: req.machine.clone(),
                action,
                message: format!("sending {} to {}", action.as_str(), req.machine),
            });
        }
        send.await.unwrap_or_else(|_| {
            Err(HostlerError {
                code: ErrorCode::Internal,
                message: "the power command's task failed".into(),
                details: serde_json::json!({}),
                recovery: None,
            })
        })
    }

    /// A send's end: a success starts the watch, a failure ends it with `Failed`.
    fn sent(&self, name: &str, action: PowerAction, since: i64, sent: &Result<String, String>) {
        tracing::info!(
            "machines: {} {name}: {}",
            action.as_str(),
            match sent {
                Ok(m) | Err(m) => m,
            }
        );
        let mut state = self.lock();
        if let Some(e) = state.entries.iter_mut().find(|e| e.spec.name == name)
            && let Some(p) = e.pending.as_mut().filter(|p| p.since_ms == since)
        {
            match sent {
                Ok(_) => p.sent_at_ms = Some(now_ms()),
                Err(message) => {
                    e.pending = None;
                    e.last_power = Some(PowerRecord {
                        action,
                        at_ms: now_ms(),
                        result: PowerResult::Failed,
                        message: message.clone(),
                    });
                }
            }
        }
        self.publish(&state);
        drop(state);
        self.kick.notify_one();
    }
}

/// One read of a machine: its script over ssh, then the parse.
pub async fn probe_machine(
    spec: &MachineSpec,
    control: &run::Control,
) -> Result<MachineMetrics, String> {
    let out = run::run_script(
        &spec.host,
        spec.os,
        probe::script(spec.os),
        PROBE_TIMEOUT,
        control,
    )
    .await
    .map_err(|e| format!("cannot start ssh: {e}"))?;
    if out.timed_out {
        return Err(format!("no answer within {} s", PROBE_TIMEOUT.as_secs()));
    }
    match probe::parse(spec.os, &out.stdout) {
        Ok(metrics) => Ok(metrics),
        Err(parse_error) => {
            let tail = out.stderr_tail();
            Err(if tail.is_empty() {
                format!("{parse_error} (exit code {:?})", out.code)
            } else {
                tail
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::machines::{DiskAlert, MachineOs};
    use crate::contract::wire::Event;
    use crate::service::events::TestEvents;

    #[test]
    fn an_ssh_folder_problem_is_logged_once_until_it_changes_or_clears() {
        let (_dir, svc, _rx) = service("");
        assert!(svc.is_new_ssh_problem(Some("a")));
        assert!(!svc.is_new_ssh_problem(Some("a")));
        assert!(svc.is_new_ssh_problem(Some("b")));
        assert!(!svc.is_new_ssh_problem(None));
        assert!(svc.is_new_ssh_problem(Some("b")));
    }

    fn spec(always_on: bool) -> MachineSpec {
        MachineSpec {
            name: "m".into(),
            title: None,
            group: None,
            host: Host::Ssh("m".into()),
            os: MachineOs::Linux,
            always_on,
            wake: None,
            power: Vec::new(),
            thresholds: Thresholds::default(),
        }
    }

    fn metrics(cpu: u8, uptime: u64) -> MachineMetrics {
        MachineMetrics {
            cpu_percent: Some(cpu),
            uptime_s: Some(uptime),
            memory_percent: Some(50),
            disks: vec![DiskUsage {
                mount: "/".into(),
                total_bytes: 20_000_000_000,
                free_bytes: 1_000_000_000,
                used_percent: 95,
                system: true,
                alerts: false,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn alerts_follow_thresholds() {
        let mut e = Entry::new(spec(true));
        e.apply(Ok(metrics(99, 100)), 1_000, 1_000, 60);
        assert_eq!(e.state, MachineState::Online);
        assert_eq!(e.alerts.len(), 1);
        assert_eq!(e.alerts[0].kind, AlertKind::Disk);
        assert_eq!(e.alerts[0].message, "/ is 95% full (1.0 GB free)");
        e.apply(Ok(metrics(99, 160)), 61_000, 61_000, 60);
        e.apply(Ok(metrics(99, 220)), 121_000, 121_000, 60);
        assert!(e.alerts.iter().any(|a| a.kind == AlertKind::Cpu));
        e.apply(Err("timed out".into()), 181_000, 181_000, 60);
        assert!(e.alerts.is_empty(), "one failure is not yet an alert");
        assert_eq!(e.state, MachineState::Offline);
        e.apply(Err("timed out".into()), 241_000, 241_000, 60);
        assert_eq!(e.alerts[0].kind, AlertKind::Unreachable);
        assert_eq!(e.history.len(), 5);
        e.apply(Err("timed out".into()), 301_000, 301_000, 3);
        assert_eq!(e.history.len(), 3);
        assert_eq!(e.last_seen_ms, Some(121_000));
    }

    #[test]
    fn a_big_disk_with_room_is_no_alert() {
        let mut m = metrics(1, 1);
        m.disks = vec![DiskUsage {
            mount: "S:".into(),
            total_bytes: 4_000_000_000_000,
            free_bytes: 341_000_000_000,
            used_percent: 91,
            system: true,
            alerts: false,
        }];
        assert!(alerts(&m, &Thresholds::default(), 0).is_empty());
        m.disks[0].free_bytes = 19_000_000_000;
        m.disks[0].used_percent = 99;
        assert_eq!(alerts(&m, &Thresholds::default(), 0).len(), 1);
    }

    #[test]
    fn reboot_is_done_when_it_comes_back() {
        let mut e = Entry::new(spec(false));
        e.apply(Ok(metrics(1, 5000)), 0, 0, 60);
        e.pending = Some(Pending {
            action: PowerAction::Reboot,
            since_ms: 10_000,
            sent_at_ms: Some(10_000),
            saw_offline: false,
        });
        // Still the old boot.
        e.apply(Ok(metrics(1, 5010)), 20_000, 20_000, 60);
        assert!(e.pending.is_some());
        e.apply(Err("refused".into()), 30_000, 30_000, 60);
        assert!(e.pending.as_ref().unwrap().saw_offline);
        e.apply(Ok(metrics(1, 15)), 70_000, 70_000, 60);
        assert!(e.pending.is_none());
        let record = e.last_power.unwrap();
        assert_eq!(record.result, PowerResult::Done);
        assert_eq!(record.message, "back after 60 s");
    }

    #[test]
    fn a_fast_reboot_is_seen_by_its_uptime() {
        let mut e = Entry::new(spec(false));
        e.pending = Some(Pending {
            action: PowerAction::Reboot,
            since_ms: 0,
            sent_at_ms: Some(0),
            saw_offline: false,
        });
        e.apply(Ok(metrics(1, 12)), 40_000, 40_000, 60);
        assert_eq!(e.last_power.unwrap().result, PowerResult::Done);
    }

    #[test]
    fn shutdown_is_done_when_it_stops_answering_and_wake_times_out() {
        let mut e = Entry::new(spec(false));
        e.pending = Some(Pending {
            action: PowerAction::Shutdown,
            since_ms: 0,
            sent_at_ms: Some(0),
            saw_offline: false,
        });
        e.apply(Ok(metrics(1, 99)), 5_000, 5_000, 60);
        assert!(e.pending.is_some());
        e.apply(Err("no route".into()), 15_000, 15_000, 60);
        assert_eq!(
            e.last_power.as_ref().unwrap().message,
            "stopped answering after 15 s"
        );
        e.pending = Some(Pending {
            action: PowerAction::Wake,
            since_ms: 20_000,
            sent_at_ms: Some(20_000),
            saw_offline: false,
        });
        assert!(!e.expire(20_000 + 299_000));
        assert!(e.expire(20_000 + 300_000));
        let record = e.last_power.unwrap();
        assert_eq!(record.result, PowerResult::TimedOut);
        assert_eq!(record.message, "it did not answer within 5 min");
    }

    #[test]
    fn due_reads_follow_the_interval_and_watching() {
        let mut e = Entry::new(spec(false));
        assert!(e.due(0, 60_000));
        e.last_probe_ms = Some(0);
        assert!(!e.due(30_000, 60_000));
        assert!(e.due(60_000, 60_000));
        e.pending = Some(Pending {
            action: PowerAction::Wake,
            since_ms: 0,
            sent_at_ms: Some(0),
            saw_offline: false,
        });
        assert!(e.due(10_000, 60_000));
        e.probing = true;
        assert!(!e.due(10_000, 60_000));
        // Not watched every 10 s before the send has gone out.
        e.probing = false;
        e.pending.as_mut().unwrap().sent_at_ms = None;
        assert!(!e.due(10_000, 60_000));
    }

    #[test]
    fn reads_from_before_the_send_do_not_count() {
        let mut e = Entry::new(spec(true));
        e.pending = Some(Pending {
            action: PowerAction::Shutdown,
            since_ms: 0,
            sent_at_ms: None,
            saw_offline: false,
        });
        // While it is sent, and a read that began before the send ended.
        e.apply(Err("refused".into()), 1_000, 2_000, 60);
        e.pending.as_mut().unwrap().sent_at_ms = Some(5_000);
        e.apply(Err("refused".into()), 4_000, 6_000, 60);
        assert!(e.pending.is_some() && e.last_power.is_none());
        // Two failures of an always-on machine while it is powered: no alert.
        assert!(e.alerts.is_empty(), "{:?}", e.alerts);
        e.apply(Err("refused".into()), 5_000, 7_000, 60);
        assert_eq!(e.last_power.as_ref().unwrap().result, PowerResult::Done);
        // Once nothing is pending, not answering is an alert again.
        e.apply(Err("refused".into()), 8_000, 9_000, 60);
        assert_eq!(e.alerts[0].kind, AlertKind::Unreachable);

        let mut e = Entry::new(spec(false));
        e.pending = Some(Pending {
            action: PowerAction::Reboot,
            since_ms: 0,
            sent_at_ms: None,
            saw_offline: false,
        });
        e.apply(Err("refused".into()), 1_000, 2_000, 60);
        assert!(!e.pending.as_ref().unwrap().saw_offline);
    }

    fn service(toml: &str) -> (tempfile::TempDir, Arc<MachinesService>, TestEvents) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("machines.toml");
        std::fs::write(&path, toml).unwrap();
        let (bus, rx) = EventBus::channel(16);
        let svc = MachinesService::new(path, bus);
        (dir, svc, rx)
    }

    #[test]
    fn a_failed_send_ends_failed_whatever_was_read_meanwhile() {
        let (_dir, svc, _rx) = service("[[machine]]\nname = \"m\"\nhost = \"m\"\n");
        {
            let mut state = svc.lock();
            let e = &mut state.entries[0];
            e.pending = Some(Pending {
                action: PowerAction::Shutdown,
                since_ms: 1,
                sent_at_ms: None,
                saw_offline: false,
            });
            // A read that fails while the command is sent.
            e.apply(Err("refused".into()), 2, 3, 60);
        }
        svc.sent(
            "m",
            PowerAction::Shutdown,
            1,
            &Err("sudo: a password is required".into()),
        );
        let state = svc.lock();
        let record = state.entries[0].last_power.clone().unwrap();
        assert_eq!(record.result, PowerResult::Failed);
        assert_eq!(record.message, "sudo: a password is required");
        assert!(state.entries[0].pending.is_none());
    }

    #[test]
    fn a_raised_disk_threshold_clears_its_alert_at_once() {
        let file = "# mine\n[[machine]]\nname = \"m\"\nhost = \"m\"  # keep\n";
        let (dir, svc, mut rx) = service(file);
        {
            let mut state = svc.lock();
            state.entries[0].apply(Ok(metrics(5, 100)), 1, 1, 60);
            let alert = &state.entries[0].alerts[0];
            assert_eq!(alert.mount.as_deref(), Some("/"));
            assert_eq!(
                alert.limit,
                Some(AlertLimit {
                    percent: 90,
                    free_bytes: Some(20_000_000_000)
                })
            );
        }
        let snapshot = svc
            .set_thresholds(&ThresholdsRequest {
                machine: "m".into(),
                mount: Some("/".into()),
                alert: None,
                disk_percent: Some(96),
                disk_free_bytes: None,
                memory_percent: None,
                cpu_percent: None,
                reset: false,
            })
            .unwrap();
        let m = &snapshot.machines[0];
        assert!(m.alerts.is_empty(), "{:?}", m.alerts);
        assert_eq!(m.thresholds.disks[0].mount, "/");
        assert_eq!(m.thresholds.disks[0].disk_percent, 96);
        assert!(rx.try_recv().is_ok(), "the change is published");
        let text = std::fs::read_to_string(dir.path().join("machines.toml")).unwrap();
        assert_eq!(
            text,
            format!("{file}\n[machine.disks.\"/\"]\ndisk_percent = 96\n")
        );

        // Lowered again: the alert is back without a new read.
        let mut req = ThresholdsRequest {
            machine: "m".into(),
            mount: Some("/".into()),
            alert: None,
            disk_percent: None,
            disk_free_bytes: None,
            memory_percent: None,
            cpu_percent: None,
            reset: true,
        };
        assert_eq!(
            svc.set_thresholds(&req).unwrap().machines[0].alerts.len(),
            1
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("machines.toml")).unwrap(),
            file
        );

        req.machine = "nope".into();
        assert_eq!(
            svc.set_thresholds(&req).unwrap_err().code,
            ErrorCode::UnknownResource
        );
        std::fs::write(dir.path().join("machines.toml"), "interval = 1\n").unwrap();
        req.machine = "m".into();
        assert_eq!(
            svc.set_thresholds(&req).unwrap_err().code,
            ErrorCode::ConfigInvalid
        );
    }

    fn disk(mount: &str, used_percent: u8, system: bool) -> DiskUsage {
        DiskUsage {
            mount: mount.into(),
            total_bytes: 100_000_000_000,
            free_bytes: 1_000_000_000,
            used_percent,
            system,
            alerts: false,
        }
    }

    fn alert_req(mount: &str, alert: DiskAlert) -> ThresholdsRequest {
        ThresholdsRequest {
            machine: "m".into(),
            mount: Some(mount.into()),
            alert: Some(alert),
            disk_percent: None,
            disk_free_bytes: None,
            memory_percent: None,
            cpu_percent: None,
            reset: false,
        }
    }

    #[test]
    fn only_the_system_disk_alerts_unless_switched() {
        let (dir, svc, _rx) = service("[[machine]]\nname = \"m\"\nhost = \"m\"\n");
        {
            let mut state = svc.lock();
            let mut m = metrics(1, 1);
            m.disks = vec![disk("/", 50, true), disk("/data", 99, false)];
            state.entries[0].apply(Ok(m), 1, 1, 60);
            assert!(state.entries[0].alerts.is_empty(), "a full non-system disk");
        }
        let view = svc.snapshot().machines.remove(0);
        let alerts: Vec<bool> = view
            .metrics
            .unwrap()
            .disks
            .iter()
            .map(|d| d.alerts)
            .collect();
        assert_eq!(alerts, [true, false]);

        // Switched on: it alerts at once, without a new read; the entry has no own thresholds.
        let on = svc
            .set_thresholds(&alert_req("/data", DiskAlert::On))
            .unwrap();
        let m = &on.machines[0];
        assert_eq!(m.alerts.len(), 1);
        assert_eq!(m.alerts[0].mount.as_deref(), Some("/data"));
        assert_eq!(m.thresholds.disks[0].alert, Some(true));
        assert!(!m.thresholds.disks[0].own_thresholds);
        assert!(m.metrics.as_ref().unwrap().disks[1].alerts);

        // Off on the system disk silences it whatever its thresholds.
        std::fs::write(
            dir.path().join("machines.toml"),
            "[[machine]]\nname = \"m\"\nhost = \"m\"\n[machine.disks.\"/\"]\ndisk_percent = 10\n",
        )
        .unwrap();
        let t = svc.set_thresholds(&alert_req("/", DiskAlert::Off)).unwrap();
        let m = &t.machines[0];
        assert!(m.alerts.is_empty(), "{:?}", m.alerts);
        assert!(m.thresholds.disks[0].own_thresholds);
        assert_eq!(m.thresholds.disks[0].alert, Some(false));
        let t = svc
            .set_thresholds(&alert_req("/", DiskAlert::Default))
            .unwrap();
        assert_eq!(t.machines[0].alerts.len(), 1);
    }

    #[test]
    fn the_main_disk_falls_back_to_the_system_disk_then_the_fullest() {
        let (_dir, svc, _rx) = service("[[machine]]\nname = \"m\"\nhost = \"m\"\n");
        let read = |disks: Vec<DiskUsage>| {
            let mut state = svc.lock();
            let mut m = metrics(1, 1);
            m.disks = disks;
            state.entries[0].apply(Ok(m), 1, 1, 60);
        };
        read(vec![disk("/", 40, true), disk("/data", 90, false)]);
        let view = svc.snapshot().machines.remove(0);
        assert_eq!(view.main_disk.as_deref(), Some("/"));
        assert_eq!(view.main_disk_setting, None);
        assert_eq!(view.history.last().unwrap().disk_percent, Some(40));

        let snap = svc
            .set_main_disk(&MainDiskRequest {
                machine: "m".into(),
                mount: Some("/data".into()),
            })
            .unwrap();
        assert_eq!(snap.machines[0].main_disk.as_deref(), Some("/data"));
        read(vec![disk("/", 40, true), disk("/data", 90, false)]);
        let view = svc.snapshot().machines.remove(0);
        assert_eq!(view.history.last().unwrap().disk_percent, Some(90));

        // Not in the read: the system disk, else the fullest.
        let snap = svc
            .set_main_disk(&MainDiskRequest {
                machine: "m".into(),
                mount: Some("/gone".into()),
            })
            .unwrap();
        assert_eq!(snap.machines[0].main_disk.as_deref(), Some("/"));
        assert_eq!(snap.machines[0].main_disk_setting.as_deref(), Some("/gone"));
        read(vec![disk("/a", 30, false), disk("/b", 70, false)]);
        assert_eq!(svc.snapshot().machines[0].main_disk.as_deref(), Some("/b"));

        let snap = svc
            .set_main_disk(&MainDiskRequest {
                machine: "m".into(),
                mount: None,
            })
            .unwrap();
        assert_eq!(snap.machines[0].main_disk_setting, None);
        let unknown = svc.set_main_disk(&MainDiskRequest {
            machine: "x".into(),
            mount: None,
        });
        assert_eq!(unknown.unwrap_err().code, ErrorCode::UnknownResource);
    }

    #[test]
    fn a_changed_file_is_published_once() {
        let (dir, svc, mut rx) = service("[[machine]]\nname = \"m\"\nhost = \"m\"\n");
        assert!(rx.try_recv().is_err(), "the first read is not an event");
        std::fs::remove_file(dir.path().join("machines.toml")).unwrap();
        svc.reload(true);
        let Ok(Event::MachinesChanged(s)) = rx.try_recv() else {
            panic!("no machines.changed")
        };
        assert!(!s.configured && s.machines.is_empty());
        svc.reload(true);
        assert!(rx.try_recv().is_err(), "an unchanged file is no event");
    }

    #[tokio::test]
    async fn refresh_does_not_read_a_machine_twice() {
        let (_dir, svc, _rx) = service("[[machine]]\nname = \"m\"\nhost = \"m\"\n");
        svc.lock().entries[0].probing = true;
        let at_once = svc.refresh(None, false).await.unwrap();
        assert!(at_once.machines[0].history.is_empty());
        let waiting = tokio::spawn({
            let svc = svc.clone();
            async move { svc.refresh(Some("m".into()), true).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiting.is_finished(), "it waits for the read in flight");
        {
            let mut state = svc.lock();
            let e = &mut state.entries[0];
            e.probing = false;
            e.apply(Ok(metrics(1, 1)), 1, 2, 60);
        }
        svc.probed.notify_waiters();
        let snapshot = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.machines[0].history.len(), 1, "no second read");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(3_613_240_000), "3.6 GB");
        assert_eq!(human_bytes(950_000_000), "950 MB");
        assert_eq!(human_bytes(2_100_000_000_000), "2.1 TB");
    }
}
