//! `hostler unlock` and `hostler lock` (plan P2, Task 8).

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;

use crate::cli::output::{errln, outln, report};
use crate::cli::secrets::{PERSON_ONLY, call, internal, report_error, values_are_arguments};
use crate::cli::tty::Tty;
use crate::contract::ErrorCode;
use crate::contract::HostlerError;
use crate::contract::secrets::errors;
use crate::contract::secrets::{LockState, SecretsStatus, Unlock};
use crate::contract::wire::Request;
use crate::secrets::sanitize_for_terminal;
use crate::secrets::value::SecretValue;
use crate::service::harden::harden_value_holder;

#[derive(Debug, Args)]
#[command(after_help = PERSON_ONLY)]
pub struct UnlockArgs {
    /// Replace a forgotten database with an empty one, keeping the old file.
    #[arg(long, conflicts_with = "no_key_file")]
    recreate: bool,
    /// Read the master key from this key file, and remember its path for later unlocks.
    #[arg(long, value_name = "PATH", conflicts_with = "no_key_file")]
    key_file: Option<PathBuf>,
    /// Forget the remembered key file.
    #[arg(long, conflicts_with = "key_file")]
    no_key_file: bool,
    #[arg(hide = true, allow_hyphen_values = true, num_args = 0..)]
    extra: Vec<OsString>,
}

pub fn main(args: UnlockArgs) -> ExitCode {
    if !args.extra.is_empty() {
        return values_are_arguments();
    }
    match run(args) {
        Ok(code) => code,
        Err(e) => report_error(&e),
    }
}

/// Prompts a person, so nothing in here runs inside a tokio runtime.
fn run(args: UnlockArgs) -> Result<ExitCode, HostlerError> {
    harden_value_holder();
    let mut tty = Tty::open("unlock")?;

    let key_file = match args.key_file {
        Some(path) => {
            let canonical = std::fs::canonicalize(&path).map_err(|e| {
                internal(format!(
                    "cannot read key file {}: {e}",
                    crate::project::display_path(&path)
                ))
            })?;
            Some(crate::project::display_path(&canonical))
        }
        None => None,
    };
    let forget_key_file = args.no_key_file;

    let status = call::<SecretsStatus>(Request::SecretsStatus)?;
    if args.recreate {
        if status.state == LockState::Missing {
            return Err(errors::bad_request(
                "there is no secrets database to replace; create one (hostler unlock)".into(),
            ));
        }
        errln!(
            "This makes a new, empty secrets database. The current one is kept as hostler.kdbx.replaced-<time> next to it; no value moves to the new one."
        );
        let confirm = tty.line(r#"Type "recreate" to continue:"#)?;
        if confirm != "recreate" {
            return Err(errors::bad_request(
                r#"confirm must be "recreate"; nothing was changed"#.into(),
            ));
        }
        let outcome: crate::contract::secrets::UnlockOutcome = call(Request::SecretsRecreate(
            crate::contract::secrets::RecreateRequest {
                confirm,
                key_file,
                password: new_password(&mut tty)?,
            },
        ))?;
        let kept = outcome
            .status
            .replaced_files
            .iter()
            .find(|p| !status.replaced_files.contains(p))
            .and_then(|p| std::path::Path::new(p).file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("hostler.kdbx.replaced-<time>");
        outln!(
            "Replaced. The old database is kept as {}.",
            sanitize_for_terminal(kept)
        );
        return Ok(ExitCode::SUCCESS);
    }
    let database = sanitize_for_terminal(&status.database);
    match status.state {
        LockState::Unlocked => {
            outln!("already unlocked");
            return Ok(ExitCode::SUCCESS);
        }
        LockState::Missing => {
            if !tty.confirm(&format!(
                "No secrets database at {database}. Create a new one? [y/N]"
            ))? {
                errln!("[hostler] no secrets database was created");
                return Ok(ExitCode::FAILURE);
            }
            let password = new_password(&mut tty)?;
            call::<crate::contract::secrets::UnlockOutcome>(Request::SecretsUnlock(Unlock {
                password,
                key_file,
                forget_key_file,
                create: true,
            }))?;
        }
        LockState::Locked => {
            let mut last = None;
            let mut unlocked = false;
            for _ in 0..3 {
                let password = tty.hidden(&format!("Master password for {database}:"))?;
                let unlock = || {
                    Request::SecretsUnlock(Unlock {
                        password: password.clone(),
                        key_file: key_file.clone(),
                        forget_key_file,
                        create: false,
                    })
                };
                match unlock_waiting(unlock) {
                    Ok(()) => {
                        unlocked = true;
                        break;
                    }
                    Err(e) if e.code == ErrorCode::UnlockFailed => last = Some(e),
                    Err(e) => return Err(e),
                }
            }
            if !unlocked {
                return Err(last.unwrap_or_else(errors::unlock_failed));
            }
        }
    }

    outln!("Unlocked. It stays unlocked until `hostler lock` or the service stops.");
    if let Some(warning) = unregistered_service_warning() {
        errln!("{warning}");
    }
    Ok(ExitCode::SUCCESS)
}

/// The longest wait of the service's limit on password checks (spec §8.5) that the prompt
/// sits out by itself; a longer one is reported.
const LIMIT_WAIT_MAX_MS: u64 = 30_000;

/// One unlock of the typed password. A short `proof_limited` (after a mistyped password, the
/// next check waits 1, 2, 4 … s) is waited out and the same password sent again, so only
/// checks the service ran count as tries; a longer one is the error, whose text names the wait
/// and that another process may be guessing.
fn unlock_waiting(request: impl Fn() -> Request) -> Result<(), HostlerError> {
    loop {
        match call::<crate::contract::secrets::UnlockOutcome>(request()) {
            Ok(_) => return Ok(()),
            Err(e) if e.code == ErrorCode::ProofLimited => {
                let wait = e.details["retry_after_ms"].as_u64().unwrap_or(1_000);
                if wait > LIMIT_WAIT_MAX_MS {
                    return Err(e);
                }
                errln!(
                    "[hostler] the service checks the next password in {} s; waiting",
                    wait.div_ceil(1000)
                );
                std::thread::sleep(std::time::Duration::from_millis(wait));
            }
            Err(e) => return Err(e),
        }
    }
}

/// W-6: a service the OS manager does not run lives in this login session (Linux logind with
/// `KillUserProcesses=yes` ends it with an SSH session), and the unlock goes with it.
fn unregistered_service_warning() -> Option<String> {
    use crate::service::manager::{OsManager, RegistrationState};
    // Only the home choice matters here: no directory is touched (P4 R2-2), so a denied one
    // never hides the note; the unlock itself reports a `sandbox_denied`.
    let custom_home = crate::paths::Paths::planned()
        .map(|paths| paths.custom_home)
        .unwrap_or(false);
    if custom_home {
        return Some(
            "[hostler] note: HOSTLER_HOME is set, so the service is not run by the OS service \
             manager; it can end with this login session, and the database is locked again then."
                .into(),
        );
    }
    match OsManager.registration() {
        RegistrationState::Current => None,
        _ => Some(
            "[hostler] note: the hostler service is not registered with the OS, so it can end \
             with this login session and lock the database again; `hostler service install` \
             keeps it running."
                .into(),
        ),
    }
}

/// A new database's password, typed twice; three mismatches give up.
pub(super) fn new_password(tty: &mut Tty) -> Result<SecretValue, HostlerError> {
    password_twice(tty, "New master password:")
}

pub(super) fn password_twice(tty: &mut Tty, prompt: &str) -> Result<SecretValue, HostlerError> {
    for attempt in 0..3 {
        let first = tty.hidden(prompt)?;
        let repeat = tty.hidden("Repeat it:")?;
        if first == repeat {
            return Ok(first);
        }
        if attempt < 2 {
            errln!("[hostler] the passwords do not match; try again");
        }
    }
    Err(errors::bad_request("the passwords did not match".into()))
}

pub fn main_lock(json: bool) -> ExitCode {
    report(call::<SecretsStatus>(Request::SecretsLock), json, |_| {
        outln!("locked")
    })
}
