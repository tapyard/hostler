//! Service update checks (spec §6.7): once a day the service reads hostler's crates.io sparse
//! index file with `curl`, compares the highest stable version with its own and reports it. It
//! never installs anything. State lives in the home's store (`updates.*` settings).

use std::collections::VecDeque;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::sync::{Notify, watch};

use super::events::EventBus;
use crate::contract::updates::{UpdateCheckRequest, UpdateStatus};
use crate::contract::wire::Event;
use crate::contract::{ErrorCode, HostlerError};
use crate::store::Store;

/// The sparse-index file cargo itself reads for the `hostler` crate.
pub const INDEX_URL: &str = "https://index.crates.io/ho/st/hostler";
/// `on` (also when absent) or `off`.
const SETTING_CHECK: &str = "updates.check";
/// The last check's result, one JSON row (`LastCheck`), so time, version and error are written
/// together.
const SETTING_LAST: &str = "updates.last_check";
/// Backpressure on setting changes while another SQLite writer holds the database.
const MAX_PENDING_SETTINGS: usize = 64;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
/// The first check of a service run waits this long after the start.
pub const START_DELAY_MS: i64 = 5 * MINUTE_MS;
pub const INTERVAL_MS: i64 = 24 * HOUR_MS;
pub const RETRY_MS: i64 = 6 * HOUR_MS;
/// "Check now" runs at most once a minute.
pub const NOW_MIN_GAP_MS: i64 = MINUTE_MS;
const NOW_MIN_GAP: Duration = Duration::from_millis(NOW_MIN_GAP_MS as u64);
/// The longest single sleep of the schedule: a monotonic timer stops while the Mac sleeps, so
/// the wall clock is looked at again at least this often.
const MAX_SLEEP: Duration = Duration::from_secs(15 * 60);
/// How often an unreadable `updates.check` is read again.
const REREAD: Duration = Duration::from_secs(60);
/// The index answer is read up to this size; a larger one is an error.
const MAX_ANSWER: usize = 1 << 20;
/// Beyond curl's own `--max-time 20`.
const CURL_DEADLINE: Duration = Duration::from_secs(25);
/// "Check now" answers after at most this long; a slower check finishes on its own and
/// publishes `service.update_changed`.
pub const NOW_ANSWER_BOUND: Duration = Duration::from_secs(2);

pub const NO_CURL: &str = "curl is not installed; the update check needs it";
pub const BAD_TEST_URL: &str = "HOSTLER_TEST_UPDATE_INDEX_URL must be file:// or http://127.0.0.1:";
pub const DEBUG_NO_SOURCE: &str =
    "debug builds check for updates only with HOSTLER_TEST_UPDATE_INDEX_URL";
pub const FORCED_OFF: &str =
    "HOSTLER_UPDATE_CHECK=0 in the service's environment turns the update check off";
pub const SETTING_UNREADABLE: &str =
    "the update-check setting cannot be read; checks stay off until it can";

/// What the environment decides, read once when the service starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// `HOSTLER_UPDATE_CHECK=0`.
    pub forced_off: bool,
    /// Debug builds: `HOSTLER_TEST_UPDATE_INDEX_URL` (never read by release builds).
    pub test_url: Option<String>,
}

impl Config {
    pub fn from_env() -> Config {
        Config {
            forced_off: std::env::var_os("HOSTLER_UPDATE_CHECK").is_some_and(|v| v == "0"),
            test_url: if cfg!(debug_assertions) {
                std::env::var("HOSTLER_TEST_UPDATE_INDEX_URL").ok()
            } else {
                None
            },
        }
    }
}

/// Where a check reads from: the URL and the one protocol curl may use for it (P-5).
#[derive(Debug, PartialEq, Eq)]
pub struct Source {
    pub url: String,
    pub proto: &'static str,
    /// Debug fixtures only: no proxy ever sees them.
    pub no_proxy: bool,
}

/// The release URL over https only; in debug builds only a local absolute `file:///` URL or
/// `http://127.0.0.1:<port>` (the whole authority, so no user information can move the host),
/// and no request at all without one.
pub fn index_source(debug: bool, test_url: Option<&str>) -> Result<Source, &'static str> {
    if !debug {
        return Ok(Source {
            url: INDEX_URL.into(),
            proto: "=https",
            no_proxy: false,
        });
    }
    let url = test_url.ok_or(DEBUG_NO_SOURCE)?;
    // curl's URL globbing (`[]`, `{}`) and anything a shell or parser could read differently.
    let plain = url
        .chars()
        .all(|c| c.is_ascii_graphic() && !"[]{}\\".contains(c));
    let proto = if !plain {
        return Err(BAD_TEST_URL);
    } else if url.starts_with("file:///") && !url.starts_with("file:////") {
        "=file"
    } else if url
        .strip_prefix("http://127.0.0.1:")
        .is_some_and(|rest| loopback_port(rest).is_some())
    {
        "=http"
    } else {
        return Err(BAD_TEST_URL);
    };
    Ok(Source {
        url: url.into(),
        proto,
        no_proxy: true,
    })
}

/// The port of `http://127.0.0.1:<rest>`: decimal digits up to the path, 1..=65535.
fn loopback_port(rest: &str) -> Option<u16> {
    let port = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    (!port.is_empty() && port.len() <= 5 && port.bytes().all(|b| b.is_ascii_digit()))
        .then(|| port.parse().ok())
        .flatten()
        .filter(|port| *port != 0)
}

/// curl's argv: `-q` first so no `.curlrc` adds anything; `User-Agent: hostler` and
/// `Accept: */*` are the only headers set. Debug fixtures add `--noproxy *`.
pub fn curl_args(source: &Source) -> Vec<String> {
    let mut args: Vec<String> = [
        "-q",
        "-fsS",
        "--proto",
        source.proto,
        "--max-time",
        "20",
        "-A",
        "hostler",
        "-H",
        "Accept: */*",
    ]
    .map(String::from)
    .to_vec();
    if source.no_proxy {
        args.extend(["--noproxy".into(), "*".into()]);
    }
    args.push(source.url.clone());
    args
}

/// A plain `MAJOR.MINOR.PATCH` (no leading zeros); anything else (a pre-release, build
/// metadata) is `None`.
pub fn stable_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.split('.');
    let mut number = || {
        let part = parts.next()?;
        let digits = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        (digits && (part == "0" || !part.starts_with('0')))
            .then(|| part.parse().ok())
            .flatten()
    };
    let version = (number()?, number()?, number()?);
    parts.next().is_none().then_some(version)
}

/// The highest non-yanked stable version in a sparse-index file; lines that do not parse are
/// skipped.
pub fn latest_in_index(text: &str) -> Result<String, String> {
    #[derive(serde::Deserialize)]
    struct Line {
        vers: String,
        #[serde(default)]
        yanked: bool,
    }
    text.lines()
        .filter_map(|line| serde_json::from_str::<Line>(line).ok())
        .filter(|line| !line.yanked)
        .filter_map(|line| stable_version(&line.vers).map(|v| (v, line.vers)))
        .max_by_key(|(v, _)| *v)
        .map(|(_, vers)| vers)
        .ok_or_else(|| "index.crates.io answered without a released hostler version".into())
}

fn newer(latest: Option<&str>, current: &str) -> bool {
    match (latest.and_then(stable_version), stable_version(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// When the next scheduled check runs, in ms since the epoch; `None` while checks are off.
/// 24 h after a success, 6 h after a failure; a check that is missing, overdue at the start or
/// stamped in the future (a clock set back) runs `START_DELAY_MS` after the start.
pub fn next_check_at(
    now_ms: i64,
    started_ms: i64,
    enabled: bool,
    last_ms: Option<i64>,
    failed: bool,
) -> Option<i64> {
    if !enabled {
        return None;
    }
    let earliest = started_ms + START_DELAY_MS;
    Some(match last_ms.filter(|last| *last <= now_ms) {
        None => earliest,
        Some(last) => {
            let due = last + if failed { RETRY_MS } else { INTERVAL_MS };
            if due <= started_ms { earliest } else { due }
        }
    })
}

/// Whether "check now" may run by the stored time, before this run made a check of its own: at
/// most once a minute; a time in the future (a clock set back) does not block it.
pub fn may_check_now(now_ms: i64, last_ms: Option<i64>) -> bool {
    last_ms.is_none_or(|last| now_ms - last >= NOW_MIN_GAP_MS || now_ms < last)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn curl_program() -> &'static str {
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

/// One check: runs curl and returns the highest version or the error to keep.
async fn fetch(config: &Config) -> Result<String, String> {
    let source = index_source(cfg!(debug_assertions), config.test_url.as_deref())?;
    run_curl(curl_command(&source)).await
}

fn curl_command(source: &Source) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(curl_program());
    // curl's own messages are never kept: they can quote a proxy URL with its password.
    command
        .args(curl_args(source))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: the service has no console to share.
        command.creation_flags(0x0800_0000);
    }
    command
}

async fn run_curl(mut command: tokio::process::Command) -> Result<String, String> {
    let mut child = command.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => NO_CURL.to_owned(),
        _ => "cannot run curl".to_owned(),
    })?;
    let Some(stdout) = child.stdout.take() else {
        return Err("cannot read curl's output".into());
    };
    let finished = tokio::time::timeout(CURL_DEADLINE, async {
        let mut out = Vec::new();
        // Stops at the cap without waiting for the end of the answer.
        stdout
            .take(MAX_ANSWER as u64 + 1)
            .read_to_end(&mut out)
            .await
            .map_err(|_| "cannot read curl's output".to_owned())?;
        if out.len() > MAX_ANSWER {
            return Err("index.crates.io answered with more than 1 MiB".to_owned());
        }
        let status = child
            .wait()
            .await
            .map_err(|_| "curl did not finish".to_owned())?;
        Ok((status, out))
    })
    .await;
    // On every early return `child` is dropped here and killed (`kill_on_drop`).
    let (status, out) = finished
        .map_err(|_| "index.crates.io did not answer: curl did not finish in time".to_owned())??;
    if !status.success() {
        return Err(format!(
            "index.crates.io did not answer: {}",
            exit_reason(status.code())
        ));
    }
    latest_in_index(&String::from_utf8_lossy(&out))
}

/// A fixed text per curl exit code (never curl's own words).
fn exit_reason(code: Option<i32>) -> String {
    let text = match code {
        None => return "curl was stopped".into(),
        Some(5) => "the proxy's name could not be resolved",
        Some(6) => "the host name could not be resolved",
        Some(7) => "no connection could be made",
        Some(22) => "the server answered with an HTTP error",
        Some(28) => "the request timed out",
        Some(35) => "the TLS handshake failed",
        Some(37) => "the file could not be read",
        Some(47) => "too many redirects",
        Some(52) => "the server sent nothing",
        Some(56) => "the connection broke while receiving",
        Some(60) => "the server's certificate is not trusted",
        Some(code) => return format!("curl ended with exit code {code}"),
    };
    text.into()
}

/// The stored result of the last check.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct LastCheck {
    at_ms: Option<i64>,
    latest: Option<String>,
    error: Option<String>,
}

/// `updates.check` as read from the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    On,
    Off,
    /// A read error or a value other than `on`/`off`: checks stay off and it is read again.
    Unreadable,
}

fn read_setting(store: &Store) -> Setting {
    match store.setting(SETTING_CHECK) {
        Ok(None) => Setting::On,
        Ok(Some(v)) if v == "on" => Setting::On,
        Ok(Some(v)) if v == "off" => Setting::Off,
        Ok(Some(_)) => Setting::Unreadable,
        Err(e) => {
            tracing::warn!("update check: cannot read {SETTING_CHECK}: {e:#}");
            Setting::Unreadable
        }
    }
}

fn read_last(store: &Store) -> LastCheck {
    match store.setting(SETTING_LAST) {
        Ok(Some(text)) => serde_json::from_str(&text).unwrap_or_default(),
        Ok(None) => LastCheck::default(),
        Err(e) => {
            tracing::warn!("update check: cannot read {SETTING_LAST}: {e:#}");
            LastCheck::default()
        }
    }
}

enum Save {
    Setting { on: bool, reload: bool },
    Result(LastCheck),
}

struct Inner {
    closed: bool,
    /// Dropping the sender releases every caller waiting for this same fetch.
    flight: Option<watch::Sender<()>>,
    pending: VecDeque<Save>,
    /// The person's latest on/off answer that SQLite has not stored yet: a shutdown writes it
    /// before the poller exits, so an acknowledged `--off` survives a restart (T5-R5-1).
    unsaved_setting: Option<bool>,
    setting_save_failed: bool,
    result_save_failed: bool,
    setting: Setting,
    /// The last check's error, shown when no setting problem takes its place.
    check_error: Option<String>,
    status: UpdateStatus,
    /// When this run last started a check (monotonic, for the one-minute limit).
    last_attempt: Option<Instant>,
}

pub struct UpdateChecker {
    // Only the blocking pool uses the store. Requests take just the snapshot lock.
    store: Mutex<Store>,
    inner: Mutex<Inner>,
    events: EventBus,
    config: Config,
    /// The service start, monotonic: in wall terms it is `wall - started.elapsed()`, so a clock
    /// set back after the start does not stall the schedule.
    started: Instant,
    wake: Notify,
    save: Notify,
    wall: fn() -> i64,
    now_gap: Duration,
}

impl UpdateChecker {
    pub fn new(store: Store, events: EventBus) -> Self {
        Self::with_config(store, events, Config::from_env())
    }

    pub fn with_config(store: Store, events: EventBus, config: Config) -> Self {
        let setting = read_setting(&store);
        let last = read_last(&store);
        let current = super::lifecycle::service_version();
        let mut inner = Inner {
            closed: false,
            flight: None,
            pending: VecDeque::new(),
            unsaved_setting: None,
            setting_save_failed: false,
            result_save_failed: false,
            setting,
            check_error: last.error,
            status: UpdateStatus {
                revision: 0,
                enabled: false,
                available: false,
                current,
                latest: last.latest,
                checked_at_ms: last.at_ms,
                error: None,
            },
            last_attempt: None,
        };
        inner.status = derived(&inner, &config, inner.status.clone());
        Self {
            store: Mutex::new(store),
            inner: Mutex::new(inner),
            events,
            config,
            started: Instant::now(),
            save: Notify::new(),
            wake: Notify::new(),
            wall: now_ms,
            now_gap: NOW_MIN_GAP,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Own the fetch directly, including manual checks. Arm shutdown even before the first poll.
    pub fn run(self: Arc<Self>) -> impl Future<Output = ()> {
        struct Poller(Arc<UpdateChecker>);
        impl Drop for Poller {
            fn drop(&mut self) {
                let mut inner = self.0.lock();
                inner.closed = true;
                inner.flight = None;
                inner.pending.clear();
                let unsaved = inner.unsaved_setting.take();
                drop(inner);
                // A blocking write already inside SQLite cannot be cancelled. Drain just that
                // write before the poller exits, without holding the snapshot lock; then store
                // the person's last on/off answer if it never reached SQLite.
                let drain = || {
                    let store = self.0.store.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(on) = unsaved
                        && let Err(e) =
                            store.set_setting(SETTING_CHECK, Some(if on { "on" } else { "off" }))
                    {
                        tracing::warn!("update check: cannot save the setting at shutdown: {e:#}");
                    }
                };
                if tokio::runtime::Handle::try_current().is_ok_and(|handle| {
                    handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
                }) {
                    tokio::task::block_in_place(drain);
                } else {
                    drain();
                }
            }
        }
        let poller = Poller(self);
        async move {
            let checker = &poller.0;
            tokio::join!(checker.schedule(), checker.persist());
        }
    }

    async fn schedule(self: &Arc<Self>) {
        loop {
            let (wait, unreadable) = {
                let mut inner = self.lock();
                let wall = (self.wall)();
                let unreadable = inner.setting == Setting::Unreadable;
                let wait = if !inner.status.enabled {
                    inner.flight = None;
                    if unreadable { REREAD } else { MAX_SLEEP }
                } else if inner.flight.is_some() {
                    Duration::ZERO
                } else {
                    let due = self.next_at(&inner, wall).expect("enabled");
                    Duration::from_millis(u64::try_from(due.saturating_sub(wall)).unwrap_or(0))
                        .max(self.cooldown(&inner))
                        .min(MAX_SLEEP)
                };
                if wait.is_zero() {
                    inner.flight.get_or_insert_with(|| watch::channel(()).0);
                    inner.last_attempt = Some(Instant::now());
                }
                (wait, unreadable)
            };
            if wait.is_zero() {
                let result = fetch(&self.config).await;
                self.finish(result);
                continue;
            }
            tokio::select! {
                () = tokio::time::sleep(wait) => {
                    if unreadable {
                        self.reread_setting().await;
                    }
                }
                () = self.wake.notified() => {}
            }
        }
    }

    fn cooldown(&self, inner: &Inner) -> Duration {
        inner.last_attempt.map_or(Duration::ZERO, |at| {
            self.now_gap.saturating_sub(at.elapsed())
        })
    }

    /// The next scheduled check in wall terms (`next_check_at` from the monotonic start).
    fn next_at(&self, inner: &Inner, wall: i64) -> Option<i64> {
        let elapsed = i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX);
        next_check_at(
            wall,
            wall.saturating_sub(elapsed),
            inner.status.enabled,
            inner.status.checked_at_ms,
            inner.check_error.is_some(),
        )
    }

    pub fn status(&self) -> Option<UpdateStatus> {
        Some(self.lock().status.clone())
    }

    /// Requests on one connection are serial. Wait only for the shared fetch, never for a save.
    pub async fn check(&self, req: &UpdateCheckRequest) -> Result<UpdateStatus, HostlerError> {
        let deadline = tokio::time::Instant::now() + NOW_ANSWER_BOUND;
        let mut done = {
            let mut inner = self.lock();
            if inner.closed && req.enabled.is_some() {
                return Err(HostlerError {
                    code: ErrorCode::ServiceBusy,
                    message: "the service is stopping; change the update check after it starts"
                        .into(),
                    details: serde_json::json!({}),
                    recovery: None,
                });
            }
            if inner.closed || (!req.now && req.enabled.is_none()) {
                return Ok(inner.status.clone());
            }
            if let Some(on) = req.enabled {
                if inner.pending.len() >= MAX_PENDING_SETTINGS {
                    return Err(HostlerError {
                        code: ErrorCode::ServiceBusy,
                        message: "too many pending update-check settings".into(),
                        details: serde_json::json!({}),
                        recovery: None,
                    });
                }
                let reload = inner.setting == Setting::Unreadable;
                inner.setting = if on { Setting::On } else { Setting::Off };
                inner.pending.push_back(Save::Setting { on, reload });
                inner.unsaved_setting = Some(on);
                self.save.notify_one();
                let next = inner.status.clone();
                self.commit(&mut inner, next);
                self.wake.notify_one();
            }
            if !req.now || !inner.status.enabled {
                return Ok(inner.status.clone());
            }
            if let Some(flight) = &inner.flight {
                flight.subscribe()
            } else {
                if !self.cooldown(&inner).is_zero()
                    || (inner.last_attempt.is_none()
                        && !may_check_now((self.wall)(), inner.status.checked_at_ms))
                {
                    return Ok(inner.status.clone());
                }
                let (flight, done) = watch::channel(());
                inner.flight = Some(flight);
                self.wake.notify_one();
                done
            }
        };
        let _ = tokio::time::timeout_at(deadline, done.changed()).await;
        Ok(self.lock().status.clone())
    }

    fn finish(&self, result: Result<String, String>) {
        if let Err(error) = &result {
            tracing::info!("update check: {error}");
        }
        let mut inner = self.lock();
        let last = LastCheck {
            at_ms: Some((self.wall)()),
            latest: result
                .as_ref()
                .ok()
                .cloned()
                .or_else(|| inner.status.latest.clone()),
            error: result.err(),
        };
        inner.pending.push_back(Save::Result(last.clone()));
        self.save.notify_one();
        self.apply_last(&mut inner, last);
        inner.flight = None;
    }

    /// The sole consumer saves changes in snapshot order. A busy writer never stalls the fetch.
    async fn persist(self: &Arc<Self>) {
        loop {
            let job = self.lock().pending.pop_front();
            let Some(job) = job else {
                self.save.notified().await;
                continue;
            };
            let setting = matches!(job, Save::Setting { .. });
            let checker = self.clone();
            let saved = tokio::task::spawn_blocking(move || {
                let store = checker.store.lock().unwrap_or_else(PoisonError::into_inner);
                if checker.lock().closed {
                    return Ok(None);
                }
                match job {
                    Save::Setting { on, reload } => {
                        store.set_setting(SETTING_CHECK, Some(if on { "on" } else { "off" }))?;
                        let mut inner = checker.lock();
                        // Stored, unless a newer answer is still queued behind this one.
                        if inner.unsaved_setting == Some(on)
                            && !inner
                                .pending
                                .iter()
                                .any(|j| matches!(j, Save::Setting { .. }))
                        {
                            inner.unsaved_setting = None;
                        }
                        drop(inner);
                        Ok(reload.then(|| read_last(&store)))
                    }
                    Save::Result(last) => {
                        let row = serde_json::to_string(&last)?;
                        store.set_setting(SETTING_LAST, Some(&row))?;
                        Ok(None)
                    }
                }
            })
            .await
            .unwrap_or_else(|e| Err(anyhow::Error::from(e)));
            if let Err(e) = &saved {
                tracing::warn!("update check: cannot save state: {e:#}");
            }
            let mut inner = self.lock();
            if setting {
                inner.setting_save_failed = saved.is_err();
            } else {
                inner.result_save_failed = saved.is_err();
            }
            // An explicit choice can restore an unreadable setting. Never overwrite a
            // fresher fetch that completed while SQLite was busy.
            if let Ok(Some(last)) = saved
                && !inner
                    .pending
                    .iter()
                    .any(|job| matches!(job, Save::Result(_)))
            {
                self.apply_last(&mut inner, last);
                self.wake.notify_one();
            } else {
                let next = inner.status.clone();
                self.commit(&mut inner, next);
            }
        }
    }

    async fn reread_setting(self: &Arc<Self>) {
        let checker = self.clone();
        let Ok((setting, last)) = tokio::task::spawn_blocking(move || {
            let store = checker.store.lock().unwrap_or_else(PoisonError::into_inner);
            (read_setting(&store), read_last(&store))
        })
        .await
        else {
            return;
        };
        let mut inner = self.lock();
        if inner.setting == Setting::Unreadable && setting != Setting::Unreadable {
            inner.setting = setting;
            self.apply_last(&mut inner, last);
        }
    }

    fn apply_last(&self, inner: &mut Inner, last: LastCheck) {
        inner.check_error = last.error;
        let mut next = inner.status.clone();
        next.latest = last.latest;
        next.checked_at_ms = last.at_ms;
        self.commit(inner, next);
    }

    /// Takes `next` as the status: `enabled`, `available` and `error` derived, `revision` +1 on
    /// any change, and `service.update_changed` when `latest`, `available`, `enabled` or
    /// `error` changed (published under the lock that owns the state, events.rs).
    fn commit(&self, inner: &mut Inner, next: UpdateStatus) {
        let mut next = derived(inner, &self.config, next);
        next.revision = inner.status.revision;
        if next == inner.status {
            return;
        }
        next.revision += 1;
        let prev = std::mem::replace(&mut inner.status, next);
        let s = &inner.status;
        if (&prev.latest, prev.available, prev.enabled, &prev.error)
            != (&s.latest, s.available, s.enabled, &s.error)
        {
            self.events.publish(Event::ServiceUpdateChanged(s.clone()));
        }
    }
}

/// `enabled`, `available` and `error` from the setting, the environment and the last check.
fn derived(inner: &Inner, config: &Config, mut status: UpdateStatus) -> UpdateStatus {
    status.enabled = inner.setting == Setting::On && !config.forced_off;
    status.available = status.enabled && newer(status.latest.as_deref(), &status.current);
    status.error = if inner.setting_save_failed {
        Some("cannot save the update-check setting".into())
    } else if inner.result_save_failed {
        Some("cannot save the update-check result".into())
    } else if config.forced_off {
        Some(FORCED_OFF.into())
    } else if inner.setting == Setting::Unreadable {
        Some(SETTING_UNREADABLE.into())
    } else {
        inner.check_error.clone()
    };
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(lines: &[&str]) -> String {
        lines.join("\n")
    }

    fn line(vers: &str, yanked: bool) -> String {
        format!(
            r#"{{"name":"hostler","vers":"{vers}","deps":[],"cksum":"00","features":{{}},"yanked":{yanked},"v":2}}"#
        )
    }

    #[test]
    fn the_index_gives_the_highest_stable_unyanked_version() {
        let text = index(&[
            &line("0.0.8", false),
            &line("0.0.10", false),
            &line("0.0.9", false),
            &line("0.1.0", true),
            &line("0.2.0-alpha.1", false),
            &line("0.3.0+build", false),
            &line("01.0.0", false),
            &line("0.00.11", false),
            "not json",
            r#"{"name":"hostler"}"#,
            "",
        ]);
        assert_eq!(latest_in_index(&text).unwrap(), "0.0.10");
        assert!(latest_in_index("").is_err());
        assert!(latest_in_index(&line("0.1.0", true)).is_err());
        assert!(latest_in_index("garbage\n{}").is_err());
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer(Some("0.0.10"), "0.0.9"));
        assert!(newer(Some("1.0.0"), "0.99.99"));
        assert!(!newer(Some("0.0.9"), "0.0.9"));
        assert!(!newer(Some("0.0.8"), "0.0.9"));
        assert!(!newer(None, "0.0.9"));
        assert!(!newer(Some("0.0.10"), "dev"));
        assert_eq!(stable_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(stable_version("10.0.100"), Some((10, 0, 100)));
        for bad in [
            "1.2",
            "1.2.3.4",
            "1.2.3-rc.1",
            "1..3",
            "a.b.c",
            "1.2.+3",
            "01.0.0",
            "0.00.1",
        ] {
            assert_eq!(stable_version(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_schedule_waits_after_start_then_daily_and_retries_after_six_hours() {
        let start = 1_000_000_000_000;
        let now = start + 1;
        assert_eq!(next_check_at(now, start, false, None, false), None);
        assert_eq!(
            next_check_at(now, start, true, None, false),
            Some(start + START_DELAY_MS)
        );
        // Last check long ago: five minutes after the start.
        let old = start - 3 * INTERVAL_MS;
        assert_eq!(
            next_check_at(now, start, true, Some(old), false),
            Some(start + START_DELAY_MS)
        );
        // Last check an hour ago: 24 h after it.
        let recent = start - HOUR_MS;
        assert_eq!(
            next_check_at(now, start, true, Some(recent), false),
            Some(recent + INTERVAL_MS)
        );
        assert_eq!(
            next_check_at(now, start, true, Some(recent), true),
            Some(recent + RETRY_MS)
        );
        // T5-7: one minute left at the start stays one minute, not five.
        let almost = start - INTERVAL_MS + MINUTE_MS;
        assert_eq!(
            next_check_at(now, start, true, Some(almost), false),
            Some(start + MINUTE_MS)
        );
        // T5-5: a check stamped a year ahead (the clock was set back) is overdue.
        let future = now + 365 * INTERVAL_MS;
        assert_eq!(
            next_check_at(now, start, true, Some(future), false),
            Some(start + START_DELAY_MS)
        );
        assert!(!may_check_now(start, Some(start - NOW_MIN_GAP_MS + 1)));
        assert!(may_check_now(start, Some(start - NOW_MIN_GAP_MS)));
        assert!(may_check_now(start, Some(future)));
        assert!(may_check_now(start, None));
    }

    #[test]
    fn the_release_argv_is_exact_and_https_only() {
        let source = index_source(false, Some("http://127.0.0.1:1/x")).unwrap();
        assert_eq!(
            curl_args(&source),
            [
                "-q",
                "-fsS",
                "--proto",
                "=https",
                "--max-time",
                "20",
                "-A",
                "hostler",
                "-H",
                "Accept: */*",
                INDEX_URL
            ]
        );
    }

    #[test]
    fn debug_test_urls_are_local_files_or_loopback_http_without_a_proxy() {
        let file = index_source(true, Some("file:///tmp/hostler-0.0.99")).unwrap();
        assert_eq!(file.proto, "=file");
        let args = curl_args(&file);
        assert_eq!(args[..4], ["-q", "-fsS", "--proto", "=file"]);
        assert_eq!(args[10..], ["--noproxy", "*", "file:///tmp/hostler-0.0.99"]);
        let http = index_source(true, Some("http://127.0.0.1:18999/ho/st/hostler")).unwrap();
        assert_eq!(http.proto, "=http");
        assert!(http.no_proxy);
        for good in [
            "http://127.0.0.1:1",
            "http://127.0.0.1:65535/",
            "http://127.0.0.1:8080?x",
        ] {
            assert!(index_source(true, Some(good)).is_ok(), "{good}");
        }
        for bad in [
            "https://index.crates.io/ho/st/hostler",
            "http://localhost:1/x",
            "http://127.0.0.1.evil.example/x",
            "http://127.0.0.1/x",
            "http://127.0.0.1:/x",
            "http://127.0.0.1:0/x",
            "http://127.0.0.1:65536/x",
            // T5-2: user information moves the host.
            "http://127.0.0.1:80@example.invalid/index",
            "http://127.0.0.1:80:x@example.invalid/",
            "http://127.0.0.1:80\\@example.invalid/",
            "http://127.0.0.1:[1-9]/x",
            "http://127.0.0.1:80/{a,b}",
            "http://127.0.0.1:80/a b",
            "file://example.invalid/etc/hosts",
            "file://localhost/x",
            // A UNC path on Windows.
            "file:////server/share/hostler",
            "file:relative",
            "ftp://127.0.0.1:1/x",
            "",
        ] {
            assert_eq!(index_source(true, Some(bad)), Err(BAD_TEST_URL), "{bad}");
        }
        assert_eq!(index_source(true, None), Err(DEBUG_NO_SOURCE));
    }

    #[test]
    fn exit_codes_have_fixed_texts() {
        assert_eq!(
            exit_reason(Some(5)),
            "the proxy's name could not be resolved"
        );
        assert_eq!(exit_reason(Some(6)), "the host name could not be resolved");
        assert_eq!(exit_reason(Some(99)), "curl ended with exit code 99");
        assert_eq!(exit_reason(None), "curl was stopped");
    }

    type Rx = tokio::sync::broadcast::Receiver<super::super::events::Published>;

    fn checker_on(store: Store, config: Config) -> (Arc<UpdateChecker>, Rx) {
        let events = EventBus::new(16);
        let rx = events.subscribe();
        (
            Arc::new(UpdateChecker::with_config(store, events, config)),
            rx,
        )
    }

    fn checker(config: Config) -> (Arc<UpdateChecker>, Rx) {
        checker_on(Store::open_in_memory().unwrap(), config)
    }

    async fn eventually(mut ready: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while !ready() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("update state did not settle");
    }

    fn set(on: bool) -> UpdateCheckRequest {
        UpdateCheckRequest {
            enabled: Some(on),
            now: false,
        }
    }

    #[tokio::test]
    async fn abort_before_first_poll_closes_admission() {
        let (checker, mut rx) = checker(Config::default());
        let poller = tokio::spawn(checker.clone().run());
        poller.abort();
        assert!(poller.await.unwrap_err().is_cancelled());
        let before = checker.status().unwrap();
        let error = checker.check(&set(false)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::ServiceBusy);
        assert_eq!(checker.status().unwrap(), before);
        assert!(rx.try_recv().is_err());
    }

    /// T5-R5-1: an acknowledged `--off` that SQLite has not stored yet is written at shutdown.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unsaved_off_is_stored_at_shutdown() {
        let (checker, _rx) = checker(Config::default());
        checker.store.lock().unwrap().set_query_only(true);
        let poller = tokio::spawn(checker.clone().run());
        assert!(!checker.check(&set(false)).await.unwrap().enabled);
        eventually(|| checker.lock().setting_save_failed).await;
        assert_eq!(checker.lock().unsaved_setting, Some(false));
        checker.store.lock().unwrap().set_query_only(false);
        poller.abort();
        let _ = poller.await;
        assert_eq!(read_setting(&checker.store.lock().unwrap()), Setting::Off);
    }

    #[tokio::test]
    async fn a_full_save_queue_refuses_a_change_without_applying_it() {
        let (checker, _rx) = checker(Config::default());
        for _ in 0..MAX_PENDING_SETTINGS {
            checker.check(&set(false)).await.unwrap();
        }
        let error = checker.check(&set(true)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::ServiceBusy);
        assert!(!checker.status().unwrap().enabled);
    }

    #[tokio::test]
    async fn a_failed_setting_save_is_visible_and_retry_clears_the_error() {
        let (checker, _rx) = checker(Config::default());
        checker.store.lock().unwrap().set_query_only(true);
        let poller = tokio::spawn(checker.clone().run());
        assert!(!checker.check(&set(false)).await.unwrap().enabled);
        eventually(|| checker.lock().setting_save_failed).await;
        assert_eq!(
            checker.status().unwrap().error.as_deref(),
            Some("cannot save the update-check setting")
        );
        checker.store.lock().unwrap().set_query_only(false);
        checker.check(&set(false)).await.unwrap();
        eventually(|| checker.status().unwrap().error.is_none()).await;
        assert_eq!(read_setting(&checker.store.lock().unwrap()), Setting::Off);
        poller.abort();
    }

    #[tokio::test]
    async fn hostler_update_check_0_forces_checks_off() {
        let (checker, _rx) = checker(Config {
            forced_off: true,
            test_url: Some("http://127.0.0.1:9/never".into()),
        });
        let status = checker
            .check(&UpdateCheckRequest {
                enabled: Some(true),
                now: true,
            })
            .await
            .unwrap();
        assert!(!status.enabled);
        assert_eq!(status.checked_at_ms, None, "no check ran");
        assert_eq!(status.error.as_deref(), Some(FORCED_OFF));
    }

    /// T5-3: absent → on, `off` → off, a failed read → off with a safe error, read again later.
    #[tokio::test]
    async fn the_setting_is_on_only_when_read_as_on_or_absent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db.sqlite");
        let store = Store::open(&db).unwrap();
        assert_eq!(read_setting(&store), Setting::On);
        store.set_setting(SETTING_CHECK, Some("off")).unwrap();
        assert_eq!(read_setting(&store), Setting::Off);
        store.set_setting(SETTING_CHECK, Some("maybe")).unwrap();
        assert_eq!(read_setting(&store), Setting::Unreadable);
        store.set_setting(SETTING_CHECK, Some("off")).unwrap();

        let other = rusqlite::Connection::open(&db).unwrap();
        other
            .execute_batch("ALTER TABLE settings RENAME TO moved")
            .unwrap();
        assert_eq!(read_setting(&store), Setting::Unreadable);
        let (checker, _rx) = checker_on(store, Config::default());
        let status = checker.status().unwrap();
        assert!(!status.enabled);
        assert_eq!(status.error.as_deref(), Some(SETTING_UNREADABLE));

        other
            .execute_batch("ALTER TABLE moved RENAME TO settings")
            .unwrap();
        checker.reread_setting().await;
        let status = checker.status().unwrap();
        assert!(!status.enabled, "the stored off is kept");
        assert_eq!(status.error, None);

        // T5-R2-4: leaving the unreadable state by `--on` takes the stored last check too.
        let row = r#"{"at_ms":5,"latest":"999.0.0","error":"index.crates.io did not answer"}"#;
        checker
            .store
            .lock()
            .unwrap()
            .set_setting(SETTING_LAST, Some(row))
            .unwrap();
        other
            .execute_batch("ALTER TABLE settings RENAME TO moved")
            .unwrap();
        let (second, _rx) = checker_on(Store::open(&db).unwrap(), Config::default());
        assert_eq!(second.status().unwrap().latest, None);
        other
            .execute_batch("ALTER TABLE moved RENAME TO settings")
            .unwrap();
        let poller = tokio::spawn(second.clone().run());
        second.check(&set(true)).await.unwrap();
        eventually(|| second.status().unwrap().latest.is_some()).await;
        poller.abort();
        let status = second.status().unwrap();
        assert!(status.enabled && status.available);
        assert_eq!(status.latest.as_deref(), Some("999.0.0"));
        assert_eq!(status.checked_at_ms, Some(5));
        assert_eq!(
            status.error.as_deref(),
            Some("index.crates.io did not answer")
        );
    }

    /// T5-5: the start is monotonic; a wall clock set back an hour after the start still has
    /// the first check five minutes after the start, not an hour later.
    #[test]
    fn a_clock_set_back_after_the_start_keeps_the_schedule() {
        static WALL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
        fn wall() -> i64 {
            WALL.load(std::sync::atomic::Ordering::SeqCst)
        }
        let (mut checker, _rx) = checker(Config::default());
        Arc::get_mut(&mut checker).unwrap().wall = wall;
        let real = now_ms();
        WALL.store(real, std::sync::atomic::Ordering::SeqCst);
        let at = checker.next_at(&checker.lock(), wall()).unwrap();
        assert!((at - (real + START_DELAY_MS)).abs() < 5_000, "{at}");
        let back = real - HOUR_MS;
        WALL.store(back, std::sync::atomic::Ordering::SeqCst);
        let at = checker.next_at(&checker.lock(), wall()).unwrap();
        let wait = at - back;
        assert!(
            (START_DELAY_MS - 5_000..=START_DELAY_MS).contains(&wait),
            "the first check waits {wait} ms"
        );
    }

    /// `cfg(test)` without debug assertions would read the real index (T5-4).
    #[cfg(debug_assertions)]
    mod debug_source {
        use super::*;

        fn now() -> UpdateCheckRequest {
            UpdateCheckRequest {
                enabled: None,
                now: true,
            }
        }

        /// `file:///…` for a local path on every system (`file:///C:/…` on Windows).
        pub(super) fn file_url(path: &std::path::Path) -> String {
            let path = path.display().to_string().replace('\\', "/");
            format!(
                "file://{}{path}",
                if path.starts_with('/') { "" } else { "/" }
            )
        }

        fn file_config(path: &std::path::Path) -> Config {
            Config {
                forced_off: false,
                test_url: Some(file_url(path)),
            }
        }

        fn update_events(rx: &mut Rx) -> Vec<UpdateStatus> {
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|p| match p.event {
                    Event::ServiceUpdateChanged(s) => Some(s),
                    _ => None,
                })
                .collect()
        }

        /// Without the test URL a check records an error and spawns nothing.
        #[tokio::test]
        async fn a_debug_build_without_the_test_url_spawns_nothing() {
            let (checker, mut rx) = checker(Config::default());
            let poller = tokio::spawn(checker.clone().run());
            let status = checker.check(&now()).await.unwrap();
            assert_eq!(status.error.as_deref(), Some(DEBUG_NO_SOURCE));
            assert_eq!(status.latest, None);
            assert!(status.checked_at_ms.is_some());
            assert_eq!(status.revision, 1);
            assert_eq!(update_events(&mut rx).len(), 1);
            // Within a minute "now" does nothing.
            let again = checker.check(&now()).await.unwrap();
            assert_eq!(again, status);
            assert!(update_events(&mut rx).is_empty());
            poller.abort();
        }

        #[tokio::test]
        async fn a_check_reads_a_file_index_and_settings_persist() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("hostler");
            std::fs::write(
                &file,
                index(&[&line("0.0.1", false), &line("999.0.0", false)]),
            )
            .unwrap();
            let db = dir.path().join("db.sqlite");
            let (checker, mut rx) = checker_on(Store::open(&db).unwrap(), file_config(&file));
            let poller = tokio::spawn(checker.clone().run());
            let status = checker.check(&now()).await.unwrap();
            assert_eq!(status.latest.as_deref(), Some("999.0.0"), "{status:?}");
            assert!(status.available && status.error.is_none());
            assert_eq!(update_events(&mut rx), std::slice::from_ref(&status));

            let off = checker
                .check(&UpdateCheckRequest {
                    enabled: Some(false),
                    now: false,
                })
                .await
                .unwrap();
            assert!(!off.enabled && !off.available);
            assert_eq!(off.revision, status.revision + 1);
            let saved = Store::open(&db).unwrap();
            eventually(|| read_setting(&saved) == Setting::Off).await;
            poller.abort();
            drop(checker);

            let (reopened, _rx) = checker_on(Store::open(&db).unwrap(), file_config(&file));
            let status = reopened.status().unwrap();
            assert!(!status.enabled);
            assert_eq!(status.latest.as_deref(), Some("999.0.0"));
            assert_eq!(status.checked_at_ms, off.checked_at_ms);
        }

        /// T5-1: curl's own words (here the path, as they could be a proxy URL with its
        /// password) reach neither the status, the store nor the event.
        #[tokio::test]
        async fn curl_text_never_reaches_the_error() {
            let dir = tempfile::tempdir().unwrap();
            let marker = "MARKER-pw-7c1e";
            let db = dir.path().join("db.sqlite");
            let missing = dir.path().join(marker).join("hostler");
            let (checker, mut rx) = checker_on(Store::open(&db).unwrap(), file_config(&missing));
            let poller = tokio::spawn(checker.clone().run());
            let status = checker.check(&now()).await.unwrap();
            assert_eq!(
                status.error.as_deref(),
                Some("index.crates.io did not answer: the file could not be read")
            );
            let event = format!("{:?}", update_events(&mut rx));
            assert!(event.contains("could not be read") && !event.contains(marker));
            let saved = Store::open(&db).unwrap();
            eventually(|| read_last(&saved).at_ms.is_some()).await;
            poller.abort();
            let stored = saved.setting(SETTING_LAST).unwrap();
            assert!(!stored.unwrap().contains(marker));
        }

        /// T5-2: a debug fixture never goes through a proxy from the environment.
        #[tokio::test]
        async fn a_debug_fixture_bypasses_the_proxy() {
            use tokio::io::AsyncWriteExt;
            let trap = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let trap_url = format!("http://{}", trap.local_addr().unwrap());
            let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = server.local_addr().unwrap().port();
            let body = line("0.0.42", false);
            let serve = tokio::spawn(async move {
                let (mut stream, _) = server.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            });
            let url = format!("http://127.0.0.1:{port}/ho/st/hostler");
            let source = index_source(true, Some(&url)).unwrap();
            let mut command = curl_command(&source);
            for name in ["http_proxy", "HTTP_PROXY", "ALL_PROXY", "all_proxy"] {
                command.env(name, &trap_url);
            }
            command.env_remove("NO_PROXY").env_remove("no_proxy");
            assert_eq!(run_curl(command).await.as_deref(), Ok("0.0.42"));
            serve.await.unwrap();
            let trapped = tokio::time::timeout(Duration::from_millis(200), trap.accept()).await;
            assert!(trapped.is_err(), "the proxy was used");
        }

        /// T5-8: an answer over 1 MiB fails at once, not at the deadline.
        #[tokio::test]
        async fn an_oversized_answer_fails_fast() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("big");
            std::fs::write(&file, vec![b'x'; 8 << 20]).unwrap();
            let source = index_source(true, Some(&file_url(&file))).unwrap();
            let started = Instant::now();
            let result = run_curl(curl_command(&source)).await;
            assert_eq!(
                result,
                Err("index.crates.io answered with more than 1 MiB".into())
            );
            assert!(started.elapsed() < Duration::from_secs(10));
        }

        /// T5-5: the one-minute limit holds against wall-clock jumps either way, and two
        /// queued callers make one check. After the first check the index file is gone, so a
        /// second fetch would show as an error.
        #[tokio::test]
        async fn check_now_is_limited_by_a_monotonic_clock() {
            static WALL: std::sync::atomic::AtomicI64 =
                std::sync::atomic::AtomicI64::new(1_000_000_000_000);
            fn wall() -> i64 {
                WALL.load(std::sync::atomic::Ordering::SeqCst)
            }
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("hostler");
            std::fs::write(&file, line("999.0.0", false)).unwrap();
            let (mut checker, _rx) = checker(file_config(&file));
            Arc::get_mut(&mut checker).unwrap().wall = wall;
            let poller = tokio::spawn(checker.clone().run());
            let (first, second) = (now(), now());
            let (a, b) = tokio::join!(checker.check(&first), checker.check(&second));
            let (a, b) = (a.unwrap(), b.unwrap());
            assert_eq!(a, b, "the queued caller made no second check");
            assert!(a.error.is_none(), "{a:?}");
            std::fs::remove_file(&file).unwrap();
            for jump in [-1_000, 2 * MINUTE_MS, 365 * INTERVAL_MS] {
                WALL.store(
                    1_000_000_000_000 + jump,
                    std::sync::atomic::Ordering::SeqCst,
                );
                let status = checker.check(&now()).await.unwrap();
                assert_eq!(status, a, "a jump of {jump} ms let a check through");
            }
            poller.abort();
        }

        #[tokio::test]
        async fn abort_cancels_the_shared_fetch_and_closes_admission() {
            let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let (mut checker, mut rx) = checker(Config {
                test_url: Some(format!(
                    "http://{}/ho/st/hostler",
                    server.local_addr().unwrap()
                )),
                forced_off: false,
            });
            // The cooldown must not mask a second admission after shutdown.
            Arc::get_mut(&mut checker).unwrap().now_gap = Duration::ZERO;
            let before = checker.status().unwrap();
            let poller = tokio::spawn(checker.clone().run());
            let request = now();
            let abort = async {
                let (mut stream, _) = server.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }
                assert!(head.starts_with(b"GET /ho/st/hostler "));
                assert_eq!(checker.lock().flight.as_ref().unwrap().receiver_count(), 2);
                poller.abort();
                assert!(poller.await.unwrap_err().is_cancelled());
                // Keep the runtime and both ends of the listener alive after shutdown.
                let mut buf = [0; 1];
                match stream.read(&mut buf).await {
                    Ok(0) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                    other => panic!("curl did not close its socket: {other:?}"),
                }
            };
            tokio::time::timeout(Duration::from_secs(3), async {
                let (a, b, ()) =
                    tokio::join!(checker.check(&request), checker.check(&request), abort);
                assert_eq!(a.unwrap(), before);
                assert_eq!(b.unwrap(), before);
                assert_eq!(checker.check(&request).await.unwrap(), before);
            })
            .await
            .expect("curl or a caller outlived the poller");
            assert!(
                tokio::time::timeout(Duration::from_millis(200), server.accept())
                    .await
                    .is_err()
            );
            assert_eq!(checker.status().unwrap(), before);
            assert!(update_events(&mut rx).is_empty());
            assert_eq!(
                read_last(&checker.store.lock().unwrap()),
                LastCheck::default()
            );
        }

        /// T5-6: a result that cannot be saved leaves the stored previous result whole.
        #[tokio::test]
        async fn a_failed_save_keeps_the_previous_result_whole() {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("hostler");
            std::fs::write(&file, line("999.0.0", false)).unwrap();
            let db = dir.path().join("db.sqlite");
            let (mut checker, _rx) = checker_on(Store::open(&db).unwrap(), file_config(&file));
            Arc::get_mut(&mut checker).unwrap().now_gap = Duration::ZERO;
            let poller = tokio::spawn(checker.clone().run());
            let first = checker.check(&now()).await.unwrap();
            assert!(first.error.is_none());

            std::fs::remove_file(&file).unwrap();
            let saved = Store::open(&db).unwrap();
            eventually(|| read_last(&saved).at_ms == first.checked_at_ms).await;
            checker.store.lock().unwrap().set_query_only(true);
            let second = checker.check(&now()).await.unwrap();
            assert!(
                second.error.is_some(),
                "the in-memory state has the failure"
            );
            eventually(|| checker.lock().result_save_failed).await;
            poller.abort();
            drop(checker);

            let (reopened, _rx) = checker_on(Store::open(&db).unwrap(), file_config(&file));
            let stored = reopened.status().unwrap();
            assert_eq!(stored.checked_at_ms, first.checked_at_ms);
            assert_eq!(stored.latest, first.latest);
            assert_eq!(stored.error, None);
        }
    }
}
