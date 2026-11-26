//! Whether git has init's files exactly as they are, for `init.commit` (P6 F-3), through git
//! plumbing only (P6-L20, T6b-1).
//!
//! A checkout's own git configuration can name commands: `core.fsmonitor`, diff drivers and
//! textconv, clean/smudge filters, a pager, hooks. `git status` runs some of them. So this
//! module never runs a porcelain command:
//! - `ls-tree HEAD` gives the committed blob of each path;
//! - `ls-files -s` gives the index's; a path absent from it is untracked (or ignored), and a
//!   conflict stage counts as uncommitted;
//! - `hash-object --no-filters` hashes the working file as bytes, with no filter.
//!
//! The working file, the index and `HEAD` agree, or the file is owed a commit. Every call
//! passes `-c core.fsmonitor=false`, `-c core.hooksPath=<nothing>`, `--no-pager` and
//! `--no-optional-locks`, with `GIT_TERMINAL_PROMPT=0`, `GIT_PAGER=cat`, `GIT_OPTIONAL_LOCKS=0`,
//! literal pathspecs, null stdin and no inherited repository or config overrides. Each gets
//! [`BOUND`]; a child still running then is killed and reaped. Any failure or timeout is "git
//! cannot say", and the caller keeps the step.
//!
//! **Residual:** `--no-filters` hashes the bytes on disk, so a file git stores normalized
//! (`core.autocrlf`, a `text`/`eol` attribute) and checked out with CRLF reads as changed, and
//! `init.commit` stays listed. That errs on the side of the step.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The most one git call may take.
pub(crate) const BOUND: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);

/// A hooks directory that holds no hook.
#[cfg(windows)]
const NO_HOOKS: &str = "NUL";
#[cfg(not(windows))]
const NO_HOOKS: &str = "/dev/null";

/// The caller's environment that would point git at another repository, index or config, or
/// add configuration to the command line's.
const CLEARED: [&str; 9] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXTERNAL_DIFF",
];

/// `Some(true)` when every one of `paths` (relative to `root`, a checkout's top level) is in
/// `HEAD`, in the index at stage 0 as a regular file with the same blob, and the same bytes on
/// disk; `Some(false)` when one is not; `None` when git cannot say.
pub(crate) fn committed_as_is(root: &Path, paths: &[String]) -> Option<bool> {
    if paths.is_empty() {
        return Some(true);
    }
    let dir = dir_arg(root);
    let with_paths = |head: &[&str]| -> Vec<OsString> {
        head.iter()
            .map(OsString::from)
            .chain(std::iter::once(OsString::from("--")))
            .chain(paths.iter().map(OsString::from))
            .collect()
    };
    let index = parse_entries(&git(&dir, &with_paths(&["ls-files", "-s", "-z"]))?, 3)?;
    let head = parse_entries(&git(&dir, &with_paths(&["ls-tree", "-z", "HEAD"]))?, 3)?;
    for path in paths {
        let in_index: Vec<&Entry> = index.iter().filter(|e| e.path == *path).collect();
        let [indexed] = in_index[..] else {
            // Untracked or ignored (absent), or a conflict (several stages).
            return Some(false);
        };
        let regular = matches!(indexed.fields[0].as_str(), "100644" | "100755");
        if !regular || indexed.fields[2] != "0" {
            return Some(false);
        }
        // `ls-tree`'s fields: mode, type, object.
        let committed = head
            .iter()
            .any(|e| e.path == *path && e.fields[1] == "blob" && e.fields[2] == indexed.fields[1]);
        if !committed {
            return Some(false);
        }
    }
    let hashed = git(&dir, &with_paths(&["hash-object", "--no-filters"]))?;
    let hashed = String::from_utf8(hashed).ok()?;
    let hashes: Vec<&str> = hashed.lines().collect();
    if hashes.len() != paths.len() {
        return None;
    }
    for (path, hash) in paths.iter().zip(hashes) {
        let indexed = index.iter().find(|e| e.path == *path)?;
        if indexed.fields[1] != hash {
            return Some(false);
        }
    }
    Some(true)
}

/// Git for Windows does not take a verbatim (`\\?\`) path; elsewhere the path stays as it is.
fn dir_arg(root: &Path) -> OsString {
    #[cfg(windows)]
    {
        OsString::from(crate::project::display_path(root))
    }
    #[cfg(not(windows))]
    {
        root.as_os_str().to_owned()
    }
}

/// One `-z` record: `<fields separated by spaces>\t<path>`.
struct Entry {
    fields: Vec<String>,
    path: String,
}

/// `-z` records with `fields` space-separated fields before the tab; `None` on anything else.
fn parse_entries(out: &[u8], fields: usize) -> Option<Vec<Entry>> {
    let mut entries = Vec::new();
    for record in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let record = std::str::from_utf8(record).ok()?;
        let (head, path) = record.split_once('\t')?;
        let head: Vec<String> = head.split(' ').map(str::to_owned).collect();
        if head.len() != fields {
            return None;
        }
        entries.push(Entry {
            fields: head,
            path: path.to_owned(),
        });
    }
    Some(entries)
}

/// One plumbing call in `dir`, hardened as the module says; its stdout on success.
fn git(dir: &OsStr, args: &[OsString]) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    for var in CLEARED {
        command.env_remove(var);
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.fsmonitor=false", "-c"])
        .arg(format!("core.hooksPath={NO_HOOKS}"))
        .args(["--no-pager", "--no-optional-locks"])
        .args(args);
    bounded_output(command, BOUND)
}

/// Runs `command` with null stdin and stderr and its stdout read; `None` when it cannot start,
/// fails, or is still running after `bound` (it is then killed and reaped).
pub(crate) fn bounded_output(mut command: Command, bound: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + bound;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = tx.send(stdout.read_to_end(&mut out).map(|_| out));
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // The pipe closes with the child; the deadline still bounds a descendant holding it.
    let out = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?
        .ok()?;
    status.success().then_some(out)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A child still running at the bound is killed and reaped, and the answer is `None`.
    #[test]
    fn a_hanging_call_is_killed_at_the_bound() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = Command::new("sh");
        command.args(["-c", "echo $$ > \"$1\"; exec sleep 30", "sh"]);
        command.arg(&pid_file);
        let started = Instant::now();
        assert_eq!(bounded_output(command, Duration::from_millis(300)), None);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: signal 0 only probes; the pid was this test's child, reaped above.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "the child {pid} still runs");
    }

    #[test]
    fn output_and_failure() {
        let mut ok = Command::new("sh");
        ok.args(["-c", "printf 'a\\0b'"]);
        assert_eq!(bounded_output(ok, BOUND), Some(b"a\0b".to_vec()));
        let mut failed = Command::new("sh");
        failed.args(["-c", "echo out; exit 3"]);
        assert_eq!(bounded_output(failed, BOUND), None);
        assert_eq!(
            bounded_output(Command::new("/nonexistent/hostler-test-git"), BOUND),
            None
        );
    }

    #[test]
    fn records_parse_or_are_refused() {
        let index = parse_entries(
            b"100644 0123abcd 0\thostler.toml\x00100644 4567ef01 0\tdocs/AGENTS.md\x00",
            3,
        )
        .unwrap();
        assert_eq!(index.len(), 2);
        assert_eq!(index[1].path, "docs/AGENTS.md");
        assert_eq!(index[1].fields, ["100644", "4567ef01", "0"]);
        assert!(parse_entries(b"", 3).unwrap().is_empty());
        assert!(parse_entries(b"100644 0123abcd\thostler.toml\0", 3).is_none());
        assert!(parse_entries(b"no tab\0", 3).is_none());
    }
}
