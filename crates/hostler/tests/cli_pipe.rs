//! The quiet exit into a closed pipe (P6 Task 2). Every CLI-owned write goes through
//! `cli/output.rs`'s fallible writer, so a command whose stdout (or stderr) is a pipe with no
//! reader must keep the exit code it would have had, print no panic, and change no action: a
//! heavy run still runs, a claim is still released, a real error still exits with its code.
//!
//! Each case runs the real binary with the stream's read end **already closed** (`closed_pipe`),
//! and the same command with an open pipe first, whose exit code it must keep. Unix only: the
//! writer's Windows branch is the unit test of its two raw codes in `cli/output.rs`.

#![cfg(unix)]

mod common;
#[path = "common/fake_tools.rs"]
mod fake_tools;

use std::io::Read;
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

use common::{Home, stderr, stdout};
use fake_tools::FakeTools;
use hostler::contract::heavy::QueueSnapshot;
use hostler::contract::wire::Request;
use serde_json::json;

/// Which of the two streams the caller closes before the command writes to it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Closed {
    /// The baseline: both streams open, as in every other test.
    None,
    Stdout,
    Stderr,
    Both,
}

impl Closed {
    fn stdout(self) -> bool {
        matches!(self, Closed::Stdout | Closed::Both)
    }

    fn stderr(self) -> bool {
        matches!(self, Closed::Stderr | Closed::Both)
    }
}

/// A scratch home with its service (the fake device tools), an approved project and one stored
/// secret, so every text and `--json` family has real output to write.
struct Lab {
    /// Declared before `tools`: the home drops first, so its service stops before the fake
    /// tools' call check runs.
    home: Home,
    /// Held for its `Drop`: it checks on the way out that the service only called the fake
    /// device tools (never a real adb, xcrun or ideviceinfo), and it must outlive the service.
    _tools: FakeTools,
    repo: PathBuf,
    /// A checkout that is not approved: `doctor` reports that as a problem (exit 1).
    unapproved: PathBuf,
}

impl Lab {
    fn new() -> Lab {
        let home = Home::new();
        let tools = FakeTools::new();
        // One unregistered physical phone: `devices list` always shows it, so the text family
        // has a line to lose on the closed pipe.
        tools.script(json!([
            {"tool": "adb", "args_prefix": ["version"],
             "stdout": "Android Debug Bridge version 1.0.41\nVersion 35.0.2\n"},
            {"tool": "adb", "args_prefix": ["start-server"]},
            {"tool": "adb", "args_prefix": ["devices", "-l"],
             "stdout": "List of devices attached\nSERIAL0001             device usb:1-1 \
                        product:p model:Pixel_9 device:d transport_id:1\n\n"},
            {"tool": "adb", "args_prefix": ["-s", "SERIAL0001", "shell"],
             "stdout": "SERIAL0001\nPixel 9\n15\n35\n\n\n\n"},
            {"tool": "emulator", "args_prefix": ["list-avds"], "stdout": ""},
        ]));
        let mut start = home.hostler();
        start
            .envs(tools.env())
            .env("HOSTLER_TEST_DEVICES_POLL_MS", "200");
        let started = start.args(["service", "start"]).output().unwrap();
        assert!(
            started.status.success(),
            "service start: {}",
            stderr(&started)
        );
        until("the fake phone to be seen", || {
            let snapshot: hostler::contract::devices::DevicesSnapshot = serde_json::from_value(
                home.call(Request::DevicesList {
                    all: true,
                    workspace_id: None,
                })
                .unwrap(),
            )
            .unwrap();
            !snapshot.devices.is_empty()
        });

        // A marker, never a value: the password and the stored secret are generated here and
        // appear in no note or report.
        let marker = format!("hostler-p6-marker-{}", uuid::Uuid::new_v4().simple());
        home.unlock_new(&marker);
        let repo = home.make_repo("app");
        home.approve(&repo);
        home.set(&repo, "API_KEY", &marker);
        let unapproved = home.make_repo("unapproved");
        Lab {
            home,
            _tools: tools,
            repo,
            unapproved,
        }
    }

    /// The commands of the plan's text families, with the working directory each needs.
    fn text_family(&self) -> Vec<(&'static str, Option<PathBuf>, Vec<&'static str>)> {
        vec![
            ("guide sandbox", None, vec!["guide", "sandbox"]),
            ("status", None, vec!["status"]),
            ("devices list", None, vec!["devices", "list"]),
            ("queue history", None, vec!["queue", "history"]),
            ("init", Some(self.repo.clone()), vec!["init"]),
            ("doctor", Some(self.unapproved.clone()), vec!["doctor"]),
            (
                "secret list",
                Some(self.repo.clone()),
                vec!["secret", "list"],
            ),
            ("project", Some(self.repo.clone()), vec!["project"]),
        ]
    }
}

/// A write end of a pipe whose read end is already closed: the command's first write gets
/// `EPIPE` (`ERROR_BROKEN_PIPE` on Windows), exactly as after `… | head -2` exited.
#[cfg(unix)]
fn closed_pipe() -> Stdio {
    let mut fds = [0i32; 2];
    // SAFETY: `pipe` fills both descriptors of a fresh pipe.
    let made = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(made, 0, "pipe: {}", std::io::Error::last_os_error());
    // SAFETY: the read end is ours, and is closed exactly once, before the command starts.
    unsafe { libc::close(fds[0]) };
    // SAFETY: the write end is a fresh descriptor, owned by the File and handed to the child.
    Stdio::from(unsafe { std::fs::File::from_raw_fd(fds[1]) })
}

/// The binary with `close`'s streams connected to a pipe with no reader, and the others piped.
fn run(home: &Home, closed: Closed, cwd: Option<&Path>, args: &[&str]) -> Output {
    let (stdout, stderr) = (
        if closed.stdout() {
            closed_pipe()
        } else {
            Stdio::piped()
        },
        if closed.stderr() {
            closed_pipe()
        } else {
            Stdio::piped()
        },
    );
    run_with(home, cwd, args, stdout, stderr)
}

/// The binary with exactly these stdio settings.
fn run_with(
    home: &Home,
    cwd: Option<&Path>,
    args: &[&str],
    stdout: Stdio,
    stderr: Stdio,
) -> Output {
    let mut command = home.hostler();
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let child = command.spawn().expect("the hostler binary starts");
    child.wait_with_output().expect("hostler exits")
}

/// Reads `total` bytes from a pipe's read end, a few kilobytes at a time with a pause between
/// reads: a slow reader is what makes the writer wait (`poll`) instead of getting room at once.
/// `poll` carries a 100 ms timeout, so a stuck child fails the test instead of hanging it.
#[cfg(unix)]
fn drain_slowly(fd: std::os::fd::RawFd, total: usize) -> Vec<u8> {
    let mut got = Vec::with_capacity(total);
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(20);
    while got.len() < total {
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one initialised `pollfd`; the timeout is 100 ms.
        let ready = unsafe { libc::poll(&mut poll, 1, 100) };
        if ready == 0 {
            assert!(
                Instant::now() < deadline,
                "the reader timed out after {} bytes",
                got.len()
            );
            continue;
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("polling the pipe: {error}");
        }
        // SAFETY: `chunk` is writable for its length; the descriptor is this test's pipe.
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n == 0 {
            break;
        }
        if n < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            panic!("reading the pipe: {error}");
        }
        got.extend_from_slice(&chunk[..n as usize]);
        std::thread::sleep(Duration::from_millis(1));
    }
    got
}

/// A regular file opened read-only, as a stream the child cannot write: the first write fails
/// with `EBADF` (not a broken pipe), so the writer's other-error rule must report it on the
/// stream that is still open.
#[cfg(unix)]
fn read_only_file(dir: &Path) -> Stdio {
    let path = dir.join("read-only.log");
    std::fs::write(&path, b"").expect("the file is made");
    Stdio::from(std::fs::File::open(&path).expect("a read-only handle opens"))
}

fn code(out: &Output) -> i32 {
    out.status.code().expect("the CLI exits with a code")
}

/// No panic ever reached the open stream; a closed stdout stays silent on an open stderr.
fn assert_no_panic(out: &Output, what: &str) {
    let open = format!("{} {}\n{}", stdout(out), stderr(out), "");
    assert!(
        !open.contains("panicked"),
        "{what}: a panic reached the caller:\n{open}"
    );
    assert!(
        !open.contains("failed printing to std"),
        "{what}: a print macro failed on the closed stream:\n{open}"
    );
}

/// Waits for `done`, at most 20 s (the suite's load must not turn a wait into a flake).
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn queue(lab: &Lab) -> QueueSnapshot {
    serde_json::from_value(lab.home.call(Request::QueueSnapshot).unwrap()).unwrap()
}

#[test]
fn text_families_keep_their_exit_codes_and_write_nothing_into_the_void() {
    let lab = Lab::new();
    for (name, cwd, args) in lab.text_family() {
        let open = run(&lab.home, Closed::None, cwd.as_deref(), &args);
        // The family really writes on stdout: a closed pipe must have something to swallow.
        assert!(
            !stdout(&open).is_empty(),
            "{name}: the baseline wrote nothing on stdout"
        );
        let closed = run(&lab.home, Closed::Stdout, cwd.as_deref(), &args);
        assert_eq!(
            code(&closed),
            code(&open),
            "{name}: the closed stdout changed the exit code; stderr: {}",
            stderr(&closed)
        );
        assert_no_panic(&closed, name);
        // The closed stream is silent: a broken pipe says nothing at all.
        assert!(
            !stderr(&closed).contains("Broken pipe"),
            "{name}: the quiet exit printed the pipe error:\n{}",
            stderr(&closed)
        );

        let closed = run(&lab.home, Closed::Stderr, cwd.as_deref(), &args);
        assert_eq!(
            code(&closed),
            code(&open),
            "{name}: the closed stderr changed the exit code"
        );
        assert_no_panic(&closed, name);
    }

    // The two codes the plan names: a guide prints and exits 0; doctor reports its problem and
    // keeps exit 1.
    let sandbox = run(&lab.home, Closed::Stdout, None, &["guide", "sandbox"]);
    assert_eq!(code(&sandbox), 0);
    let doctor = run(
        &lab.home,
        Closed::Stdout,
        Some(&lab.unapproved),
        &["doctor"],
    );
    assert_eq!(code(&doctor), 1, "{}", stderr(&doctor));
}

#[test]
fn json_envelopes_keep_their_exit_codes_with_a_closed_pipe() {
    let lab = Lab::new();
    let cases: Vec<(&str, Option<&Path>, Vec<&str>)> = vec![
        ("status --json", None, vec!["status", "--json"]),
        (
            "queue history --json",
            None,
            vec!["queue", "history", "--json"],
        ),
        (
            "doctor --json",
            Some(&lab.unapproved),
            vec!["doctor", "--json"],
        ),
    ];
    for (name, cwd, args) in cases {
        let open = run(&lab.home, Closed::None, cwd, &args);
        let closed = run(&lab.home, Closed::Stdout, cwd, &args);
        assert_eq!(
            code(&closed),
            code(&open),
            "{name}: the closed stdout changed the exit code; stderr: {}",
            stderr(&closed)
        );
        assert_no_panic(&closed, name);
    }
}

#[test]
fn a_real_error_keeps_its_code_with_stdout_and_with_both_streams_closed() {
    let lab = Lab::new();
    let open = run(
        &lab.home,
        Closed::None,
        Some(&lab.repo),
        &["release", "no-such-id"],
    );
    let expected = code(&open);
    assert_ne!(expected, 0, "an unknown claim id must fail");

    let closed = run(
        &lab.home,
        Closed::Stdout,
        Some(&lab.repo),
        &["release", "no-such-id"],
    );
    assert_eq!(code(&closed), expected, "stderr: {}", stderr(&closed));
    assert_no_panic(&closed, "release into a closed stdout");

    let closed = run(
        &lab.home,
        Closed::Both,
        Some(&lab.repo),
        &["release", "no-such-id"],
    );
    assert_eq!(code(&closed), expected);
    assert_no_panic(&closed, "release into two closed streams");
}

/// The waiting lines of a heavy request go to stderr. With stderr closed they are dropped, the
/// command still runs when the slot is granted, exits with its own code, and the slot is
/// released; a second run of the same scenario with stderr open is the control that those lines
/// exist.
#[test]
fn heavy_wait_lines_are_dropped_on_a_closed_stderr_and_the_slot_is_freed() {
    let lab = Lab::new();
    let wait_behind_a_holder = |closed: Closed| {
        let mut holder = lab
            .home
            .hostler()
            .args(["run", "--heavy", "--", "sleep", "2"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the holding run starts");
        until("the holding run to hold the slot", || {
            !queue(&lab).running.is_empty()
        });
        let started = Instant::now();
        let out = run(
            &lab.home,
            closed,
            Some(&lab.repo),
            &["run", "--heavy", "--", "true"],
        );
        let waited = started.elapsed();
        let _ = holder.wait();
        until("the queue to empty", || {
            let snapshot = queue(&lab);
            snapshot.running.is_empty() && snapshot.waiting.is_empty()
        });
        (out, waited)
    };

    // The control: the same wait with stderr open prints the waiting lines.
    let (open, _) = wait_behind_a_holder(Closed::None);
    assert_eq!(code(&open), 0, "{}", stderr(&open));
    assert!(
        stderr(&open).contains("Heavy queue"),
        "the control run printed no waiting line:\n{}",
        stderr(&open)
    );

    // The closed stderr drops them: no panic, the command runs when granted, slot released.
    let (closed, waited) = wait_behind_a_holder(Closed::Stderr);
    assert_eq!(code(&closed), 0, "stdout: {}", stdout(&closed));
    assert_no_panic(&closed, "run into a closed stderr");
    assert!(
        waited >= Duration::from_secs(1),
        "the closed-stderr run did not wait for the slot ({waited:?})"
    );
    assert!(stdout(&closed).is_empty(), "{}", stdout(&closed));
}

/// R1: a caller that made stdout non-blocking and whose reader drains slowly still gets the
/// whole output. The pipe is full before the child starts, so its first write must wait
/// (`poll`) instead of treating `EAGAIN` as a closed stream and dropping the rest.
#[test]
fn a_non_blocking_stdout_receives_the_whole_guide() {
    let home = Home::new();
    let topic = "sandbox";
    let expected = hostler::guide::topic(topic)
        .expect("the topic exists")
        .as_bytes()
        .to_vec();

    let mut fds = [0i32; 2];
    // SAFETY: `pipe` fills both descriptors of a fresh pipe.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: the write end is ours; its access flags are read and set once.
    let flags = unsafe { libc::fcntl(fds[1], libc::F_GETFL) };
    assert_eq!(
        unsafe { libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK) },
        0
    );
    // Fill the pipe before the command starts: every byte the child writes has to wait.
    let mut filled = 0usize;
    loop {
        let marker = [b'#'; 4096];
        // SAFETY: `marker` is readable for its length; the descriptor is this test's pipe.
        let n = unsafe { libc::write(fds[1], marker.as_ptr().cast(), marker.len()) };
        if n > 0 {
            filled += n as usize;
            continue;
        }
        let error = std::io::Error::last_os_error();
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::WouldBlock,
            "filling the pipe: {error}"
        );
        break;
    }
    assert!(filled > 0, "no room in the pipe at all");

    let mut command = home.hostler();
    command
        .args(["guide", topic])
        .stdin(Stdio::null())
        // SAFETY: a fresh descriptor, owned by the File and handed to the child.
        .stdout(Stdio::from(unsafe { std::fs::File::from_raw_fd(fds[1]) }))
        .stderr(Stdio::piped());
    let child = command.spawn().expect("the hostler binary starts");
    // The `Command` keeps its own copy of the write end; dropped here, so the pipe ends when the
    // child's copy is gone and a truncating writer fails the length check instead of timing out.
    drop(command);

    // Nothing is drained for a moment: the command's first write must find the pipe full. The
    // writer that waits stays blocked in `poll`; a writer that treats `EAGAIN` as a closed
    // stream has already dropped its output and exited by now.
    std::thread::sleep(Duration::from_secs(2));
    // The marker comes first (this test wrote it), then the guide: skip the marker.
    let got = drain_slowly(fds[0], filled + expected.len());
    // SAFETY: this test's copy of the read end is closed once.
    assert_eq!(unsafe { libc::close(fds[0]) }, 0);
    let out = child.wait_with_output().expect("hostler exits");

    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert_no_panic(&out, "guide into a full non-blocking pipe");
    assert_eq!(
        got.len(),
        filled + expected.len(),
        "the output was truncated at {} of {} bytes",
        got.len(),
        filled + expected.len()
    );
    assert_eq!(
        &got[filled..],
        &expected[..],
        "the guide text is not byte-identical"
    );
}

/// clap's own parse and help output goes through the one writer too (T2-1, P6-L7): rendered by
/// us instead of written by `clap::Error::print`, so a failed write is closed and reported on the
/// other stream like every other CLI write, and the exit code stays clap's.
#[test]
fn clap_output_goes_through_the_writer_and_reports_a_failed_write() {
    let home = Home::new();

    // An unknown subcommand: clap's usage error belongs on stderr, which is a read-only file
    // here. The write fails with `EBADF`, and the report lands on the open stdout.
    let out = run_with(
        &home,
        None,
        &["does-not-exist"],
        Stdio::piped(),
        read_only_file(home.dir.path()),
    );
    assert_eq!(code(&out), 2, "stdout: {}", stdout(&out));
    assert!(
        stdout(&out).contains("hostler: cannot write to stderr: "),
        "no report on the open stream; stdout: {:?}, stderr: {:?}",
        stdout(&out),
        stderr(&out)
    );
    assert!(!stdout(&out).contains("panicked"), "{}", stdout(&out));

    // `--help` belongs on stdout, which is the read-only file here: the report lands on stderr,
    // and the exit code stays 0.
    let out = run_with(
        &home,
        None,
        &["--help"],
        read_only_file(home.dir.path()),
        Stdio::piped(),
    );
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(
        stderr(&out).contains("hostler: cannot write to stdout: "),
        "no report on the open stream; stderr: {:?}, stdout: {:?}",
        stderr(&out),
        stdout(&out)
    );
    assert!(!stderr(&out).contains("panicked"), "{}", stderr(&out));

    // The ordinary paths still print the same text: a usage error on stderr, help on stdout.
    let out = run_with(
        &home,
        None,
        &["does-not-exist"],
        Stdio::piped(),
        Stdio::piped(),
    );
    assert_eq!(code(&out), 2);
    assert!(
        stderr(&out).contains("unrecognized subcommand 'does-not-exist'"),
        "{}",
        stderr(&out)
    );
    assert!(stdout(&out).is_empty(), "{}", stdout(&out));

    let out = run_with(&home, None, &["--help"], Stdio::piped(), Stdio::piped());
    assert_eq!(code(&out), 0);
    assert!(stdout(&out).contains("Usage: hostler"), "{}", stdout(&out));
    assert!(
        !stdout(&out).contains('\u{1b}'),
        "help into a pipe must stay plain"
    );
    assert!(stderr(&out).is_empty(), "{}", stderr(&out));
}

/// `hostler run`'s passthrough: the command's own stdout is the closed pipe, so the *command*
/// dies of SIGPIPE and the wrapper passes `128+13` through. The wrapper writes nothing to stdout
/// here, so 0.0.5 already exited 141 with no panic (recorded before the move); the move keeps
/// that code and frees the slot. A panic or a kept slot would have stopped this task for a Lead
/// ruling.
#[test]
fn run_passthrough_keeps_the_commands_own_status_with_a_closed_stdout() {
    let lab = Lab::new();
    let closed = run(
        &lab.home,
        Closed::Stdout,
        Some(&lab.repo),
        &["run", "--heavy", "--", "sh", "-c", "echo x"],
    );
    assert_eq!(
        code(&closed),
        141,
        "the command's own status changed; stderr: {}",
        stderr(&closed)
    );
    assert_no_panic(&closed, "run -c echo into a closed stdout");

    // The slot is free again: an open-stdout run goes straight through.
    let open = run(
        &lab.home,
        Closed::None,
        Some(&lab.repo),
        &["run", "--heavy", "--", "sh", "-c", "echo x"],
    );
    assert_eq!(code(&open), 0, "{}", stderr(&open));
    assert_eq!(stdout(&open), "x\n");
    let snapshot = queue(&lab);
    assert!(snapshot.running.is_empty() && snapshot.waiting.is_empty());
}

/// `hostler guide <topic> | head -c 10`: every topic, a reader that stops after ten bytes.
#[test]
fn every_guide_topic_survives_a_reader_that_stops_after_ten_bytes() {
    let home = Home::new();
    let topics = hostler::guide::topic_names();
    assert!(!topics.is_empty(), "the guide has no topic");
    for topic in topics {
        let mut child = home
            .hostler()
            .args(["guide", topic])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the hostler binary starts");
        let mut out = child.stdout.take().expect("a piped stdout");
        let mut head = [0u8; 10];
        let mut got = 0;
        while got < head.len() {
            match out.read(&mut head[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) => panic!("reading guide {topic}: {e}"),
            }
        }
        assert_eq!(got, head.len(), "guide {topic} wrote fewer than 10 bytes");
        // `head` exits: the reader of the child's stdout is gone mid-write.
        drop(out);
        let finished = child.wait_with_output().expect("hostler exits");
        assert_eq!(code(&finished), 0, "guide {topic}: {}", stderr(&finished));
        assert_no_panic(&finished, &format!("guide {topic} into head -c 10"));
    }
}
