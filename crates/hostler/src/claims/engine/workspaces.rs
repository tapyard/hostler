//! `workspace.lookup`, `workspace.forget` and `workspace.prune` on the claims engine (P8a H2,
//! plan "Design / Workspaces").
//!
//! As in `resolve_workspace`, every filesystem call runs off the claims lock with a bound, and
//! the store steps run under it. A forget's checks and its one store transaction run under one
//! hold of the lock, so no claim of the workspace can start between them.

use std::path::Path;

use serde_json::json;

use super::{
    CHECKOUT_LIMIT, ClaimsEngine, MAX_PATH_BYTES, OLD_PATH_LIMIT, PathState, Sources, bounded,
    info_for, internal, no_heavy, off_lock, probe_checkout, probe_path, slow_checkout,
};
use crate::claims::workspace_match;
use crate::contract::claims::{
    Claim, ClaimKind, EndReason, Freshness, ResourceId, Selector, WorkspaceForget,
    WorkspaceForgotten, WorkspaceInfo, WorkspaceLookup, WorkspaceLookupQuery, WorkspaceOutcome,
    WorkspacePrune, WorkspacePruneOutcome, WorkspacePruneRefusal,
};
use crate::contract::ranges::RangeAllocation;
use crate::contract::ranges::errors::person_required;
use crate::contract::secrets::errors::bad_request;
use crate::contract::{ErrorCode, HostlerError};
use crate::devices::agent_device::{LAST_WORKSPACE, REPORTED_WORKSPACE};
use crate::project::display_path;
use crate::store::{ForgetCommit, ForgetStored, WorkspaceRow};
use crate::workspace::{self, IdFile, Known};

/// The largest serialized answer one forget, or one whole prune, may give (H2-8): half of the
/// wire's 8 MiB frame, which leaves room for the response envelope around it. A prune counts its
/// answer exactly, entries, separators and trailer included (H2-2-1).
pub const ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// The most gone checkouts one prune handles (H2-8). More is refused, changing nothing: the
/// caller forgets some by id and prunes again.
pub const PRUNE_ROWS: usize = 256;
/// The longest refusal reason a prune answer carries for one checkout; longer ones are cut.
const REASON_BYTES: usize = 1024;

/// One prune's whole time, from its start through its probes and commits (HR-10): the client
/// waits 60 s (`VAULT_MS`); this leaves room for the reply. At it, prune commits nothing more and
/// answers what it did, with the trailer.
pub const PRUNE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(45);
/// Concurrent path probes of one prune (HR-10), as the import's identification reads.
const PRUNE_PROBES: usize = 8;

/// How large a forget's or a prune's answer may grow (H2-8). Checked before anything commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnswerLimits {
    /// The serialized answer of one forget, or of a whole prune, in bytes.
    pub bytes: usize,
    /// The gone checkouts one prune may handle.
    pub prune_rows: usize,
}

impl Default for AnswerLimits {
    fn default() -> AnswerLimits {
        AnswerLimits {
            bytes: ANSWER_BYTES,
            prune_rows: PRUNE_ROWS,
        }
    }
}

/// `PRUNE_DEADLINE`; `HOSTLER_TEST_PRUNE_DEADLINE_MS` in debug builds.
fn prune_deadline() -> std::time::Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("HOSTLER_TEST_PRUNE_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    PRUNE_DEADLINE
}

/// What `workspace.lookup` reads from the checkout, off the lock.
struct LookupPrep {
    root: std::path::PathBuf,
    git_dir: std::path::PathBuf,
    /// The common dir as the store records projects.
    common: String,
    identity: Option<String>,
    file: Option<IdFile>,
}

/// What one forget may take: its answer's bytes, and a prune's deadline (HR-10).
#[derive(Clone, Copy, Debug)]
struct Bound {
    budget: usize,
    deadline: Option<std::time::Instant>,
}

/// A forget's store step, as `forget_workspace` and `prune_workspaces` read it.
#[derive(Debug)]
enum Committed {
    Forgotten(WorkspaceForgotten),
    /// Each live item, named.
    Refused(Vec<String>),
    /// An agent's forget (no person) found the path no longer known to be gone at commit.
    NotGone,
    /// The row changed, or was forgotten, since it was read.
    Changed,
    /// The answer would be this many bytes, over the budget; nothing was changed.
    TooLarge(usize),
    /// The prune's deadline passed; nothing was changed.
    TooLate,
}

/// `workspace.lookup`: the registered workspace this checkout is, or `None` for an unregistered,
/// copied, stale or forgotten checkout. It runs `resolve`'s identification and writes nothing:
/// no project, no workspace row, no id file, no declaration (`workspace::look_up`).
pub async fn lookup_workspace(
    claims: &tokio::sync::Mutex<ClaimsEngine>,
    q: WorkspaceLookupQuery,
) -> Result<WorkspaceLookup, HostlerError> {
    if q.root.len() > MAX_PATH_BYTES {
        return Err(bad_request(format!(
            "a workspace path is at most {MAX_PATH_BYTES} bytes"
        )));
    }
    let root = q.root.clone();
    let prep = off_lock(&root, CHECKOUT_LIMIT, move || prepare_lookup(q))
        .await
        .ok_or_else(|| slow_checkout(&root))??;
    let workspace = match prep {
        Some(prep) => claims.lock().await.lookup_step(&prep)?,
        None => None,
    };
    Ok(WorkspaceLookup { workspace })
}

/// One checkout identified from its root alone, with `workspace.lookup`'s rules and bounds (the
/// import's step, P8a H1c-8): the checkout's own project, its id file, the store row. `Some`
/// with the row and the checkout's git dir (as the store spells it) only where lookup would
/// answer the workspace; `None` where lookup gives `null`; an error (with its reason) where the
/// checkout cannot be read in time or is not a checkout. Writes nothing.
///
/// `limit` (at most `CHECKOUT_LIMIT`) bounds the filesystem read; on expiry the key is marked
/// as still running (`off_lock`), so a retry never starts a second read of a hung path.
/// `slot` is held by the read itself until its filesystem call returns, also past `limit`
/// (H1c-2-6: a caller's worker budget counts reads still running).
pub async fn identify_checkout(
    claims: &tokio::sync::Mutex<ClaimsEngine>,
    root: String,
    limit: std::time::Duration,
    slot: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Result<Option<(WorkspaceInfo, String)>, HostlerError> {
    if root.len() > MAX_PATH_BYTES {
        return Err(bad_request(format!(
            "a workspace path is at most {MAX_PATH_BYTES} bytes"
        )));
    }
    let key = root.clone();
    let limit = limit.min(CHECKOUT_LIMIT);
    let prep = off_lock(&key, limit, move || {
        let _slot = slot;
        prepare_identify(&root)
    })
    .await
    .ok_or_else(|| slow_checkout(&key))??;
    let Some(prep) = prep else {
        return Ok(None);
    };
    let git_dir = display_path(&prep.git_dir);
    let found = claims.lock().await.lookup_step(&prep)?;
    Ok(found.map(|info| (info, git_dir)))
}

/// `prepare_lookup` without a caller's project: the checkout's own common dir is its project.
/// Debug builds: `HOSTLER_TEST_PATH_PROBE_BLOCK=<text>` makes it hang for a path containing it,
/// like a dead network mount.
fn prepare_identify(root: &str) -> Result<Option<LookupPrep>, HostlerError> {
    #[cfg(debug_assertions)]
    {
        // `HOSTLER_TEST_PROBE_LOG=<file>`: one line per read started (H1c-2-6's count).
        if let Some(log) = std::env::var_os("HOSTLER_TEST_PROBE_LOG") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log)
            {
                // One write per line: concurrent reads never interleave their lines.
                let _ = f.write_all(format!("{root}\n").as_bytes());
            }
        }
        if let Ok(text) = std::env::var("HOSTLER_TEST_PATH_PROBE_BLOCK")
            && !text.is_empty()
            && root.contains(&text)
        {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
    let Some((checkout, git_dir)) = workspace::git_dir_for_lookup(Path::new(root))? else {
        return Ok(None);
    };
    Ok(Some(LookupPrep {
        file: workspace::read_id_file(&git_dir),
        identity: workspace::dir_identity(&checkout.common_dir),
        common: display_path(&checkout.common_dir),
        root: checkout.workspace_root,
        git_dir,
    }))
}

/// The checkout facts, off the lock. `None` for a copied worktree (its back-pointer names
/// another checkout).
fn prepare_lookup(q: WorkspaceLookupQuery) -> Result<Option<LookupPrep>, HostlerError> {
    let Some((checkout, git_dir)) = workspace::git_dir_for_lookup(Path::new(&q.root))? else {
        return Ok(None);
    };
    let common = display_path(&checkout.common_dir);
    let claimed = std::fs::canonicalize(&q.project.common_dir)
        .map(|d| display_path(&d))
        .ok();
    if claimed.as_deref() != Some(common.as_str()) {
        return Err(bad_request(format!(
            "the project's git directory is not this checkout's ({common})"
        )));
    }
    Ok(Some(LookupPrep {
        file: workspace::read_id_file(&git_dir),
        identity: workspace::dir_identity(&checkout.common_dir),
        root: checkout.workspace_root,
        git_dir,
        common,
    }))
}

/// `workspace.forget`: forgets one workspace in one store transaction, or refuses, naming each
/// live item (a lease, a hold, a waiting request, a takeover in progress, a mapped agent-device
/// session, a device end still being checked; a reservation unless `drop_reservations`).
///
/// - `expect_id` names the workspace; `target` is that id or the workspace's absolute path.
/// - The path is probed off the lock. Only a path positively known to be gone may be forgotten
///   without a person; a path that exists, cannot be read, or cannot be told (`Unknown`) needs
///   `person: true` (`PermissionDenied` otherwise).
/// - At commit, under the lock, the row's id, path and git dir are rechecked, and an agent's
///   forget probes the path again (bounded): it must still be gone.
pub async fn forget_workspace(
    claims: &tokio::sync::Mutex<ClaimsEngine>,
    f: WorkspaceForget,
) -> Result<WorkspaceForgotten, HostlerError> {
    let command = format!("workspace forget {} --expect-id {}", f.target, f.expect_id);
    let row = claims.lock().await.forget_row(&f.target, &f.expect_id)?;
    let gone = probe_checkout(&row.path, row.root_dev).await == PathState::Gone;
    if !gone && !f.person {
        return Err(person_required_for(&command, &row));
    }
    let agent = !f.person;
    let mut engine = claims.lock().await;
    let budget = engine.workspace_answer.bytes;
    match engine.forget_commit(
        &row,
        &row.project_id,
        f.drop_reservations,
        agent,
        false,
        Bound {
            budget,
            deadline: None,
        },
    )? {
        Committed::Forgotten(forgotten) => Ok(forgotten),
        Committed::Refused(live) => Err(in_use(&row, live)),
        Committed::NotGone => Err(person_required_for(&command, &row)),
        Committed::Changed => Err(bad_request(format!(
            "workspace {} changed while it was checked (resolved again, or forgotten); look at \
             `hostler workspace list` and run the command again",
            row.id
        ))),
        Committed::TooLarge(bytes) => Err(bad_request(format!(
            "the answer to forgetting workspace {} would take {bytes} bytes, more than the \
             {budget} one answer may carry; nothing was changed",
            row.id
        ))),
        // A single forget has no deadline of its own.
        Committed::TooLate => unreachable!("no deadline was given"),
    }
}

/// The person refusal of a forget, naming the workspace it selected (P8a H1c-7): `details`
/// gains `workspace_id` and `path` (the stored path), so the CLI asks the person about exactly
/// that checkout and binds its retry to that pair.
fn person_required_for(command: &str, row: &WorkspaceRow) -> HostlerError {
    let mut e = person_required(command);
    e.details["workspace_id"] = json!(row.id);
    e.details["path"] = json!(row.path);
    e
}

/// `workspace.prune`: forgets the given project's workspaces whose path is positively known to
/// be gone, each under the rules of `forget_workspace` (never forced, never dropping a
/// reservation); refusals are listed. A path that exists, cannot be read or cannot be told is
/// skipped. Only that project's workspaces are looked at, and only when its directory is proven
/// its own (H2-2-2). `dry_run` lists what it would forget and refuse, and changes nothing. The
/// answer stays within the answer budget: what does not fit is not pruned and is counted in a
/// last entry, "N more gone checkouts were not pruned; run prune again" (`prune_pass`).
pub async fn prune_workspaces(
    claims: &tokio::sync::Mutex<ClaimsEngine>,
    p: WorkspacePrune,
) -> Result<WorkspacePruneOutcome, HostlerError> {
    // HR2-6: the clock starts before the first await, so a queue at the claims lock counts too.
    let deadline = std::time::Instant::now() + prune_deadline();
    prune_workspaces_by(claims, p, deadline).await
}

/// `prune_workspaces` with its absolute deadline given (tests give a short one). Every wait,
/// the claims lock's included, ends at it; past it nothing more commits and the answer is what
/// was done, ended by a trailer.
pub async fn prune_workspaces_by(
    claims: &tokio::sync::Mutex<ClaimsEngine>,
    p: WorkspacePrune,
    deadline: std::time::Instant,
) -> Result<WorkspacePruneOutcome, HostlerError> {
    let started = std::time::Instant::now();
    let dir = p.project.common_dir.clone();
    if dir.len() > MAX_PATH_BYTES {
        return Err(bad_request(format!(
            "a project path is at most {MAX_PATH_BYTES} bytes"
        )));
    }
    // H2-6: the project is the one whose directory is still this directory (its identity), as
    // `workspace.lookup` selects it; a new repository at a reused path selects nothing.
    let until = tokio::time::Instant::from_std(deadline);
    let out_of_time = || WorkspacePruneOutcome {
        dry_run: p.dry_run,
        forgotten: Vec::new(),
        refused: vec![WorkspacePruneRefusal {
            workspace_id: String::new(),
            path: String::new(),
            reason: "prune ran out of time before it could look at the checkouts; nothing was \
                     pruned; run prune again"
                .into(),
        }],
    };
    let Ok(engine) = tokio::time::timeout_at(until, claims.lock()).await else {
        return Ok(out_of_time());
    };
    let limits = engine.workspace_answer;
    drop(engine);
    let left = |cap: std::time::Duration| {
        cap.min(deadline.saturating_duration_since(std::time::Instant::now()))
    };
    let asked = dir.clone();
    let (common, identity) = off_lock(&dir, left(CHECKOUT_LIMIT), move || {
        std::fs::canonicalize(&asked).map(|d| (display_path(&d), workspace::dir_identity(&d)))
    })
    .await
    .ok_or_else(|| slow_checkout(&dir))?
    .map_err(|_| bad_request(format!("{dir} is not a project's git directory")))?;
    let (project_id, rows) = {
        let Ok(engine) = tokio::time::timeout_at(until, claims.lock()).await else {
            return Ok(out_of_time());
        };
        let Some(project) = engine
            .store
            .project_for_lookup(&common, identity.as_deref())
            .map_err(internal)?
        else {
            return Err(bad_request(format!(
                "no project is registered at {common} (or the repository there now is another \
                 one; run a hostler command in it first)"
            )));
        };
        // H2-2-2: a prune deletes, so the directory must be proven this project's: both its
        // recorded identity and the one read now must be there (a mismatch selected nothing
        // above). A project re-pointed by a moved checkout's id has none until it is resolved at
        // its new place.
        let recorded = engine
            .store
            .project_dir_identity(&project.id)
            .map_err(internal)?;
        if recorded.is_none() || identity.is_none() {
            return Err(bad_request(format!(
                "{common} cannot be confirmed as the directory of project {}: its recorded \
                 identity is missing (the project moved and was not resolved at its new place \
                 since) or the directory's cannot be read; nothing was changed. Run any hostler \
                 command in the project once, or forget the workspaces by id (`hostler workspace \
                 forget <id> --expect-id <id>`)",
                project.name
            )));
        }
        let rows = engine
            .store
            .workspaces_of_project(&project.id)
            .map_err(internal)?;
        (project.id, rows)
    };
    // HR-10: the probes run side by side, at most `PRUNE_PROBES` at a time, within the first
    // two thirds of the deadline (the rest is the commits'): none starts past that and each is
    // bounded by what is left of it; one not answered in time is unknown (not pruned).
    let probes_by = started + deadline.saturating_duration_since(started) * 2 / 3;
    let left = |cap: std::time::Duration| {
        cap.min(probes_by.saturating_duration_since(std::time::Instant::now()))
    };
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(PRUNE_PROBES));
    let until = tokio::time::Instant::from_std(probes_by);
    let states = futures_util::future::join_all(rows.iter().map(|row| {
        let slots = slots.clone();
        let (path, dev) = (row.path.clone(), row.root_dev);
        async move {
            let Ok(Ok(_slot)) = tokio::time::timeout_at(until, slots.acquire_owned()).await else {
                return PathState::Unknown;
            };
            let bound = left(CHECKOUT_LIMIT);
            if bound.is_zero() {
                return PathState::Unknown;
            }
            let probed = path.clone();
            off_lock(&path, bound, move || probe_path(&probed, dev))
                .await
                .unwrap_or(PathState::Unknown)
        }
    }))
    .await;
    let gone: Vec<WorkspaceRow> = rows
        .into_iter()
        .zip(states)
        .filter(|(_, state)| *state == PathState::Gone)
        .map(|(row, _)| row)
        .collect();
    if gone.len() > limits.prune_rows {
        return Err(bad_request(format!(
            "{} checkouts of this project are gone; one prune forgets at most {}; nothing was \
             changed; forget some of them by id (`hostler workspace forget <id> --expect-id \
             <id>`), then prune again",
            gone.len(),
            limits.prune_rows
        )));
    }
    prune_pass(
        claims,
        &gone,
        &project_id,
        p.dry_run,
        limits.bytes,
        deadline,
    )
    .await
}

/// The entry that ends a prune answer that could not list everything (H2-2-1): one refusal
/// with no workspace, counting the gone checkouts neither forgotten nor listed.
fn trailer(n: usize) -> WorkspacePruneRefusal {
    WorkspacePruneRefusal {
        workspace_id: String::new(),
        path: String::new(),
        reason: format!("{n} more gone checkouts were not pruned; run prune again"),
    }
}

/// Prune's one pass, the same for a preview (`dry_run`, each forget rolled back) and a real run
/// (H2-2-1). The answer bounds itself as it grows, so what is committed is exactly what is
/// reported and the encoded answer never exceeds `budget`:
/// - the envelope and the largest possible trailer are reserved up front;
/// - every entry costs its exact serialized length plus one separator;
/// - a forget commits only when its own success entry fits what is left (checked inside its
///   transaction, before commit); at the first one that does not, the pass stops and commits
///   nothing more;
/// - a refusal is listed only when it fits;
/// - at the deadline (HR-10: checked before each forget, and inside its transaction just before
///   commit) the pass stops the same way;
/// - whatever was neither forgotten nor listed is counted in one trailer.
async fn prune_pass(
    claims: &tokio::sync::Mutex<ClaimsEngine>,
    gone: &[WorkspaceRow],
    project_id: &str,
    dry_run: bool,
    budget: usize,
    deadline: std::time::Instant,
) -> Result<WorkspacePruneOutcome, HostlerError> {
    let mut outcome = WorkspacePruneOutcome {
        dry_run,
        forgotten: Vec::new(),
        refused: Vec::new(),
    };
    let mut used = answer_bytes(&outcome) + answer_bytes(&trailer(gone.len())) + 1;
    if used > budget {
        return Err(bad_request(format!(
            "a prune answer of at most {budget} bytes cannot hold its own envelope; nothing was \
             changed"
        )));
    }
    let mut unlisted = 0;
    for (index, row) in gone.iter().enumerate() {
        let left = budget - used;
        let until = tokio::time::Instant::from_std(deadline);
        let engine = match tokio::time::timeout_at(until, claims.lock()).await {
            Ok(engine) if std::time::Instant::now() < deadline => Some(engine),
            _ => None,
        };
        let Some(mut engine) = engine else {
            unlisted += gone.len() - index;
            break;
        };
        let committed = engine.forget_commit(
            row,
            project_id,
            false,
            true,
            dry_run,
            Bound {
                budget: left.saturating_sub(1),
                deadline: Some(deadline),
            },
        )?;
        drop(engine);
        let reason = match committed {
            Committed::Forgotten(forgotten) => {
                used += answer_bytes(&forgotten) + 1;
                outcome.forgotten.push(forgotten);
                continue;
            }
            // The rest is not tried: nothing more commits.
            Committed::TooLarge(_) | Committed::TooLate => {
                unlisted += gone.len() - index;
                break;
            }
            // Back meanwhile: no longer known to be gone, so not pruned.
            Committed::NotGone => continue,
            Committed::Refused(live) => live.join("; "),
            Committed::Changed => "its record changed while prune ran; run prune again".into(),
        };
        let refusal = WorkspacePruneRefusal {
            workspace_id: row.id.clone(),
            path: row.path.clone(),
            reason: clip(reason, REASON_BYTES),
        };
        let cost = answer_bytes(&refusal) + 1;
        if used + cost <= budget {
            used += cost;
            outcome.refused.push(refusal);
        } else {
            unlisted += 1;
        }
    }
    if unlisted > 0 {
        outcome.refused.push(trailer(unlisted));
    }
    Ok(outcome)
}

/// The serialized size of an answer.
fn answer_bytes<T: serde::Serialize>(answer: &T) -> usize {
    serde_json::to_vec(answer).map_or(usize::MAX, |v| v.len())
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn clip(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max.saturating_sub(3);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("...");
    }
    text
}

/// A path as a forget target compares (H2-7): the display form (no Windows verbatim prefix),
/// `/` as the only separator on Windows, and no trailing separator except at a root. Case is
/// kept: another spelling may be another directory (a case-sensitive folder on Windows), so a
/// caller that cannot give the stored spelling gives the id.
fn target_form(path: &str) -> String {
    let mut shown = display_path(Path::new(path));
    if cfg!(windows) {
        shown = shown.replace('\\', "/");
    }
    while shown.len() > 1
        && shown.ends_with('/')
        && !(shown.len() == 3 && shown.as_bytes()[1] == b':')
    {
        shown.pop();
    }
    shown
}

/// The refusal of a forget while the workspace is in use.
fn in_use(row: &WorkspaceRow, live: Vec<String>) -> HostlerError {
    HostlerError {
        code: ErrorCode::ResourceInUse,
        message: format!(
            "workspace {} ({}) cannot be forgotten while it is in use: {}",
            row.path,
            row.id,
            live.join("; ")
        ),
        details: json!({ "workspace_id": row.id, "path": row.path, "live": live }),
        recovery: Some("hostler status".into()),
    }
}

impl ClaimsEngine {
    /// `workspace.lookup`'s store step: reads only.
    fn lookup_step(&self, prep: &LookupPrep) -> Result<Option<WorkspaceInfo>, HostlerError> {
        let Some(file) = &prep.file else {
            return Ok(None);
        };
        let project = self
            .store
            .project_for_lookup(&prep.common, prep.identity.as_deref())
            .map_err(internal)?;
        let forgotten = self.store.is_forgotten(&file.id).map_err(internal)?;
        let row = self.store.workspace(&file.id).map_err(internal)?;
        let known = row.as_ref().map(|r| Known {
            id: r.id.clone(),
            project_id: r.project_id.clone(),
            path: r.path.clone(),
            git_dir: r.git_dir.clone(),
            project_dir_exists: true,
        });
        let id = workspace::look_up(
            Some(file),
            &prep.root,
            &prep.git_dir,
            project.as_ref().map(|p| p.id.as_str()),
            known.as_ref(),
            forgotten,
        );
        Ok(match (id, row) {
            (Some(_), Some(row)) => Some(WorkspaceInfo {
                id: row.id,
                project_id: row.project_id,
                path: row.path,
                outcome: WorkspaceOutcome::Known,
                project_repointed: false,
                note: None,
                last_seen_ms: row.last_seen_ms,
            }),
            _ => None,
        })
    }

    /// The row a forget names: `expect_id`'s, with `target` that id or the row's path, spelled
    /// as stored (`target_form`). A path that two or more registered rows share is refused
    /// outright (H2-4): the caller names the row by its id.
    fn forget_row(&self, target: &str, expect_id: &str) -> Result<WorkspaceRow, HostlerError> {
        if target.len() > MAX_PATH_BYTES {
            return Err(bad_request(format!(
                "a workspace path is at most {MAX_PATH_BYTES} bytes"
            )));
        }
        let by_path = target != expect_id;
        if by_path && !Path::new(target).is_absolute() {
            return Err(bad_request(format!(
                "{target} is neither the workspace's absolute path nor its id {expect_id}"
            )));
        }
        if by_path {
            let form = target_form(target);
            let at = self
                .store
                .workspaces()
                .map_err(internal)?
                .into_iter()
                .filter(|r| target_form(&r.path) == form)
                .count();
            if at > 1 {
                // P8a H1c (shared path): the id helps only once that path is gone; for a
                // present one it would loop (a person's retry names the path again).
                return Err(bad_request(format!(
                    "{at} workspaces are registered at {target}; name the one to forget by its \
                     id once nothing is at {target} any more: hostler workspace forget <id> \
                     --expect-id <id> (hostler workspace list --json shows them). While a \
                     checkout is there, a person first runs `hostler workspace` in the moved \
                     checkout at its own path, so that no two workspaces share {target}, or \
                     waits until {target} is gone"
                )));
            }
        }
        let row = match self.store.workspace(expect_id).map_err(internal)? {
            Some(row) => row,
            None if self.store.is_forgotten(expect_id).map_err(internal)? => {
                return Err(bad_request(format!(
                    "workspace {expect_id} was already forgotten"
                )));
            }
            None => {
                return Err(bad_request(format!(
                    "unknown workspace {expect_id}; `hostler workspace list` shows the \
                     registered ones"
                )));
            }
        };
        if by_path && target_form(&row.path) != target_form(target) {
            return Err(bad_request(format!(
                "{target} is not the path of workspace {} (its path is {}); give the path as \
                 stored, or the id",
                row.id, row.path
            )));
        }
        Ok(row)
    }

    /// The forget checks (P8a): everything of `workspace_id` that refuses its forget, each
    /// named, and its reservations (which refuse it too unless they are dropped). Read under
    /// the claims lock from a fresh collection of the sources:
    /// - its claims: leases, holds and reservations;
    /// - its waiting requests;
    /// - a takeover it has in progress;
    /// - the session and freshness items (`session_items`).
    pub(crate) fn forget_checks(
        &mut self,
        workspace_id: &str,
    ) -> Result<(Vec<String>, Vec<Claim>), HostlerError> {
        let sources = self.refresh_sources();
        let data = self.load()?;
        let registry = self.store.workspaces().map_err(internal)?;
        let display = |r: &ResourceId| info_for(r, &data.catalog).display;
        let mut live = Vec::new();
        let mut reservations = Vec::new();
        for c in data
            .claims
            .iter()
            .filter(|c| c.workspace.id == workspace_id)
        {
            match c.kind {
                ClaimKind::Lease => live.push(match &c.holder {
                    Some(holder) => {
                        format!("a lease on {} (pid {})", c.resource.display, holder.pid)
                    }
                    None => format!("a lease on {}", c.resource.display),
                }),
                ClaimKind::Hold => live.push(format!("a hold on {}", c.resource.display)),
                ClaimKind::Reservation => reservations.push(c.clone()),
            }
        }
        for p in data
            .pending
            .iter()
            .filter(|p| p.workspace_id == workspace_id)
        {
            live.push(match &p.selector {
                Selector::Exact { resource } => {
                    format!("a waiting request for {}", display(resource))
                }
                Selector::Any { kind, .. } => format!(
                    "a waiting request for any {}",
                    serde_json::to_value(kind)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default()
                ),
            });
        }
        let now = self.now();
        for plan in self
            .plans
            .iter()
            .filter(|p| p.expires_at_ms > now && p.request.workspace_id == workspace_id)
        {
            live.push(format!(
                "a takeover of {} in progress",
                display(&plan.resource)
            ));
        }
        live.extend(self.session_items(workspace_id, &sources, &registry));
        live.sort();
        reservations.sort_by(|a, b| a.resource.display.cmp(&b.resource.display));
        Ok((live, reservations))
    }

    /// What of the foreign sources refuses a forget of `workspace_id`, each named. Run before the
    /// transaction and again inside it, just before commit (H2-3), from a fresh collection and
    /// the registry as it is then:
    /// - a session whose path `workspace_id` could own: the only owner, or one of the rows tied
    ///   at the deepest path (H2-4: the registry's order must not decide);
    /// - a device end not yet verified by a good read, of this workspace or of an unknown one
    ///   (H2-2: a seized or forced end records none);
    /// - a source that cannot be read now, with its reason, or that has not finished its first
    ///   good read since the service started (H2-1).
    fn session_items(
        &self,
        workspace_id: &str,
        sources: &Sources,
        registry: &[WorkspaceRow],
    ) -> Vec<String> {
        let display = |r: &ResourceId| info_for(r, &sources.catalog).display;
        let ws: Vec<(String, String)> = registry
            .iter()
            .map(|w| (w.id.clone(), w.path.clone()))
            .collect();
        let mut items = Vec::new();
        for f in &sources.foreign {
            let Some(path) = f.workspace_path.as_deref() else {
                // HR-3, HR2-2: the path no longer canonicalizes (its checkout was removed under
                // the live session). Every row at or above the reported path, or the last
                // canonical path a read gave the session, may be its owner.
                let stop_path = |key: &str| {
                    f.stop
                        .as_ref()
                        .and_then(|stop| stop.get(key))
                        .and_then(|v| v.as_str())
                };
                let reported = stop_path(REPORTED_WORKSPACE);
                let owned = [reported, stop_path(LAST_WORKSPACE)]
                    .into_iter()
                    .flatten()
                    .any(|path| {
                        workspace_match::literal_owners(&ws, path, cfg!(windows))
                            .contains(&workspace_id)
                    });
                if owned {
                    let reported = reported.or(stop_path(LAST_WORKSPACE)).unwrap_or_default();
                    items.push(format!(
                        "a session of {} on {} (reported in {reported}, which no longer \
                         resolves; it may be this workspace's)",
                        f.source,
                        display(&f.resource)
                    ));
                }
                continue;
            };
            let owners = workspace_match::candidate_owners(&ws, path, cfg!(windows));
            if !owners.contains(&workspace_id) {
                continue;
            }
            items.push(match owners.len() {
                1 => format!("a session of {} on {}", f.source, display(&f.resource)),
                n => format!(
                    "a session of {} on {} (its checkout cannot be told apart from {} other \
                     registered workspace(s) at the same path)",
                    f.source,
                    display(&f.resource),
                    n - 1
                ),
            });
        }
        let unverified = |seq: u64| match sources.freshness {
            Freshness::NotTracked => false,
            Freshness::NotYet => true,
            Freshness::Since(read) => seq > read,
        };
        for end in self
            .device_ends
            .values()
            .filter(|e| !e.forgotten && unverified(e.seq))
        {
            match end.workspace_id.as_deref() {
                Some(id) if id == workspace_id => items.push(format!(
                    "{} is being checked: its last claim end waits for a fresh agent-device read",
                    display(&end.resource)
                )),
                None => items.push(format!(
                    "{} is being checked: its last claim end (a takeover or a forced release) \
                     waits for a fresh agent-device read, and until then whose session it is \
                     cannot be told",
                    display(&end.resource)
                )),
                Some(_) => {}
            }
        }
        match (&sources.unreadable, sources.freshness) {
            (Some(why), _) => items.push(format!(
                "agent-device's sessions cannot be read now ({why}), so this workspace's \
                 sessions cannot be seen gone"
            )),
            (None, Freshness::NotYet) => items.push(
                "agent-device has not finished its first read since the service started, so \
                 this workspace's sessions cannot be seen gone yet"
                    .into(),
            ),
            _ => {}
        }
        items.sort();
        items
    }

    /// One forget's checks and store transaction, under one hold of the lock. `project_id`: the
    /// project the row was selected under (rechecked at commit). `agent`: no person confirmed it,
    /// so the path must still be known to be gone at commit. `budget`: the largest answer, in
    /// bytes. The last checks run inside the transaction, after the write lock is taken and just
    /// before commit (`Store::forget_workspace`'s `final_check`): the agent's probe, then the
    /// sessions and freshness from a fresh collection, then the answer's size.
    fn forget_commit(
        &mut self,
        row: &WorkspaceRow,
        project_id: &str,
        drop_reservations: bool,
        agent: bool,
        dry_run: bool,
        bound: Bound,
    ) -> Result<Committed, HostlerError> {
        let Bound { budget, deadline } = bound;
        let (mut live, reservations) = self.forget_checks(&row.id)?;
        if !drop_reservations {
            live.extend(reservations.iter().map(|c| {
                format!(
                    "a reservation of {} (a person may drop it with --drop-reservations)",
                    c.resource.display
                )
            }));
        }
        if !live.is_empty() {
            return Ok(Committed::Refused(live));
        }
        let drop: Vec<String> = reservations.iter().map(|c| c.id.clone()).collect();
        let dropped_resources: Vec<ResourceId> =
            reservations.iter().map(|c| c.resource.id.clone()).collect();
        let final_check = |r: &WorkspaceRow,
                           released: &[RangeAllocation]|
         -> anyhow::Result<Option<ForgetStored>> {
            let left = || deadline.map(|d| d.saturating_duration_since(std::time::Instant::now()));
            if left().is_some_and(|left| left.is_zero()) {
                return Ok(Some(ForgetStored::TooLate));
            }
            if agent {
                // `probe_checkout`'s rule (`probe_path`), synchronously: the transaction is open
                // and the claims lock held, so the bound is the short one `resolve_step` uses,
                // and never past a prune's deadline (HR-10).
                let (path, dev) = (r.path.clone(), r.root_dev);
                let bound = left().map_or(OLD_PATH_LIMIT, |left| left.min(OLD_PATH_LIMIT));
                if bounded(&r.path, bound, move || probe_path(&path, dev)) != Some(PathState::Gone)
                {
                    return Ok(Some(ForgetStored::NotGone));
                }
            }
            // The row is still registered here, so a session in it still maps to it.
            let sources = self.refresh_sources();
            let registry = self.store.workspaces()?;
            let items = self.session_items(&r.id, &sources, &registry);
            if !items.is_empty() {
                return Ok(Some(ForgetStored::Live(items)));
            }
            let bytes = answer_bytes(&WorkspaceForgotten {
                workspace_id: r.id.clone(),
                path: r.path.clone(),
                dropped_reservations: dropped_resources.clone(),
                released: released.to_vec(),
            });
            if bytes > budget {
                return Ok(Some(ForgetStored::TooLarge(bytes)));
            }
            // The last thing before commit.
            Ok(left()
                .is_some_and(|left| left.is_zero())
                .then_some(ForgetStored::TooLate))
        };
        let stored = self
            .store
            .forget_workspace(
                &ForgetCommit {
                    id: &row.id,
                    path: &row.path,
                    git_dir: &row.git_dir,
                    project_id,
                    drop_reservations: &drop,
                    dry_run,
                    now_ms: self.now(),
                },
                &final_check,
            )
            .map_err(internal)?;
        let (forgotten, dropped, released) = match stored {
            ForgetStored::Forgotten {
                row,
                dropped,
                released,
            } => (row, dropped, released),
            ForgetStored::Changed => return Ok(Committed::Changed),
            ForgetStored::NotGone => return Ok(Committed::NotGone),
            ForgetStored::TooLarge(bytes) => return Ok(Committed::TooLarge(bytes)),
            ForgetStored::TooLate => return Ok(Committed::TooLate),
            ForgetStored::Live(live) => return Ok(Committed::Refused(live)),
        };
        let dropped: Vec<Claim> = reservations
            .into_iter()
            .filter(|c| dropped.contains(&c.id))
            .collect();
        if !dry_run {
            self.events.mark_projects_dirty();
            if !dropped.is_empty() {
                // As `end_claims` does for every claim end on a device (L52).
                self.record_device_ends(&dropped, EndReason::Released);
                self.publish();
                self.settle(&no_heavy());
            }
        }
        Ok(Committed::Forgotten(WorkspaceForgotten {
            workspace_id: forgotten.id,
            path: forgotten.path,
            dropped_reservations: dropped.into_iter().map(|c| c.resource.id).collect(),
            released,
        }))
    }
}

impl ClaimsEngine {
    /// Sets how large a forget's or a prune's answer may grow (H2-8; tests use small limits).
    pub fn set_answer_limits(&mut self, limits: AnswerLimits) {
        self.workspace_answer = limits;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::{prepare, resolve_workspace};
    use super::*;
    use crate::contract::claims::WorkspaceResolve;
    use crate::contract::secrets::ProjectRef;
    use crate::heavy::engine::SystemClock;
    use crate::procs::fake::FakeTable;
    use crate::store::Store;
    use crate::workspace::{Identification, read_id_file, write_id_file};

    /// H2-9: a resolve reads an id file whose id has no row; meanwhile another checkout registers
    /// that id and it is forgotten. Both of the resolve's row reads see no row, so only the
    /// tombstone check in `record_step` keeps the id from coming back. The next resolve gives a
    /// new id and rewrites the file.
    #[test]
    fn a_forget_between_the_resolve_steps_never_brings_the_id_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        write_id_file(
            &root.join(".git"),
            &IdFile {
                id: id.clone(),
                path: display_path(&root),
            },
        )
        .unwrap();
        let mut engine = ClaimsEngine::new(
            Store::open_in_memory().unwrap(),
            Arc::new(FakeTable::new("b1")),
            Arc::new(SystemClock),
            Vec::new(),
            Vec::new(),
            crate::service::events::EventBus::new(16),
        );
        let resolve = || WorkspaceResolve {
            project: ProjectRef {
                common_dir: display_path(&root.join(".git")),
                name: "app".into(),
            },
            root: display_path(&root),
            declared: None,
        };
        let prep = prepare(resolve()).unwrap();
        let file = read_id_file(&prep.git_dir);
        let resolved = engine.resolve_step(&prep, file.as_ref()).unwrap();
        assert!(resolved.row.is_none());
        assert_eq!(resolved.forgotten_id, None);

        // Another checkout registers the id; it is forgotten.
        let project = resolved.project_id.clone();
        engine
            .store
            .upsert_workspace(&id, &project, "/elsewhere", "/elsewhere/.git", 1)
            .unwrap();
        let stored = engine
            .store
            .forget_workspace(
                &ForgetCommit {
                    id: &id,
                    path: "/elsewhere",
                    git_dir: "/elsewhere/.git",
                    project_id: &project,
                    drop_reservations: &[],
                    dry_run: false,
                    now_ms: 2,
                },
                &|_, _| Ok(None),
            )
            .unwrap();
        assert!(matches!(stored, ForgetStored::Forgotten { .. }));

        let identification = workspace::identify(
            file.as_ref(),
            &prep.root,
            &prep.git_dir,
            &project,
            &|_| None,
            &|_| false,
        );
        assert!(matches!(&identification, Identification::Keep { id: kept, .. } if *kept == id));
        assert_eq!(
            engine
                .record_step(&prep, resolved, &identification)
                .unwrap(),
            None
        );
        assert_eq!(engine.store.workspace(&id).unwrap(), None);

        let claims = tokio::sync::Mutex::new(engine);
        let info = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(resolve_workspace(&claims, resolve()))
            .unwrap();
        assert_ne!(info.id, id);
        assert_eq!(info.outcome, WorkspaceOutcome::Reidentified);
        assert_eq!(
            read_id_file(&root.join(".git")).map(|f| f.id),
            Some(info.id)
        );
        assert_eq!(claims.into_inner().store.workspace(&id).unwrap(), None);
    }
}
