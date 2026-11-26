//! Reads rn-looky's running heavy tasks as foreign holders (plan Task 11). The ledger is only
//! ever read; hostler never writes it and never fails because of it.
//!
//! **Times (P6 F-2).** rn-looky writes `enqueuedAt` when a task queues and `grantedAt` when it
//! gets the slot, both as JavaScript's `new Date().toISOString()` (`2026-10-23T09:00:00.000Z`);
//! a running entry without `grantedAt` is invalid to rn-looky itself. `owner.startTime` is the
//! owner's `ps -o lstart=` string, a liveness token only: it is local time in `ps`'s format, and
//! the owner may have started long before the task. So:
//! - `granted_at_ms` is `grantedAt` when it is a usable time, else `None`: the age is unknown,
//!   and every text says so instead of computing one. Usable (P6-L20): a real RFC 3339 instant
//!   (a calendar date that exists, no leap second), from 2000-01-01 to at most a day ahead of
//!   this machine's clock;
//! - `enqueued_at_ms`, which the contract requires, is `enqueuedAt` when usable, else the grant,
//!   else when hostler first read the entry. Never 0, which read as "20 775 days ago".

#[cfg(unix)]
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::contract::heavy::HeavyEntry;
use crate::heavy::engine::ForeignHeavySource;

#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::process::Command;

#[cfg(unix)]
use serde::Deserialize;

#[cfg(unix)]
use crate::contract::heavy::{EntrySource, HeavyState};
#[cfg(unix)]
use crate::procs::{ProcessIdentity, RunGroup};

/// Same tolerance rn-looky uses: the kernel rounds the boot instant by a second.
#[cfg(unix)]
const BOOT_TOLERANCE_SECONDS: u64 = 2;

pub struct LookyHeavy {
    #[cfg_attr(not(unix), allow(dead_code))]
    path: PathBuf,
    /// When this source first read each running entry (by ledger id): the last fallback of
    /// `enqueued_at_ms`. Forgotten once the entry is gone.
    #[cfg(unix)]
    first_seen: Mutex<HashMap<String, i64>>,
}

impl LookyHeavy {
    /// `HOSTLER_LOOKY_LEDGER`, else `~/.looky/ledger.json`.
    pub fn new() -> LookyHeavy {
        LookyHeavy::at(ledger_path())
    }

    fn at(path: PathBuf) -> LookyHeavy {
        LookyHeavy {
            path,
            #[cfg(unix)]
            first_seen: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for LookyHeavy {
    fn default() -> Self {
        LookyHeavy::new()
    }
}

fn ledger_path() -> PathBuf {
    if let Some(path) = std::env::var_os("HOSTLER_LOOKY_LEDGER") {
        return PathBuf::from(path);
    }
    match std::env::var_os("HOME") {
        Some(home) => PathBuf::from(home).join(".looky").join("ledger.json"),
        None => PathBuf::from(".looky").join("ledger.json"),
    }
}

/// How often the service reads the ledger, and how long its start waits for the first read.
const REFRESH_EVERY: Duration = Duration::from_secs(1);
const FIRST_READ_WAIT: Duration = Duration::from_secs(1);
/// O-1b: a ledger read this slow (its `ps` and `sysctl`) is logged.
const SLOW_READ: Duration = Duration::from_secs(5);

/// The service's source: `LookyHeavy` read on its own thread every second, `running()` the last
/// read. Its `ps` and `sysctl` calls never run under the heavy lock, which `claims.acquire` and
/// every tick take (O-1, Global Constraint 3).
pub struct RefreshedLooky {
    last: Arc<Mutex<Vec<HeavyEntry>>>,
}

impl RefreshedLooky {
    /// Starts the reads; waits up to a second for the first, so a start counts rn-looky's tasks.
    pub fn start(source: LookyHeavy) -> RefreshedLooky {
        let last = Arc::new(Mutex::new(Vec::new()));
        let weak = Arc::downgrade(&last);
        let (first, first_read) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("hostler-looky".into())
            .spawn(move || {
                loop {
                    let started = std::time::Instant::now();
                    let running = source.running();
                    let took = started.elapsed();
                    if took >= SLOW_READ {
                        tracing::warn!("slow rn-looky ledger read: {} ms", took.as_millis());
                    }
                    let Some(last) = weak.upgrade() else { return };
                    *last.lock().unwrap_or_else(PoisonError::into_inner) = running;
                    drop(last);
                    let _ = first.send(());
                    std::thread::sleep(REFRESH_EVERY);
                }
            });
        match spawned {
            Ok(_) => {
                let _ = first_read.recv_timeout(FIRST_READ_WAIT);
            }
            // R3-2: without the thread rn-looky's tasks never count; say so.
            Err(e) => tracing::warn!(
                "cannot start the rn-looky ledger reader ({e}); its heavy tasks are not counted"
            ),
        }
        RefreshedLooky { last }
    }
}

impl ForeignHeavySource for RefreshedLooky {
    fn running(&self) -> Vec<HeavyEntry> {
        self.last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl ForeignHeavySource for LookyHeavy {
    fn running(&self) -> Vec<HeavyEntry> {
        #[cfg(unix)]
        {
            self.running_unix()
        }
        #[cfg(not(unix))]
        {
            Vec::new()
        }
    }
}

#[cfg(unix)]
impl LookyHeavy {
    fn running_unix(&self) -> Vec<HeavyEntry> {
        use crate::heavy::engine::{Clock, SystemClock};
        let entries = self.live_entries();
        let now_ms = SystemClock.now_ms();
        let mut first_seen = self
            .first_seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        first_seen.retain(|id, _| entries.iter().any(|e| e.id == *id));
        entries
            .into_iter()
            .map(|entry| {
                let seen = *first_seen.entry(entry.id.clone()).or_insert(now_ms);
                foreign_entry(entry, seen, now_ms)
            })
            .collect()
    }

    /// The ledger's running entries whose owner or group lives in this boot.
    fn live_entries(&self) -> Vec<LedgerEntry> {
        // The ledger first: without a running task no process is started.
        let Some(heavy) = read_ledger(&self.path) else {
            return Vec::new();
        };
        if !heavy.entries.iter().any(|e| e.state == "running") {
            return Vec::new();
        }
        let Some(current_boot) = current_boot_seconds() else {
            return Vec::new();
        };

        heavy
            .entries
            .into_iter()
            .filter(|entry| {
                entry.state == "running"
                    && same_boot(&entry.owner.boot_id, current_boot)
                    && (owner_alive(entry.owner.pid, &entry.owner.start_time)
                        || entry
                            .process_group_id
                            .is_some_and(crate::procs::unix_group_has_live_member))
            })
            .collect()
    }
}

/// A live ledger entry as hostler's foreign holder; `first_seen_ms` is when this source first
/// read it, `now_ms` this read (see the module's "Times").
#[cfg(unix)]
fn foreign_entry(entry: LedgerEntry, first_seen_ms: i64, now_ms: i64) -> HeavyEntry {
    let usable = |value: &serde_json::Value| usable_time(value, now_ms);
    let granted_at_ms = entry.granted_at.as_ref().and_then(usable);
    let enqueued_at_ms = entry
        .enqueued_at
        .as_ref()
        .and_then(usable)
        .or(granted_at_ms)
        .unwrap_or(first_seen_ms);
    let boot_id = entry.owner.boot_id;
    HeavyEntry {
        id: format!("looky:{}", entry.id),
        ticket: entry.ticket,
        kind: entry.kind,
        command: entry.command,
        cwd: entry.path,
        workspace_root: None,
        // rn-looky's startTime is a `ps` string and its liveness is decided above;
        // hostler's numeric token is not used for foreign entries.
        holder: ProcessIdentity {
            pid: entry.owner.pid,
            boot_id: boot_id.clone(),
            start_time: 0,
        },
        child: None,
        group: entry
            .process_group_id
            .map(|pgid| RunGroup::UnixGroup { pgid, boot_id }),
        state: HeavyState::Running,
        enqueued_at_ms,
        granted_at_ms,
        source: EntrySource::RnLookyLedger,
    }
}

/// 2000-01-01T00:00:00Z: a ledger time before it is not rn-looky's (P6-L20).
#[cfg(unix)]
const EARLIEST_LEDGER_MS: i64 = 946_684_800_000;
/// How far ahead of this machine's clock a ledger time may be (P6-L20).
#[cfg(unix)]
const LEDGER_FUTURE_SLACK_MS: i64 = 86_400_000;

/// A ledger time as Unix milliseconds, when it is a string holding an RFC 3339 instant from
/// 2000-01-01 to at most a day after `now_ms`; anything else (absent, `null`, a number, junk,
/// an impossible date, a leap second, too early or too far ahead) is unknown.
#[cfg(unix)]
fn usable_time(value: &serde_json::Value, now_ms: i64) -> Option<i64> {
    rfc3339_ms(value.as_str()?).filter(|ms| {
        (EARLIEST_LEDGER_MS..=now_ms.saturating_add(LEDGER_FUTURE_SLACK_MS)).contains(ms)
    })
}

/// The days of `month` in `year` (proleptic Gregorian).
#[cfg(unix)]
fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 31,
    }
}

/// `YYYY-MM-DDTHH:MM:SS[.fraction](Z|±HH:MM)` (what `toISOString` writes, and RFC 3339's
/// offsets) as Unix milliseconds.
#[cfg(unix)]
fn rfc3339_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let digits = |from: usize, len: usize| -> Option<u32> {
        let part = s.get(from..from + len)?;
        part.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| part.parse().ok())
            .flatten()
    };
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
    let (hour, minute, second) = (digits(11, 2)?, digits(14, 2)?, digits(17, 2)?);
    // Only dates that exist; no leap second (`:60`), which `civil_ms` would roll over.
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut at = 19;
    let mut millis = 0i64;
    if b[at] == b'.' {
        let start = at + 1;
        at = start;
        while at < b.len() && b[at].is_ascii_digit() {
            at += 1;
        }
        if at == start {
            return None;
        }
        // Milliseconds: the first three digits, padded.
        let mut first = s[start..at.min(start + 3)].to_owned();
        while first.len() < 3 {
            first.push('0');
        }
        millis = first.parse().ok()?;
    }
    let offset_minutes = match b.get(at)? {
        b'Z' | b'z' if at + 1 == b.len() => 0,
        sign @ (b'+' | b'-') if at + 6 == b.len() && b[at + 3] == b':' => {
            let (h, m) = (digits(at + 1, 2)?, digits(at + 4, 2)?);
            if h > 23 || m > 59 {
                return None;
            }
            let minutes = i64::from(h * 60 + m);
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    let local =
        crate::devices::android::civil_ms(i64::from(year), month, day, hour, minute, second);
    Some(local + millis - offset_minutes * 60_000)
}

#[cfg(unix)]
#[derive(Deserialize)]
struct Ledger {
    #[serde(default)]
    heavy: Option<Heavy>,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct Heavy {
    #[serde(default)]
    entries: Vec<LedgerEntry>,
}

#[cfg(unix)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LedgerEntry {
    id: String,
    #[serde(default)]
    ticket: u64,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    path: String,
    owner: Owner,
    #[serde(default)]
    state: String,
    #[serde(default)]
    process_group_id: Option<u32>,
    /// Kept as JSON values: a mistyped time is unknown, never a reason to drop the ledger.
    #[serde(default)]
    enqueued_at: Option<serde_json::Value>,
    #[serde(default)]
    granted_at: Option<serde_json::Value>,
}

#[cfg(unix)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    pid: u32,
    boot_id: String,
    #[serde(default)]
    start_time: String,
}

#[cfg(unix)]
fn read_ledger(path: &Path) -> Option<Heavy> {
    let contents = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Ledger>(&contents).ok()?.heavy
}

#[cfg(unix)]
fn same_boot(recorded: &str, current: u64) -> bool {
    let Some(seconds) = recorded
        .strip_prefix("boot-")
        .and_then(|seconds| seconds.parse::<u64>().ok())
    else {
        return false;
    };
    seconds.abs_diff(current) <= BOOT_TOLERANCE_SECONDS
}

/// The owner lives while `ps -o stat=` is not a zombie and its start time matches exactly.
#[cfg(unix)]
fn owner_alive(pid: u32, recorded_start_time: &str) -> bool {
    let Some(state) = ps_field(pid, "stat") else {
        return false;
    };
    if state.is_empty() || state.starts_with('Z') {
        return false;
    }
    let Some(start_time) = ps_field(pid, "lstart") else {
        return false;
    };
    !start_time.is_empty() && start_time == recorded_start_time.trim()
}

#[cfg(unix)]
fn ps_field(pid: u32, field: &str) -> Option<String> {
    let output = Command::new("ps")
        .args(["-o", &format!("{field}="), "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8(output.stdout).ok()?.trim().to_string())
}

/// Seconds since the epoch at boot, as `kern.boottime`/`btime` report it.
#[cfg(target_os = "macos")]
fn current_boot_seconds() -> Option<u64> {
    let output = Command::new("sysctl")
        .args(["-n", "kern.boottime"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_kern_boottime(std::str::from_utf8(&output.stdout).ok()?)
}

#[cfg(target_os = "linux")]
fn current_boot_seconds() -> Option<u64> {
    parse_proc_stat_btime(&std::fs::read_to_string("/proc/stat").ok()?)
}

#[cfg(target_os = "macos")]
fn parse_kern_boottime(text: &str) -> Option<u64> {
    let rest = text.split("sec =").nth(1)?;
    rest.trim()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

#[cfg(target_os = "linux")]
fn parse_proc_stat_btime(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|seconds| seconds.trim().parse().ok())
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use serde_json::{Value, json};

    use super::*;

    fn looky(path: PathBuf) -> LookyHeavy {
        LookyHeavy::at(path)
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/looky")
            .join(name)
    }

    fn current_boot() -> String {
        format!("boot-{}", current_boot_seconds().expect("boot seconds"))
    }

    fn own_start_time() -> String {
        ps_field(std::process::id(), "lstart").expect("own start time")
    }

    fn own_group() -> u32 {
        // SAFETY: getpgrp takes no arguments and cannot fail.
        unsafe { libc::getpgrp() as u32 }
    }

    fn dead_pid() -> u32 {
        let mut child = Command::new("true").spawn().expect("spawn true");
        let pid = child.id();
        child.wait().expect("reap true");
        pid
    }

    fn entry(
        id: &str,
        pid: u32,
        boot_id: &str,
        start_time: &str,
        state: &str,
        group: Option<u32>,
    ) -> Value {
        json!({
            "id": id,
            "ticket": 1,
            "kind": "deps",
            "command": "yarn deps",
            "path": "/work/app",
            "owner": {"pid": pid, "bootId": boot_id, "startTime": start_time},
            "state": state,
            "enqueuedAt": "2026-01-01T00:00:00.000Z",
            "processGroupId": group,
        })
    }

    fn write_ledger(contents: Value) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ledger.json");
        std::fs::write(&path, contents.to_string()).expect("write ledger");
        (dir, path)
    }

    fn running(path: PathBuf) -> Vec<HeavyEntry> {
        looky(path).running()
    }

    #[test]
    fn missing_ledger_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(running(dir.path().join("absent.json")).is_empty());
    }

    #[test]
    fn ledger_without_heavy_is_empty() {
        assert!(running(fixture("without_heavy.json")).is_empty());
    }

    #[test]
    fn running_entry_with_live_owner_counts() {
        let (_dir, path) = write_ledger(json!({
            "heavy": {"entries": [entry(
                "h1-abc123",
                std::process::id(),
                &current_boot(),
                &own_start_time(),
                "running",
                None,
            )]}
        }));

        let entries = running(path);
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.id, "looky:h1-abc123");
        assert_eq!(entry.ticket, 1);
        assert_eq!(entry.kind, "deps");
        assert_eq!(entry.command, "yarn deps");
        assert_eq!(entry.cwd, "/work/app");
        assert_eq!(entry.holder.pid, std::process::id());
        assert_eq!(entry.state, HeavyState::Running);
        assert_eq!(entry.source, EntrySource::RnLookyLedger);
        assert_eq!(entry.group, None);
    }

    /// O-1: the service's source answers from its last read; a start waits for the first, and
    /// a changed ledger is seen within a refresh.
    #[test]
    fn refreshed_source_answers_the_last_read() {
        let (_dir, path) = write_ledger(json!({
            "heavy": {"entries": [entry(
                "h1", std::process::id(), &current_boot(), &own_start_time(), "running", None,
            )]}
        }));
        let source = RefreshedLooky::start(looky(path.clone()));
        // R3-3: real `ps` and `sysctl` may take longer than the start's wait on a loaded machine.
        let deadline = std::time::Instant::now() + REFRESH_EVERY * 5;
        while source.running().len() != 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the first read never landed"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        std::fs::remove_file(&path).unwrap();
        let deadline = std::time::Instant::now() + REFRESH_EVERY * 5;
        while !source.running().is_empty() {
            assert!(std::time::Instant::now() < deadline, "never refreshed");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn boot_within_two_seconds_counts() {
        let boot = current_boot_seconds().unwrap();
        let (_dir, path) = write_ledger(json!({
            "heavy": {"entries": [entry(
                "h1-abc123",
                std::process::id(),
                &format!("boot-{}", boot - 2),
                &own_start_time(),
                "running",
                None,
            )]}
        }));
        assert_eq!(running(path).len(), 1);

        let (_dir, path) = write_ledger(json!({
            "heavy": {"entries": [entry(
                "h1-abc123",
                std::process::id(),
                &format!("boot-{}", boot - 3),
                &own_start_time(),
                "running",
                None,
            )]}
        }));
        assert!(running(path).is_empty());
    }

    #[test]
    fn dead_owner_with_live_group_counts() {
        let (_dir, path) = write_ledger(json!({
            "heavy": {"entries": [entry(
                "h1-abc123",
                dead_pid(),
                &current_boot(),
                "Thu Jan  1 00:00:00 2026",
                "running",
                Some(own_group()),
            )]}
        }));

        assert_eq!(running(path).len(), 1);
    }

    #[test]
    fn dead_owner_and_group_ignored() {
        let (_dir, path) = write_ledger(json!({
            "heavy": {"entries": [entry(
                "h1-abc123",
                dead_pid(),
                &current_boot(),
                "Thu Jan  1 00:00:00 2026",
                "running",
                Some(999_999),
            )]}
        }));

        assert!(running(path).is_empty());
    }

    #[test]
    fn other_boot_ignored() {
        let (_dir, path) = write_ledger(json!({
            "heavy": {"entries": [entry(
                "h1-abc123",
                std::process::id(),
                "boot-1",
                &own_start_time(),
                "running",
                Some(own_group()),
            )]}
        }));

        assert!(running(path).is_empty());
    }

    /// P6 F-2: rn-looky's `toISOString` and RFC 3339's other spellings; everything else is
    /// unknown.
    #[test]
    fn ledger_times_are_rfc3339_instants() {
        const JAN_1_2026: i64 = 1_767_225_600_000;
        for (text, want) in [
            ("2026-01-01T00:00:00.000Z", Some(JAN_1_2026)),
            ("2026-01-01T00:00:00Z", Some(JAN_1_2026)),
            ("2026-01-01T00:00:00.5Z", Some(JAN_1_2026 + 500)),
            ("2026-01-01T00:00:00.123456789Z", Some(JAN_1_2026 + 123)),
            ("2026-01-01t00:00:00z", Some(JAN_1_2026)),
            ("2026-01-01T03:00:00+03:00", Some(JAN_1_2026)),
            ("2025-12-31T23:30:00-00:30", Some(JAN_1_2026)),
            ("2026-10-23T09:00:00.000Z", Some(1_792_746_000_000)),
            ("2024-02-29T00:00:00Z", Some(1_709_164_800_000)),
            ("1970-01-01T00:00:00.000Z", Some(0)),
            // `ps -o lstart=`, the owner's start token, is not a ledger time.
            ("Thu Jan  1 00:00:00 2026", None),
            ("", None),
            ("x", None),
            ("2026-01-01", None),
            ("2026-01-01T00:00:00", None),
            ("2026-01-01T00:00:00.Z", None),
            ("2026-13-01T00:00:00Z", None),
            ("2026-01-32T00:00:00Z", None),
            ("2026-01-01T24:00:00Z", None),
            ("2026-01-01T00:60:00Z", None),
            ("2026-01-01T00:00:61Z", None),
            // P6-L20: impossible dates and leap seconds.
            ("2026-01-01T00:00:60Z", None),
            ("2016-12-31T23:59:60Z", None),
            ("2026-02-29T00:00:00Z", None),
            ("2026-02-31T00:00:00Z", None),
            ("2026-04-31T00:00:00Z", None),
            ("2026-06-31T00:00:00Z", None),
            ("2026-09-31T00:00:00Z", None),
            ("2026-11-31T00:00:00Z", None),
            ("2026-00-10T00:00:00Z", None),
            ("2026-01-00T00:00:00Z", None),
            ("1900-02-29T00:00:00Z", None),
            ("2100-02-29T00:00:00Z", None),
            ("2000-02-29T00:00:00Z", Some(951_782_400_000)),
            ("2026-02-28T23:59:59Z", Some(1_772_323_199_000)),
            ("2026-12-31T23:59:59.999Z", Some(1_798_761_599_999)),
            ("2026-01-01T00:00:00+0300", None),
            ("2026-01-01T00:00:00+24:00", None),
            ("2026-01-01T00:00:00Zjunk", None),
            ("+026-01-01T00:00:00Z", None),
            ("2026-01-01T00:00:00.000Ü", None),
        ] {
            assert_eq!(rfc3339_ms(text), want, "{text:?}");
        }
        // Usable: a string from 2000-01-01 to a day ahead of now (P6-L20).
        let now = JAN_1_2026;
        let usable = |v: Value| usable_time(&v, now);
        assert_eq!(usable(json!("2026-01-01T00:00:00.000Z")), Some(JAN_1_2026));
        assert_eq!(usable(json!("2000-01-01T00:00:00Z")), Some(946_684_800_000));
        assert_eq!(usable(json!("1999-12-31T23:59:59.999Z")), None);
        assert_eq!(usable(json!("1970-01-01T00:00:00.000Z")), None);
        assert_eq!(usable(json!("1969-12-31T23:59:59Z")), None);
        assert_eq!(
            usable(json!("2026-01-02T00:00:00.000Z")),
            Some(JAN_1_2026 + 86_400_000)
        );
        assert_eq!(usable(json!("2026-01-02T00:00:00.001Z")), None);
        assert_eq!(usable(json!("9999-12-31T23:59:59Z")), None);
        assert_eq!(usable(json!("2026-02-31T00:00:00Z")), None);
        assert_eq!(usable(json!(JAN_1_2026)), None);
        assert_eq!(usable(Value::Null), None);
    }

    /// P6 F-2: the age is `grantedAt`, else unknown; `enqueued_at_ms` is `enqueuedAt`, else the
    /// grant, else the first read; never 0.
    #[test]
    fn foreign_times_come_from_the_ledger() {
        const ENQUEUED: i64 = 1_767_225_600_000;
        const GRANTED: i64 = ENQUEUED + 300_000;
        const SEEN: i64 = 1_800_000_000_000;
        let with = |enqueued: Value, granted: Option<Value>| {
            let mut e = entry(
                "h1",
                1,
                "boot-1",
                "Thu Jan  1 00:00:00 2026",
                "running",
                None,
            );
            e["enqueuedAt"] = enqueued;
            if let Some(granted) = granted {
                e["grantedAt"] = granted;
            }
            let parsed: LedgerEntry = serde_json::from_value(e).unwrap();
            let entry = foreign_entry(parsed, SEEN, SEEN);
            (entry.enqueued_at_ms, entry.granted_at_ms)
        };
        let iso = |ms: i64| match ms {
            ENQUEUED => json!("2026-01-01T00:00:00.000Z"),
            GRANTED => json!("2026-01-01T00:05:00.000Z"),
            _ => unreachable!(),
        };
        assert_eq!(
            with(iso(ENQUEUED), Some(iso(GRANTED))),
            (ENQUEUED, Some(GRANTED))
        );
        // No grantedAt (the verifier's fixture): unknown age.
        assert_eq!(with(iso(ENQUEUED), None), (ENQUEUED, None));
        assert_eq!(with(iso(ENQUEUED), Some(Value::Null)), (ENQUEUED, None));
        // An `lstart` string or a number where a time goes: unknown, the ledger still reads.
        assert_eq!(
            with(iso(ENQUEUED), Some(json!("Thu Jan  1 00:00:00 2026"))),
            (ENQUEUED, None)
        );
        assert_eq!(with(iso(ENQUEUED), Some(json!(GRANTED))), (ENQUEUED, None));
        // No usable enqueuedAt: the grant, else the first read.
        assert_eq!(
            with(json!("junk"), Some(iso(GRANTED))),
            (GRANTED, Some(GRANTED))
        );
        assert_eq!(with(Value::Null, None), (SEEN, None));
        assert_eq!(with(json!("1970-01-01T00:00:00.000Z"), None), (SEEN, None));
        // P6-L20: an impossible, a leap-second, a pre-2000 or a far-future time is unusable the
        // same way: the age is unknown, and `enqueued_at_ms` falls back.
        for bad in [
            "2026-02-31T00:00:00Z",
            "2026-01-01T00:00:60Z",
            "1999-12-31T00:00:00Z",
            "9999-01-01T00:00:00Z",
        ] {
            assert_eq!(
                with(iso(ENQUEUED), Some(json!(bad))),
                (ENQUEUED, None),
                "{bad}"
            );
            assert_eq!(
                with(json!(bad), Some(iso(GRANTED))),
                (GRANTED, Some(GRANTED)),
                "{bad}"
            );
            assert_eq!(with(json!(bad), Some(json!(bad))), (SEEN, None), "{bad}");
        }
    }

    /// The first read of an entry is kept across reads and forgotten once the entry is gone.
    #[test]
    fn first_seen_is_kept_while_the_entry_lives() {
        let ledger = |id: &str| {
            json!({"heavy": {"entries": [{
                "id": id, "ticket": 1, "kind": "deps", "command": "yarn deps",
                "path": "/work/app", "state": "running",
                "owner": {"pid": std::process::id(), "bootId": current_boot(),
                          "startTime": own_start_time()},
            }]}})
        };
        let (_dir, path) = write_ledger(ledger("h1"));
        let source = looky(path.clone());
        let first = source.running();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].granted_at_ms, None);
        let seen = first[0].enqueued_at_ms;
        assert!(seen > 0);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(source.running()[0].enqueued_at_ms, seen);
        // Gone, then back: a new first read.
        std::fs::write(&path, ledger("h2").to_string()).unwrap();
        assert_eq!(source.running()[0].id, "looky:h2");
        assert_eq!(
            source.first_seen.lock().unwrap().keys().collect::<Vec<_>>(),
            ["h2"]
        );
        std::fs::write(&path, ledger("h1").to_string()).unwrap();
        assert!(source.running()[0].enqueued_at_ms > seen);
    }

    #[test]
    fn waiting_entries_ignored() {
        assert!(running(fixture("waiting.json")).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn kernel_boottime_is_parsed() {
        assert_eq!(
            parse_kern_boottime("{ sec = 1762487665, usec = 123456 } Mon Nov  6 10:00:00 2026"),
            Some(1_762_487_665)
        );
        assert_eq!(parse_kern_boottime(""), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_btime_is_parsed() {
        assert_eq!(
            parse_proc_stat_btime("cpu  1 2 3\nbtime 1762487665\nprocesses 10\n"),
            Some(1_762_487_665)
        );
        assert_eq!(parse_proc_stat_btime("cpu 1 2 3"), None);
    }
}
