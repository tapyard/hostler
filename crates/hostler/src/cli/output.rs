//! What every command that talks to the service shares: one call, printing errors (P1 style),
//! the `--json` envelope, and the one fallible writer every CLI-owned write goes through.
//!
//! # The quiet exit into a closed pipe (P6 Task 2)
//!
//! A command's output may be a pipe whose reader is gone (`hostler guide … | head -2`): the next
//! `println!` panics with `failed printing to stdout: Broken pipe` and the process exits 101. So
//! no print macro is used in the CLI: `outln!`, `out!`, `errln!` and `err!` write through
//! `write_stream` instead, and `out_json` is the `--json` envelope's one write.
//!
//! The rules are the same for both streams:
//!
//! - a broken pipe (Unix `EPIPE`; on Windows the raw codes `ERROR_BROKEN_PIPE` 109 and
//!   `ERROR_NO_DATA` 232) closes that stream for the rest of the process, and later writes to it
//!   are dropped without a word;
//! - any other write error closes that stream too, and is reported once on the other stream when
//!   that one is open (`hostler: cannot write to stdout: <kind>`);
//! - **the process keeps running and exits with the code it would have had**: a closed output
//!   changes no action, no claim and no exit code. `SIGPIPE` stays ignored, because the client
//!   also writes to the service's socket.
//!
//! The masking pumps of `hostler run` (`cli/secret_run.rs`, `cli/spawn/**`) do not go through
//! the writer: they pass a command's bytes through unchanged and already end quietly when their
//! own write fails (the pump test records that). They do take this module's per-stream lock
//! (`lock_stream`), so a status line and pumped bytes never interleave (R4). The prompt
//! machinery of `cli/tty.rs` writes to the terminal device (`/dev/tty`, the Windows console),
//! never to a pipe. A descriptor the caller made non-blocking is waited for, not given up (R1).

use std::io;
#[cfg(windows)]
use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::client::Client;
use crate::contract::wire::Request;
use crate::contract::{Envelope, ErrorCode, HostlerError};
use crate::service::manager::OsManager;

/// The two CLI-owned streams. Printed by the macros below, never named by other code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Stream {
    Out,
    Err,
}

impl Stream {
    fn name(self) -> &'static str {
        match self {
            Stream::Out => "stdout",
            Stream::Err => "stderr",
        }
    }

    /// The process's own descriptor of this stream (Unix: fd 1 or 2).
    #[cfg(unix)]
    fn fd(self) -> std::os::fd::RawFd {
        match self {
            Stream::Out => 1,
            Stream::Err => 2,
        }
    }

    fn other(self) -> Stream {
        match self {
            Stream::Out => Stream::Err,
            Stream::Err => Stream::Out,
        }
    }

    /// The process-wide "closed" flag of this stream: one write failure closes it for good.
    fn closed(self) -> &'static AtomicBool {
        static OUT_CLOSED: AtomicBool = AtomicBool::new(false);
        static ERR_CLOSED: AtomicBool = AtomicBool::new(false);
        match self {
            Stream::Out => &OUT_CLOSED,
            Stream::Err => &ERR_CLOSED,
        }
    }
}

/// `outln!`'s and `errln!`'s write: one line through the stream's locked handle.
pub(crate) fn write_line(stream: Stream, args: std::fmt::Arguments<'_>) {
    emit(stream, &format!("{args}\n"));
}

/// `out!`'s and `err!`'s write: no newline added.
pub(crate) fn write_text(stream: Stream, args: std::fmt::Arguments<'_>) {
    emit(stream, &format!("{args}"));
}

/// One write with the failure rules of this module: a closed stream drops it, a broken pipe is
/// silent, and any other error is reported once on the other stream.
fn emit(stream: Stream, text: &str) {
    if stream.closed().load(Ordering::Relaxed) {
        return;
    }
    if let Err(error) = write_stream(stream, text) {
        stream.closed().store(true, Ordering::Relaxed);
        if !is_broken_pipe(&error) {
            report_failure(stream, &error);
        }
    }
}

/// The write itself: the whole text, under this stream's lock. There is no buffer, so a call
/// leaves nothing behind to flush.
///
/// Unix asks the descriptor itself: `std`'s stdout handles hide `EBADF` (`handle_ebadf`), so a
/// write to a descriptor that cannot be written — a read-only regular file, say — would look
/// like success and the required report would be lost (T2-1). A descriptor the caller made
/// non-blocking is waited for, not given up (R1). Windows keeps `std`'s handles, which know how
/// to write a console (`WriteConsoleW`, so non-ASCII text stays right).
fn write_stream(stream: Stream, text: &str) -> io::Result<()> {
    let _guard = lock_stream(stream);
    write_locked(stream, text)
}

/// The write with this stream's lock already held.
fn write_locked(stream: Stream, text: &str) -> io::Result<()> {
    #[cfg(unix)]
    {
        write_fd(stream.fd(), text.as_bytes())
    }
    #[cfg(windows)]
    {
        match stream {
            Stream::Out => {
                let mut out = io::stdout().lock();
                out.write_all(text.as_bytes())?;
                out.flush()
            }
            Stream::Err => {
                let mut err = io::stderr().lock();
                err.write_all(text.as_bytes())?;
                err.flush()
            }
        }
    }
}

/// Writes all of `bytes` to `fd`. A short write continues, `EINTR` retries, and a non-blocking
/// descriptor that is full (`EAGAIN`) is waited for and retried, so a caller that made its
/// stdout non-blocking still receives a long output whole (R1). Every other error — `EPIPE`,
/// `EBADF` and the rest — goes back to the caller.
#[cfg(unix)]
fn write_fd(fd: std::os::fd::RawFd, bytes: &[u8]) -> io::Result<()> {
    let mut rest = bytes;
    while !rest.is_empty() {
        // SAFETY: `rest` is a valid slice of `bytes`; the descriptor is the process's own stdout
        // or stderr and stays open for the whole process.
        let written = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        if written > 0 {
            rest = &rest[written as usize..];
            continue;
        }
        if written == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::WouldBlock => wait_writable(fd)?,
            _ => return Err(error),
        }
    }
    Ok(())
}

/// Waits until `fd` takes a write again: `poll(2)` for `POLLOUT`, which is what a blocking
/// descriptor would do on its own. A reader that is gone shows as ready (`POLLHUP`/`POLLERR`),
/// and the retried write then returns its real error (`EPIPE`).
#[cfg(unix)]
fn wait_writable(fd: std::os::fd::RawFd) -> io::Result<()> {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    loop {
        // SAFETY: one initialised `pollfd` and a timeout of -1 (wait, as a blocking write does).
        let ready = unsafe { libc::poll(&mut poll, 1, -1) };
        if ready > 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if ready == 0 || error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    }
}

/// This stream's write lock: the writer's calls and the masking pumps' bytes take the same one,
/// so a status line and a child's output never interleave (R4). A panicking holder does not wedge
/// a stream — the poison is recovered.
pub(crate) fn lock_stream(stream: Stream) -> MutexGuard<'static, ()> {
    let lock = match stream {
        Stream::Out => &OUT_LOCK,
        Stream::Err => &ERR_LOCK,
    };
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

static OUT_LOCK: Mutex<()> = Mutex::new(());
static ERR_LOCK: Mutex<()> = Mutex::new(());

/// The one line a non-pipe write error gets, on the other stream; a report that cannot be
/// written is dropped (reporting it would only fail again).
fn report_failure(stream: Stream, error: &io::Error) {
    let other = stream.other();
    if other.closed().load(Ordering::Relaxed) {
        return;
    }
    let text = format!(
        "hostler: cannot write to {}: {}\n",
        stream.name(),
        error.kind()
    );
    if write_stream(other, &text).is_err() {
        other.closed().store(true, Ordering::Relaxed);
    }
}

/// Whether a write failed because the reader is gone. Windows reports a closed pipe as
/// `ERROR_BROKEN_PIPE` (109) or, after the other end gave up, `ERROR_NO_DATA` (232); `std` maps
/// those to `BrokenPipe` only sometimes, so both raw codes count.
fn is_broken_pipe(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::BrokenPipe {
        return true;
    }
    #[cfg(windows)]
    const WINDOWS_CLOSED_PIPE: [i32; 2] = [109, 232];
    #[cfg(windows)]
    let raw = error
        .raw_os_error()
        .is_some_and(|code| WINDOWS_CLOSED_PIPE.contains(&code));
    #[cfg(not(windows))]
    let raw = false;
    raw
}

/// Whether this stream is a terminal.
#[cfg(unix)]
fn is_terminal(stream: Stream) -> bool {
    use std::io::IsTerminal;
    match stream {
        Stream::Out => io::stdout().is_terminal(),
        Stream::Err => io::stderr().is_terminal(),
    }
}

/// Whether this stream can show ANSI styling: a Unix terminal, or on Windows a console that
/// already has virtual-terminal processing on. `anstream` (which clap used) switches that on
/// itself; this crate has no such dependency, so a Windows console without it gets the plain
/// text rather than literal escape codes.
#[cfg(unix)]
fn stream_takes_ansi(stream: Stream) -> bool {
    is_terminal(stream)
}

#[cfg(windows)]
fn stream_takes_ansi(stream: Stream) -> bool {
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE,
        STD_OUTPUT_HANDLE,
    };
    let which = match stream {
        Stream::Out => STD_OUTPUT_HANDLE,
        Stream::Err => STD_ERROR_HANDLE,
    };
    let mut mode = 0;
    // SAFETY: GetStdHandle has no preconditions; GetConsoleMode fails on a non-console.
    let console = unsafe { GetConsoleMode(GetStdHandle(which), &mut mode) } != 0;
    console && mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
}

/// Whether ANSI styling belongs on this stream: clap's `anstream` precedence (P6 Task 2 R2),
/// with `NO_COLOR` first (any non-empty value), then a non-empty `CLICOLOR_FORCE`, then
/// `CLICOLOR=0`; otherwise only a stream that can show it. clap's `Error::print` made this call
/// before the writer took its output, so a help page into a pipe stays plain and a terminal
/// keeps its colors.
pub(crate) fn wants_color(stream: Stream) -> bool {
    wants_color_in(|name| std::env::var_os(name), stream_takes_ansi(stream))
}

/// The policy, split from the environment and the stream so a test can table it.
fn wants_color_in(env: impl Fn(&str) -> Option<std::ffi::OsString>, takes_ansi: bool) -> bool {
    let set = |name: &str| env(name).is_some_and(|value| !value.is_empty());
    if set("NO_COLOR") {
        return false;
    }
    if set("CLICOLOR_FORCE") {
        return true;
    }
    if env("CLICOLOR").is_some_and(|value| value == "0") {
        return false;
    }
    takes_ansi
}

/// One CLI line on stdout.
macro_rules! outln {
    () => {
        $crate::cli::output::write_line(
            $crate::cli::output::Stream::Out,
            format_args!(""),
        )
    };
    ($($arg:tt)*) => {
        $crate::cli::output::write_line(
            $crate::cli::output::Stream::Out,
            format_args!($($arg)*),
        )
    };
}

/// CLI text on stdout, without a newline of its own.
macro_rules! out {
    () => {
        $crate::cli::output::write_text(
            $crate::cli::output::Stream::Out,
            format_args!(""),
        )
    };
    ($($arg:tt)*) => {
        $crate::cli::output::write_text(
            $crate::cli::output::Stream::Out,
            format_args!($($arg)*),
        )
    };
}

/// One CLI line on stderr (a status line, a warning, an error).
macro_rules! errln {
    () => {
        $crate::cli::output::write_line(
            $crate::cli::output::Stream::Err,
            format_args!(""),
        )
    };
    ($($arg:tt)*) => {
        $crate::cli::output::write_line(
            $crate::cli::output::Stream::Err,
            format_args!($($arg)*),
        )
    };
}

/// CLI text on stderr, without a newline of its own. No site needs it today (every stderr line
/// ends a line), but the writer's four macros come as a set; the allow keeps `-D warnings` quiet
/// until one does.
#[allow(unused_macros)]
macro_rules! err {
    () => {
        $crate::cli::output::write_text(
            $crate::cli::output::Stream::Err,
            format_args!(""),
        )
    };
    ($($arg:tt)*) => {
        $crate::cli::output::write_text(
            $crate::cli::output::Stream::Err,
            format_args!($($arg)*),
        )
    };
}

#[allow(unused_imports)]
pub(crate) use err;
pub(crate) use errln;
pub(crate) use out;
pub(crate) use outln;

/// Rows as aligned text lines (P6 F-4): every column but the last is padded to its widest cell,
/// counted in characters (a sanitized cell's U+FFFD is one), and columns are two spaces apart;
/// a line's trailing spaces are trimmed. Cells must already be terminal-safe text.
///
/// Width is the count of `char`s, not terminal cells (P6-L20, T6b-3, an accepted residual): a
/// wide CJK character or emoji takes two cells and a combining mark none, so a column holding
/// one is off by that much. Names and the CLI's own words are ASCII in practice, and the tree
/// has no display-width crate.
pub(crate) fn columns(rows: &[Vec<String>]) -> Vec<String> {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            let width = cell.chars().count();
            match widths.get_mut(i) {
                Some(w) => *w = (*w).max(width),
                None => widths.push(width),
            }
        }
    }
    rows.iter()
        .map(|row| {
            let mut line = String::new();
            for (i, cell) in row.iter().enumerate() {
                if i > 0 {
                    line.push_str("  ");
                }
                line.push_str(cell);
                if i + 1 < row.len() {
                    let pad = widths[i] - cell.chars().count();
                    line.extend(std::iter::repeat_n(' ', pad));
                }
            }
            line.trim_end().to_owned()
        })
        .collect()
}

/// The `--json` envelope's one write on stdout: the serialized value and a newline.
pub(crate) fn out_json<T: Serialize + ?Sized>(value: &T) {
    let text = serde_json::to_string(value).expect("an envelope always encodes");
    write_line(Stream::Out, format_args!("{text}"));
}

pub(crate) async fn call<T: DeserializeOwned>(request: Request) -> Result<T, HostlerError> {
    // P4 R2-2: a denied state or socket directory is `sandbox_denied`.
    let paths = crate::client::resolve_paths()?;
    let mut client =
        Client::connect_or_start(&paths, &OsManager, crate::cli::REPLACE_ON_START).await?;
    let value = client.call(request).await?;
    serde_json::from_value(value).map_err(|e| HostlerError {
        code: ErrorCode::Internal,
        message: format!("unreadable answer from the service: {e}"),
        details: json!({}),
        recovery: None,
    })
}

/// Error texts can embed agent-chosen text (a checkout path, a project name), so control
/// characters become U+FFFD before they reach a person's terminal; line breaks a message uses
/// on purpose (e.g. `hostler.toml has problems:`) stay.
pub(crate) fn print_error(e: &HostlerError) {
    errln!("[hostler] {}", terminal_text(&e.message));
    if let Some(recovery) = &e.recovery {
        errln!("[hostler] To fix: {}", terminal_text(recovery));
    }
}

fn terminal_text(s: &str) -> String {
    s.split('\n')
        .map(crate::secrets::sanitize_for_terminal)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn report<T: Serialize>(
    result: Result<T, HostlerError>,
    json: bool,
    human: fn(&T),
) -> ExitCode {
    let code = if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    if json {
        let envelope = match result {
            Ok(data) => Envelope {
                ok: true,
                data: Some(data),
                error: None,
            },
            Err(e) => Envelope {
                ok: false,
                data: None,
                error: Some(e),
            },
        };
        out_json(&envelope);
    } else {
        match &result {
            Ok(data) => human(data),
            Err(e) => print_error(e),
        }
    }
    code
}

#[cfg(test)]
mod tests {
    /// P6 F-4: columns size to their widest cell in characters; the last is not padded.
    #[test]
    fn columns_size_to_their_content() {
        let rows = |r: &[&[&str]]| -> Vec<Vec<String>> {
            r.iter()
                .map(|row| row.iter().map(|c| (*c).to_owned()).collect())
                .collect()
        };
        assert_eq!(
            super::columns(&rows(&[
                &["NAME", "SOURCE", "PURPOSE"],
                &["A", "shared from muse-pilot-a", "the key"],
                &["LONGER_NAME", "own", ""],
                &["\u{FFFD}B", "-", "x"],
            ])),
            [
                "NAME         SOURCE                    PURPOSE",
                "A            shared from muse-pilot-a  the key",
                "LONGER_NAME  own",
                "\u{FFFD}B           -                         x",
            ]
        );
        assert!(super::columns(&[]).is_empty());
        assert_eq!(super::columns(&rows(&[&["only"]])), ["only"]);
    }

    use super::{Stream, is_broken_pipe, terminal_text};
    use std::io;

    #[test]
    fn terminal_text_neutralizes_escapes_but_keeps_line_breaks() {
        let s = terminal_text("project app (/w/\u{1b}[2Jx) is not approved\nline 2:\tbad");
        assert!(!s.contains('\u{1b}'));
        assert!(!s.contains('\t'));
        assert_eq!(s.lines().count(), 2);
        assert!(s.starts_with("project app (/w/\u{FFFD}[2Jx)"));
    }

    /// The classifier the writer's quiet exit rests on: a pipe with no reader is one code on
    /// Unix and two on Windows, and nothing else is silent.
    #[test]
    fn a_closed_pipe_is_recognized_by_kind_and_by_raw_code() {
        let pipe = io::Error::new(io::ErrorKind::BrokenPipe, "the reader is gone");
        assert!(is_broken_pipe(&pipe));
        // Unix `EPIPE` as `std` builds it from the OS: 32 on macOS and Linux alike.
        #[cfg(unix)]
        assert!(is_broken_pipe(&io::Error::from_raw_os_error(32)));
        // Windows: ERROR_BROKEN_PIPE and ERROR_NO_DATA.
        #[cfg(windows)]
        {
            assert!(is_broken_pipe(&io::Error::from_raw_os_error(109)));
            assert!(is_broken_pipe(&io::Error::from_raw_os_error(232)));
        }
        assert!(!is_broken_pipe(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(!is_broken_pipe(&io::Error::other("no space")));
    }

    /// The two streams are told apart, and neither is the other's flag.
    #[test]
    fn each_stream_has_its_own_closed_flag() {
        assert_eq!(Stream::Out, Stream::Out);
        assert_ne!(Stream::Out, Stream::Err);
        assert!(!std::ptr::eq(Stream::Out.closed(), Stream::Err.closed()));
        assert_eq!(Stream::Out.other(), Stream::Err);
        assert_eq!(Stream::Err.other(), Stream::Out);
        assert!(
            !Stream::Out
                .closed()
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert!(
            !Stream::Err
                .closed()
                .load(std::sync::atomic::Ordering::Relaxed)
        );
    }

    /// The color table (R2): clap's `anstream` precedence — `NO_COLOR`, then `CLICOLOR_FORCE`,
    /// then `CLICOLOR=0`, then the stream itself. The environment is a lookup closure here, so no
    /// test mutates the process's real environment.
    #[test]
    fn the_color_policy_follows_claps_precedence() {
        fn case(env: &[(&str, &str)], takes_ansi: bool) -> bool {
            super::wants_color_in(
                |name| {
                    env.iter()
                        .find(|(key, _)| *key == name)
                        .map(|(_, value)| std::ffi::OsString::from(*value))
                },
                takes_ansi,
            )
        }

        // Nothing set: only the stream decides.
        assert!(case(&[], true));
        assert!(!case(&[], false));
        // NO_COLOR: any non-empty value stops it, even over CLICOLOR_FORCE; empty means unset.
        assert!(!case(&[("NO_COLOR", "1")], true));
        assert!(!case(&[("NO_COLOR", "0")], true));
        assert!(!case(&[("NO_COLOR", "1"), ("CLICOLOR_FORCE", "1")], true));
        assert!(case(&[("NO_COLOR", "")], true));
        // CLICOLOR_FORCE: any non-empty value forces it, even into a pipe; empty means unset.
        assert!(case(&[("CLICOLOR_FORCE", "1")], false));
        assert!(case(&[("CLICOLOR_FORCE", "0")], false));
        assert!(!case(&[("CLICOLOR_FORCE", "")], false));
        // CLICOLOR=0 turns it off; any other value leaves the stream to decide.
        assert!(!case(&[("CLICOLOR", "0")], true));
        assert!(case(&[("CLICOLOR", "1")], true));
        assert!(!case(&[("CLICOLOR", "1")], false));
    }

    /// R1: a non-blocking pipe that is drained slowly still takes the whole text — the write
    /// waits for writability instead of treating `EAGAIN` as a closed stream.
    #[cfg(unix)]
    #[test]
    fn a_non_blocking_pipe_receives_the_whole_text() {
        use std::io::Read;
        use std::os::fd::FromRawFd;

        let mut fds = [0i32; 2];
        // SAFETY: `pipe` fills both descriptors of a fresh pipe.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: the write end is ours; O_NONBLOCK is set on the descriptor the writer gets.
        let flags = unsafe { libc::fcntl(fds[1], libc::F_GETFL) };
        assert_eq!(
            unsafe { libc::fcntl(fds[1], libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        // SAFETY: fresh descriptors, owned by the Files below and closed with them.
        let writer_fd = fds[1];
        let mut reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };

        // Several times any pipe buffer (64 KiB here), drained slower than the writer writes,
        // so the writer meets a full pipe and must wait for it.
        let text: String = (0..512 * 1024)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let expected = text.clone();
        let drainer = std::thread::spawn(move || {
            let mut got = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        got.extend_from_slice(&chunk[..n]);
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    Err(e) => panic!("draining: {e}"),
                }
            }
            got
        });

        super::write_fd(writer_fd, text.as_bytes()).expect("the whole text goes to the pipe");
        // SAFETY: the writer's copy of the write end is ours to close, once.
        assert_eq!(unsafe { libc::close(writer_fd) }, 0);
        let got = drainer.join().expect("the drainer finishes");
        assert_eq!(got.len(), expected.len());
        assert_eq!(String::from_utf8(got).unwrap(), expected);
    }
}
