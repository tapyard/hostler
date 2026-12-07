//! Running a script on a machine (P7): over `ssh` in batch mode, or on this machine for
//! `host = "local"`. Bounded in time and output; whatever was read before a timeout is kept (a
//! power command's marker arrives before the connection dies).

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::config::Host;
use crate::contract::machines::MachineOs;

/// Output kept per stream.
const MAX_OUTPUT: usize = 1 << 20;

/// `ssh`'s options: never prompt, give up on a dead route or a silent peer.
pub const SSH_OPTIONS: &[&str] = &[
    "-T",
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=5",
    "-o",
    "ServerAliveCountMax=3",
    "-o",
    "LogLevel=ERROR",
];

/// `ssh`'s connection sharing: the first read of a host leaves a master connection behind, and
/// the next reads use it instead of logging in again (a machine read every minute is 1 440
/// logins a day in its sshd log otherwise). The default shares nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Control(Vec<String>);

impl Control {
    /// Sockets in `dir`, which must exist (`paths::ensure_ssh_control_dir`). The master stays up
    /// `interval_s + 60` s (at least 120) after its last use: a machine read every interval
    /// keeps it, and one that is no longer read lets it go. A master already running keeps the
    /// time it started with; a changed interval takes effect when it expires.
    pub fn new(dir: &Path, interval_s: u32) -> Control {
        // ssh expands `%` and `${…}` in the path and splits the option's text on quotes and
        // backslashes: a folder with those goes without sharing rather than failing the read.
        let plain = |c: char| !c.is_control() && !matches!(c, '"' | '\\' | '%' | '$');
        let Some(dir) = dir.to_str().filter(|d| d.chars().all(plain)) else {
            return Control::default();
        };
        let persist = interval_s.saturating_add(60).max(120);
        Control(vec![
            "-o".into(),
            "ControlMaster=auto".into(),
            "-o".into(),
            // Quoted: the folder may hold a space. `%C` is a hash of the connection.
            format!("ControlPath=\"{dir}/%C\""),
            "-o".into(),
            format!("ControlPersist={persist}"),
        ])
    }
}

#[derive(Clone, Debug, Default)]
pub struct RunOutput {
    /// `None` when it was killed (timeout) or ended by a signal.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl RunOutput {
    /// The last lines of stderr, for a message.
    pub fn stderr_tail(&self) -> String {
        let lines: Vec<&str> = self
            .stderr
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let tail = lines[lines.len().saturating_sub(3)..].join(" / ");
        tail.chars().filter(|c| !c.is_control()).take(400).collect()
    }
}

/// The `ssh` program: `HOSTLER_TEST_SSH` in debug builds (tests), else `ssh` from `PATH`.
pub fn ssh_program() -> String {
    #[cfg(debug_assertions)]
    if let Some(fake) = std::env::var_os("HOSTLER_TEST_SSH") {
        return fake.to_string_lossy().into_owned();
    }
    "ssh".into()
}

/// Runs `script` on the machine: `sh -s` with the script on stdin (Linux, macOS), or
/// PowerShell with `-EncodedCommand` (Windows).
pub async fn run_script(
    host: &Host,
    os: MachineOs,
    script: &str,
    timeout: Duration,
    control: &Control,
) -> std::io::Result<RunOutput> {
    let (remote, stdin) = match os {
        MachineOs::Windows => (
            vec![
                "powershell".to_owned(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-EncodedCommand".into(),
                encoded_command(script),
            ],
            None,
        ),
        MachineOs::Linux | MachineOs::Macos => {
            (vec!["sh".to_owned(), "-s".into()], Some(script.to_owned()))
        }
    };
    let command = match host {
        Host::Local => {
            let mut c = Command::new(&remote[0]);
            c.args(&remote[1..]);
            c
        }
        Host::Ssh(destination) => ssh_command(destination, &remote.join(" "), control),
    };
    run(command, stdin, timeout).await
}

/// Runs one command line on an ssh destination, through its login shell.
pub async fn run_remote(
    destination: &str,
    command_line: &str,
    timeout: Duration,
    control: &Control,
) -> std::io::Result<RunOutput> {
    run(
        ssh_command(destination, command_line, control),
        None,
        timeout,
    )
    .await
}

/// Runs one command line here, through `sh -c` (PowerShell on Windows).
pub async fn run_here(command_line: &str, timeout: Duration) -> std::io::Result<RunOutput> {
    let command = if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-EncodedCommand"])
            .arg(encoded_command(command_line));
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command_line);
        c
    };
    run(command, None, timeout).await
}

fn ssh_command(destination: &str, remote: &str, control: &Control) -> Command {
    let mut c = Command::new(ssh_program());
    // `--` ends ssh's options: a destination never reads as one (the config also refuses a
    // leading '-').
    c.args(SSH_OPTIONS)
        .args(&control.0)
        .arg("--")
        .arg(destination)
        .arg(remote);
    c
}

async fn run(
    mut command: Command,
    stdin: Option<String>,
    timeout: Duration,
) -> std::io::Result<RunOutput> {
    command
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: the service has no console to share.
        command.creation_flags(0x0800_0000);
    }
    // Its own process group: a timeout kills what it started too (a hung `df`, a `sleep`).
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    #[cfg(unix)]
    let group = child.id();
    let out_buf = Buffer::default();
    let err_buf = Buffer::default();
    let out = child
        .stdout
        .take()
        .map(|s| tokio::spawn(read_bounded(s, out_buf.clone())));
    let err = child
        .stderr
        .take()
        .map(|s| tokio::spawn(read_bounded(s, err_buf.clone())));
    // A peer that never reads (a dead host) must not block the timeout below.
    let write = match (stdin, child.stdin.take()) {
        (Some(text), Some(mut pipe)) => Some(tokio::spawn(async move {
            let _ = pipe.write_all(text.as_bytes()).await;
            let _ = pipe.shutdown().await;
        })),
        _ => None,
    };
    let (code, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => (status?.code(), false),
        Err(_) => {
            #[cfg(unix)]
            if let Some(pid) = group.and_then(|p| libc::pid_t::try_from(p).ok()) {
                // SAFETY: a plain syscall; the group is the child's, not yet reaped.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            let _ = child.kill().await;
            (None, true)
        }
    };
    // The pipes close with the process; a grandchild holding one open is not waited for
    // beyond a moment: what was read so far is the output.
    for mut task in [out, err, write].into_iter().flatten() {
        if tokio::time::timeout(Duration::from_secs(2), &mut task)
            .await
            .is_err()
        {
            task.abort();
        }
    }
    Ok(RunOutput {
        code,
        stdout: out_buf.text(),
        stderr: err_buf.text(),
        timed_out,
    })
}

#[derive(Clone, Default)]
struct Buffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl Buffer {
    fn text(&self) -> String {
        let bytes = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(mut r: R, into: Buffer) {
    let mut chunk = [0u8; 8192];
    loop {
        match r.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let mut buf = into
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if buf.len() < MAX_OUTPUT {
                    let room = MAX_OUTPUT - buf.len();
                    buf.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
    }
}

/// PowerShell's `-EncodedCommand`: base64 of UTF-16LE.
pub fn encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&bytes)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected);
        }
        // `dir` in UTF-16LE, as PowerShell's help shows it.
        assert_eq!(encoded_command("dir"), "ZABpAHIA");
    }

    #[test]
    fn control_options_share_a_connection_for_one_interval_and_a_minute() {
        let control = |dir: &str, interval| Control::new(Path::new(dir), interval).0.join(" ");
        assert_eq!(
            control("/home/me/.hostler/ssh", 60),
            "-o ControlMaster=auto -o ControlPath=\"/home/me/.hostler/ssh/%C\" -o ControlPersist=120"
        );
        // The shortest interval still keeps two minutes; the longest, its interval and a minute.
        assert!(control("/s", 15).ends_with("ControlPersist=120"));
        assert!(control("/s", 300).ends_with("ControlPersist=360"));
        assert!(control("/s", 3600).ends_with("ControlPersist=3660"));
        // A space is quoted; characters ssh would expand or split on share nothing.
        assert!(control("/Users/a b/ssh", 60).contains("ControlPath=\"/Users/a b/ssh/%C\""));
        for bad in ["/a%b", "/a$HOME", "/a\"b", "/a\\b", "/a\nb"] {
            assert_eq!(
                Control::new(Path::new(bad), 60),
                Control::default(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_options_come_before_the_destination() {
        let control = Control::new(Path::new("/s"), 60);
        let command = ssh_command("host", "true", &control);
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let at = |needle: &str| args.iter().position(|a| a == needle).unwrap();
        assert!(at("ControlMaster=auto") < at("--"));
        assert_eq!(&args[at("--") + 1..], ["host", "true"]);
        // Nothing shared: exactly the options of every read.
        let plain = ssh_command("host", "true", &Control::default());
        assert!(
            !plain
                .as_std()
                .get_args()
                .any(|a| a.to_string_lossy().contains("Control"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_script_runs_and_times_out() {
        let out = run_script(
            &Host::Local,
            MachineOs::Linux,
            "echo one; echo two >&2; exit 3",
            Duration::from_secs(10),
            &Control::default(),
        )
        .await
        .unwrap();
        assert_eq!(out.code, Some(3));
        assert_eq!(out.stdout, "one\n");
        assert_eq!(out.stderr_tail(), "two");
        let out = run_script(
            &Host::Local,
            MachineOs::Linux,
            "echo marker; sleep 30",
            Duration::from_millis(500),
            &Control::default(),
        )
        .await
        .unwrap();
        assert!(out.timed_out);
        assert_eq!(out.code, None);
        assert_eq!(out.stdout, "marker\n");

        // What the script started dies with it.
        let out = run_script(
            &Host::Local,
            MachineOs::Linux,
            "sleep 30 & echo $!; wait",
            Duration::from_millis(500),
            &Control::default(),
        )
        .await
        .unwrap();
        assert!(out.timed_out);
        let pid: libc::pid_t = out.stdout.trim().parse().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks that the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(std::time::Instant::now() < deadline, "sleep {pid} lives on");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}
