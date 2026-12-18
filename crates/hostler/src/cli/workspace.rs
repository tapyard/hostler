//! `hostler workspace [list|--lookup|forget|prune]`: this checkout's workspace identity (plan
//! P3a, Task 2), its read-only lookup, and forgetting gone checkouts (P8a, "Design / Workspaces").

use std::process::ExitCode;

use clap::{Args, Subcommand};

use crate::cli::output::{outln, report};
use crate::cli::secrets::{call, internal};
use crate::client::Client;
use crate::contract::HostlerError;
use crate::contract::claims::{
    WorkspaceForget, WorkspaceForgotten, WorkspaceInfo, WorkspaceListItem, WorkspaceLookup,
    WorkspaceLookupQuery, WorkspaceOutcome, WorkspacePrune, WorkspacePruneOutcome,
    WorkspaceResolve,
};
use crate::contract::wire::Request;
use crate::project::{Current, display_path};
use crate::secrets::sanitize_for_terminal;
use crate::service::manager::OsManager;

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct WorkspaceArgs {
    #[command(subcommand)]
    pub command: Option<WorkspaceCommand>,
    /// Only look this checkout up: never registers it; `null` for an unregistered, copied,
    /// moved or forgotten checkout.
    #[arg(long)]
    pub lookup: bool,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum WorkspaceCommand {
    /// Every recorded workspace, with its range allocations.
    List {
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// Forget a workspace: refused while anything of it is live; its ports are retired and its
    /// blocks freed. An agent forgets a checkout that is gone, by id; a path that exists or
    /// cannot be read needs a person.
    #[command(after_help = FORGET_HELP)]
    Forget {
        /// The workspace's id or its absolute path.
        target: String,
        /// The id you expect it to have (`hostler workspace list`).
        #[arg(long, value_name = "ID")]
        expect_id: String,
        /// Drop its device reservations (each is named) instead of refusing.
        #[arg(long)]
        drop_reservations: bool,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// Forget this project's workspaces whose checkout is gone (an unreadable one counts as
    /// present); `--dry-run` lists them.
    #[command(after_help = PRUNE_PERMISSION)]
    Prune {
        /// A path inside the project's checkout (default: this one).
        #[arg(long, value_name = "PATH")]
        project: Option<std::path::PathBuf>,
        /// List what would be forgotten and refused; forget nothing.
        #[arg(long)]
        dry_run: bool,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
}

/// The sentence `workspace prune` prints (as `yarn pt prune` says today).
pub(crate) const PRUNE_PERMISSION: &str = "An agent runs `hostler workspace prune` only with the \
operator's explicit permission; `--dry-run` only lists.";

const FORGET_HELP: &str = "A checkout that still exists or cannot be read is forgotten by a \
person: A person runs this; an agent asks the operator.";

pub fn main(args: WorkspaceArgs) -> ExitCode {
    match args.command {
        Some(WorkspaceCommand::List { json }) => report(
            call::<Vec<WorkspaceListItem>>(Request::WorkspaceList),
            json,
            |workspaces| print_workspaces(workspaces),
        ),
        Some(WorkspaceCommand::Forget {
            target,
            expect_id,
            drop_reservations,
            json,
        }) => report(
            forget(&target, &expect_id, drop_reservations),
            json,
            print_forgotten,
        ),
        Some(WorkspaceCommand::Prune {
            project,
            dry_run,
            json,
        }) => report(prune(project.as_deref(), dry_run), json, print_pruned),
        None if args.lookup => report(lookup_here(), args.json, print_lookup),
        None => report(resolve_here(), args.json, print_workspace),
    }
}

/// How long finding this checkout (its root and git dirs) may take for an optional read
/// (H1c-9: a device standing, human status's workspace line); a dead mount gives no workspace.
pub(crate) const CHECKOUT_BOUND: std::time::Duration = std::time::Duration::from_secs(2);

/// This checkout as the service identifies it, for an optional read (P8a H1c-9): found from
/// its git layout alone, never from `hostler.toml` (an unreadable or invalid config does not
/// hide the workspace), bounded by `CHECKOUT_BOUND`. `None` outside a checkout, for an
/// unregistered, copied or forgotten one, or when anything fails. The caller's runtime is shut
/// down in the background, so a stuck read never holds the process's exit.
pub(crate) async fn lookup_here_bounded() -> Option<(crate::project::Checkout, WorkspaceInfo)> {
    // H1c-2-1: the cwd read and the checkout search in the bounded worker, lossless only.
    let found = tokio::task::spawn_blocking(|| {
        let cwd = std::env::current_dir().ok()?;
        crate::project::checkout_lossless(&cwd).ok()
    });
    let checkout = tokio::time::timeout(CHECKOUT_BOUND, found)
        .await
        .ok()?
        .ok()??;
    let request = Request::WorkspaceLookup(WorkspaceLookupQuery {
        project: crate::contract::secrets::ProjectRef {
            common_dir: display_path(&checkout.common_dir),
            // Lookup identifies by the common dir; the name comes from `hostler.toml`.
            name: String::new(),
        },
        root: display_path(&checkout.workspace_root),
    });
    let found: WorkspaceLookup = crate::cli::output::call(request).await.ok()?;
    Some((checkout, found.workspace?))
}

/// The `workspace.lookup` frame of a checkout: identification only, nothing written.
pub fn lookup_request(current: &Current) -> Request {
    Request::WorkspaceLookup(WorkspaceLookupQuery {
        project: current.project.clone(),
        root: display_path(&current.checkout.workspace_root),
    })
}

fn current_here() -> Result<Current, HostlerError> {
    let cwd = std::env::current_dir()
        .map_err(|e| internal(format!("cannot read the current directory: {e}")))?;
    crate::project::current(&cwd)
}

fn lookup_here() -> Result<WorkspaceLookup, HostlerError> {
    let current = current_here()?;
    call(lookup_request(&current))
}

/// The spelling `forget` sends (H1c-3): an absolute path that exists goes as its canonical
/// display form, which is how `workspace.resolve` stores a checkout's root, so another spelling
/// of the same folder (`/w/app/.`, a symlinked parent) names it unambiguously. Anything else (an
/// id, a relative or gone path) goes exactly as given, and the service matches it against the
/// stored spelling or the id; no case folding, ever.
/// A canonical path that is not valid UTF-8 is refused (H1c-2-1): its display form would be
/// another path's (a lossy `\u{FFFD}`), possibly a registered one.
fn unambiguous_spelling(target: &str) -> Result<String, HostlerError> {
    let path = std::path::Path::new(target);
    if !path.is_absolute() {
        return Ok(target.to_owned());
    }
    match std::fs::canonicalize(path) {
        Ok(canonical) => match canonical.to_str() {
            Some(_) => Ok(display_path(&canonical)),
            None => Err(forget_refused(
                format!(
                    "{} leads to a folder whose path is not valid UTF-8; hostler keeps checkouts \
                     apart by their exact path and cannot name it. Nothing was forgotten",
                    sanitize_for_terminal(target)
                ),
                None,
            )),
        },
        Err(_) => Ok(target.to_owned()),
    }
}

/// A refused forget: nothing was forgotten.
fn forget_refused(message: String, recovery: Option<String>) -> HostlerError {
    HostlerError {
        code: crate::contract::ErrorCode::BadRequest,
        message,
        details: serde_json::json!({}),
        recovery,
    }
}

/// `workspace forget`: first as an agent may (a checkout known to be gone). When the service
/// answers that a person is needed, its refusal names the workspace it selected, by id and stored
/// path (H1c-7). The CLI then checks that it is the expected id, runs the terminal check, asks
/// the person to type that path's folder name, and retries bound to the pair: `target` = that
/// stored path, `expect_id` = that id. A checkout moved or re-resolved meanwhile no longer has
/// that path, so the service refuses the retry; nothing reads the machine-wide workspace list.
fn forget(
    target: &str,
    expect_id: &str,
    drop_reservations: bool,
) -> Result<WorkspaceForgotten, HostlerError> {
    let request = |target: &str, expect_id: &str, person: bool| {
        Request::WorkspaceForget(WorkspaceForget {
            target: target.to_owned(),
            expect_id: expect_id.to_owned(),
            drop_reservations,
            person,
        })
    };
    let target = unambiguous_spelling(target)?;
    let refusal = match call::<WorkspaceForgotten>(request(&target, expect_id, false)) {
        Err(e) if e.code == crate::contract::ErrorCode::PermissionDenied => e,
        other => return other,
    };
    let command = refusal.details["command"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("workspace forget {target} --expect-id {expect_id}"));
    let (Some(id), Some(path)) = (
        refusal.details["workspace_id"].as_str(),
        refusal.details["path"].as_str(),
    ) else {
        return Err(forget_refused(
            "the service did not say which checkout needs a person, so the prompt cannot be \
             verified; nothing was forgotten"
                .into(),
            None,
        ));
    };
    if id != expect_id {
        return Err(forget_refused(
            format!(
                "the service selected workspace {}, not {}; nothing was forgotten",
                sanitize_for_terminal(id),
                sanitize_for_terminal(expect_id)
            ),
            Some("hostler workspace list".into()),
        ));
    }
    let mut tty = crate::cli::tty::Tty::open(&command)?;
    let folder = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned());
    let token = crate::cli::ranges::prompt_token(&folder);
    crate::cli::output::errln!(
        "[hostler] Forget workspace {} ({}): its checkout exists or cannot be read. Its ports are \
         retired for good and its blocks freed{}.",
        sanitize_for_terminal(path),
        sanitize_for_terminal(id),
        if drop_reservations {
            "; its device reservations are dropped"
        } else {
            ""
        }
    );
    if !tty.confirm_typed(
        &format!("Type the checkout's folder name ({token}) to forget it:"),
        &token,
    )? {
        return Err(forget_refused(
            "the folder name did not match; nothing was forgotten".into(),
            Some(format!("hostler {}", sanitize_for_terminal(&command))),
        ));
    }
    drop(tty);
    call(request(path, id, true))
}

fn prune(
    project: Option<&std::path::Path>,
    dry_run: bool,
) -> Result<WorkspacePruneOutcome, HostlerError> {
    let at = match project {
        Some(path) => path.to_owned(),
        None => std::env::current_dir()
            .map_err(|e| internal(format!("cannot read the current directory: {e}")))?,
    };
    let current = crate::project::current(&at)?;
    call(Request::WorkspacePrune(WorkspacePrune {
        project: current.project,
        dry_run,
    }))
}

/// Sends `workspace.resolve` for this checkout; P2's commands call it before `project.resolve`,
/// so a moved repository's project follows on the first of them (L15).
pub async fn resolve(
    client: &mut Client,
    current: &Current,
) -> Result<WorkspaceInfo, HostlerError> {
    let value = client.call(resolve_request(current)).await?;
    serde_json::from_value(value)
        .map_err(|e| internal(format!("unreadable answer from the service: {e}")))
}

/// The one `workspace.resolve` frame of a checkout (P5): with the declarations of its
/// `hostler.toml` (names and purposes only), or `None` without one. A config with problems
/// never gets here: `project::current` refuses it first.
pub fn resolve_request(current: &Current) -> Request {
    Request::WorkspaceResolve(WorkspaceResolve {
        project: current.project.clone(),
        root: display_path(&current.checkout.workspace_root),
        declared: current.config.as_ref().map(|c| c.declaration()),
    })
}

fn resolve_here() -> Result<WorkspaceInfo, HostlerError> {
    let cwd = std::env::current_dir()
        .map_err(|e| internal(format!("cannot read the current directory: {e}")))?;
    let current = crate::project::current(&cwd)?;
    // P4 R2-2: a denied state or socket directory is `sandbox_denied`.
    let paths = crate::client::resolve_paths()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| internal(format!("cannot start the async runtime: {e}")))?;
    runtime.block_on(async {
        let mut client =
            Client::connect_or_start(&paths, &OsManager, crate::cli::REPLACE_ON_START).await?;
        resolve(&mut client, &current).await
    })
}

fn print_workspace(info: &WorkspaceInfo) {
    for line in describe(info) {
        outln!("{line}");
    }
}

fn print_workspaces(workspaces: &[WorkspaceListItem]) {
    for (index, item) in workspaces.iter().enumerate() {
        if index > 0 {
            outln!();
        }
        let info = WorkspaceInfo {
            id: item.id.clone(),
            project_id: item.project_id.clone(),
            path: item.path.clone(),
            outcome: item.outcome,
            project_repointed: item.project_repointed,
            note: item.note.clone(),
            last_seen_ms: item.last_seen_ms,
        };
        for line in describe(&info) {
            outln!("{line}");
        }
        for allocation in &item.allocations {
            outln!(
                "  range {}",
                crate::cli::ranges::allocation_text(allocation)
            );
        }
    }
}

fn print_lookup(found: &WorkspaceLookup) {
    match &found.workspace {
        Some(info) => print_workspace(info),
        None => outln!(
            "This checkout is not a registered workspace (new, copied, moved or forgotten); \
             `hostler workspace` registers it."
        ),
    }
}

fn released_text(released: &[crate::contract::ranges::RangeAllocation]) -> Vec<String> {
    released
        .iter()
        .map(|a| format!("  released {}", crate::cli::ranges::allocation_text(a)))
        .collect()
}

fn print_forgotten(f: &WorkspaceForgotten) {
    outln!(
        "[hostler] Forgot workspace {} ({}); its id never comes back. Ports retired, blocks \
         freed; history kept.",
        sanitize_for_terminal(&f.path),
        sanitize_for_terminal(&f.workspace_id)
    );
    for line in released_text(&f.released) {
        outln!("{line}");
    }
    for r in &f.dropped_reservations {
        outln!(
            "  dropped the reservation of {}",
            sanitize_for_terminal(&r.0)
        );
    }
}

fn print_pruned(p: &WorkspacePruneOutcome) {
    let verb = if p.dry_run { "Would forget" } else { "Forgot" };
    if p.forgotten.is_empty() && p.refused.is_empty() {
        outln!("[hostler] No gone checkout to forget in this project.");
    }
    for f in &p.forgotten {
        outln!(
            "[hostler] {verb} {} ({})",
            sanitize_for_terminal(&f.path),
            sanitize_for_terminal(&f.workspace_id)
        );
        for line in released_text(&f.released) {
            outln!("{line}");
        }
    }
    for r in &p.refused {
        outln!(
            "[hostler] Not forgotten: {} ({}): {}",
            sanitize_for_terminal(&r.path),
            sanitize_for_terminal(&r.workspace_id),
            sanitize_for_terminal(&r.reason)
        );
    }
    outln!("[hostler] {PRUNE_PERMISSION}");
}

fn describe(info: &WorkspaceInfo) -> Vec<String> {
    let mut lines = vec![
        sanitize_for_terminal(&info.path),
        format!("  id: {}", sanitize_for_terminal(&info.id)),
        format!("  project: {}", sanitize_for_terminal(&info.project_id)),
        format!("  status: {}", outcome_label(info.outcome)),
    ];
    if info.project_repointed {
        lines.push("  the project moved here".into());
    }
    if let Some(note) = &info.note {
        lines.push(format!("  note: {}", sanitize_for_terminal(note)));
    }
    lines
}

fn outcome_label(outcome: WorkspaceOutcome) -> &'static str {
    match outcome {
        WorkspaceOutcome::Registered => "registered",
        WorkspaceOutcome::Known => "known",
        WorkspaceOutcome::Moved => "moved",
        WorkspaceOutcome::Reidentified => "reidentified",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(outcome: WorkspaceOutcome, project_repointed: bool) -> WorkspaceInfo {
        WorkspaceInfo {
            id: "0f8fad5b-d9cb-469f-a165-70867728950e".into(),
            project_id: "p".into(),
            path: "/w/repo".into(),
            outcome,
            project_repointed,
            note: Some("the old project waits elsewhere".into()),
            last_seen_ms: 1,
        }
    }

    #[test]
    fn workspace_output_names_the_outcome_and_a_project_move() {
        let lines = describe(&info(WorkspaceOutcome::Reidentified, true));
        assert!(lines.iter().any(|line| line == "  status: reidentified"));
        assert!(
            lines
                .iter()
                .any(|line| line.trim() == "the project moved here")
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "  note: the old project waits elsewhere")
        );

        let known = describe(&info(WorkspaceOutcome::Known, false));
        assert!(known.iter().any(|line| line == "  status: known"));
        assert!(!known.iter().any(|line| line.contains("moved here")));
    }

    #[test]
    fn every_outcome_has_its_word() {
        assert_eq!(outcome_label(WorkspaceOutcome::Registered), "registered");
        assert_eq!(outcome_label(WorkspaceOutcome::Known), "known");
        assert_eq!(outcome_label(WorkspaceOutcome::Moved), "moved");
        assert_eq!(
            outcome_label(WorkspaceOutcome::Reidentified),
            "reidentified"
        );
    }
}
