//! `hostler ranges …` (P8a H1c, plan "Design / Ranges"): this workspace's per-checkout values
//! (Metro ports, number blocks), every allocation, the person's pools and the one-time import.
//!
//! - `hostler ranges` is a read: it looks the workspace up (`workspace.lookup`, never
//!   registering it) and sends this checkout's `[ranges]`; `ranges ensure` registers the
//!   checkout and allocates them.
//! - `pool define`, `pool set`, `import` and `import --undo` are a person's: the person flag is
//!   set only after the terminal check and a typed confirmation; without a terminal they say
//!   "A person runs this; an agent asks the operator." The service refuses them without it.
//! - `reassign` is an agent's only with the operator's explicit permission, and says so.
//!
//! Every string the service or a manifest reported is sanitized before it reaches a terminal.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use serde_json::json;

use crate::cli::output::{errln, outln};
use crate::cli::secrets::{PERSON_ONLY, call};
use crate::cli::tty::Tty;
use crate::contract::claims::WorkspaceInfo;
use crate::contract::ranges::{
    RangeAllocation, RangeImportManifest, RangeImportRecord, RangePool, RangePoolDefine,
    RangePoolDefinition, RangePoolKind, RangePoolOutcome, RangePoolSet, RangeReassignOutcome,
    RangeRun, RangeSlotValue, RangesEnsure, RangesImport, RangesImportUndo, RangesReassign,
    RangesShow, RangesView,
};
use crate::contract::wire::Request;
use crate::contract::{ErrorCode, HostlerError};
use crate::project::Current;
use crate::secrets::sanitize_for_terminal;

/// The sentence `reassign` prints (plan "Design / Ranges", P-18).
pub(crate) const REASSIGN_PERMISSION: &str =
    "An agent runs `hostler ranges reassign` only with the operator's explicit permission.";

/// What a reassign means for installed apps.
const REBUILD: &str =
    "Installed Debug apps built with the old values must be rebuilt to use the new ones.";

/// The largest manifest `ranges import` reads (the request limit is 8 MiB).
const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct RangesArgs {
    #[command(subcommand)]
    pub command: Option<RangesCommand>,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum RangesCommand {
    /// Allocate this checkout's declared ranges (registers the checkout; an identical retry
    /// changes nothing).
    Ensure {
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// Every allocation on this machine, with its workspace.
    List {
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// Retire one range's values and give new ones (installed Debug apps must be rebuilt).
    #[command(after_help = REASSIGN_PERMISSION)]
    Reassign {
        /// The range, as `hostler.toml` names it.
        range: String,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// The machine's pools (person-only).
    #[command(subcommand)]
    Pool(PoolCommand),
    /// The one-time import of another tool's values, or its undo (person-only).
    #[command(
        after_help = PERSON_ONLY,
        group(ArgGroup::new("what").required(true).args(["manifest", "undo"]))
    )]
    Import {
        /// The manifest (JSON) to import.
        manifest: Option<PathBuf>,
        /// Undo the import with this id; every burned value stays burned.
        #[arg(long, value_name = "IMPORT_ID")]
        undo: Option<String>,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PoolCommand {
    /// Define a pool, or change one (person-only).
    #[command(after_help = PERSON_ONLY)]
    Define {
        /// The pool's name (`ports` is the machine's port pool).
        name: String,
        #[arg(long, value_enum)]
        kind: PoolKind,
        /// The first value.
        #[arg(long, value_name = "V", allow_hyphen_values = true)]
        from: String,
        /// The last value.
        #[arg(long, value_name = "V", allow_hyphen_values = true)]
        to: String,
        /// A block pool's block size.
        #[arg(long, value_name = "N")]
        size: Option<u64>,
        /// A reserved run `A..B`, never issued; repeat for more.
        #[arg(long, value_name = "A..B", value_parser = parse_run)]
        reserved: Vec<RangeRun>,
        /// Free this workspace path's blocks in the pool (confirmed by the person); repeat.
        #[arg(long, value_name = "PATH")]
        evict: Vec<String>,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
    /// New bounds for a pool, e.g. `hostler ranges pool set ports 12100-12999` (person-only).
    #[command(after_help = PERSON_ONLY)]
    Set {
        name: String,
        /// The bounds, `A-B`.
        #[arg(value_name = "A-B", value_parser = parse_bounds)]
        bounds: (String, String),
        /// Free this workspace path's blocks in the pool (confirmed by the person); repeat.
        #[arg(long, value_name = "PATH")]
        evict: Vec<String>,
        /// Print the contract's JSON envelope.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PoolKind {
    Ports,
    Block,
}

/// `A..B`.
fn parse_run(text: &str) -> Result<RangeRun, String> {
    match text.split_once("..") {
        Some((from, to)) if !from.is_empty() && !to.is_empty() => Ok(RangeRun {
            from: from.to_owned(),
            to: to.to_owned(),
        }),
        _ => Err("a reserved run is A..B".into()),
    }
}

/// `A-B`; values carry no sign but an optional leading `+`, so the first `-` splits them.
fn parse_bounds(text: &str) -> Result<(String, String), String> {
    match text.split_once('-') {
        Some((from, to)) if !from.is_empty() && !to.is_empty() => {
            Ok((from.to_owned(), to.to_owned()))
        }
        _ => Err("the bounds are A-B, e.g. 12100-12999".into()),
    }
}

/// `output::report`, plus each of a refusal's `details.problems` on its own line (a
/// `range_conflict` or a refused definition names every problem there, e.g. the import's limits).
fn report<T: serde::Serialize>(
    result: Result<T, HostlerError>,
    json: bool,
    human: fn(&T),
) -> ExitCode {
    match result {
        Err(e) if !json => {
            crate::cli::output::print_error(&e);
            for line in problem_lines(&e) {
                errln!("{line}");
            }
            ExitCode::FAILURE
        }
        result => crate::cli::output::report(result, json, human),
    }
}

/// A refusal's named problems, sanitized, one per line.
pub(crate) fn problem_lines(e: &HostlerError) -> Vec<String> {
    e.details["problems"]
        .as_array()
        .map(|problems| {
            problems
                .iter()
                .filter_map(|p| p.as_str())
                .map(|p| format!("[hostler]   - {}", sanitize_for_terminal(p)))
                .collect()
        })
        .unwrap_or_default()
}

pub fn main(args: RangesArgs) -> ExitCode {
    match args.command {
        None => report(show_here(), args.json, print_view),
        Some(RangesCommand::Ensure { json }) => report(ensure_here(), json, print_view),
        Some(RangesCommand::List { json }) => report(
            call::<Vec<RangeAllocation>>(Request::RangesList),
            json,
            |all| print_list(all),
        ),
        Some(RangesCommand::Reassign { range, json }) => {
            report(reassign_here(&range), json, print_reassigned)
        }
        Some(RangesCommand::Pool(PoolCommand::Define {
            name,
            kind,
            from,
            to,
            size,
            reserved,
            evict,
            json,
        })) => {
            let definition = RangePoolDefinition {
                name,
                kind: match kind {
                    PoolKind::Ports => RangePoolKind::Ports,
                    PoolKind::Block => RangePoolKind::Block,
                },
                from,
                to,
                size,
                reserved,
            };
            report(pool_define(definition, evict), json, print_pool_outcome)
        }
        Some(RangesCommand::Pool(PoolCommand::Set {
            name,
            bounds: (from, to),
            evict,
            json,
        })) => report(pool_set(name, from, to, evict), json, print_pool_outcome),
        Some(RangesCommand::Import {
            manifest: Some(path),
            json,
            ..
        }) => report(import(&path), json, print_import),
        Some(RangesCommand::Import {
            undo: Some(id),
            json,
            ..
        }) => report(import_undo(&id), json, print_undone),
        Some(RangesCommand::Import { .. }) => unreachable!("clap requires a manifest or --undo"),
    }
}

// ---------------------------------------------------------------------------------------------
// This workspace

fn current_here() -> Result<Current, HostlerError> {
    let cwd = crate::cli::secrets::cwd()?;
    crate::project::current(&cwd)
}

/// This checkout's workspace as `workspace.lookup` identifies it (`None`: unregistered, copied,
/// stale or forgotten). Never registers it.
pub(crate) fn lookup(current: &Current) -> Result<Option<WorkspaceInfo>, HostlerError> {
    let found: crate::contract::claims::WorkspaceLookup =
        call(crate::cli::workspace::lookup_request(current))?;
    Ok(found.workspace)
}

fn declared(current: &Current) -> Vec<crate::contract::ranges::RangeDecl> {
    current
        .config
        .as_ref()
        .map(|c| c.range_decls())
        .unwrap_or_default()
}

/// `hostler ranges`: a read.
fn show_here() -> Result<RangesView, HostlerError> {
    let current = current_here()?;
    let workspace = lookup(&current)?;
    call(Request::RangesShow(RangesShow {
        workspace_id: workspace.map(|w| w.id),
        declared: declared(&current),
    }))
}

/// `hostler ranges ensure`: registers the checkout (as every claim does), then allocates.
fn ensure_here() -> Result<RangesView, HostlerError> {
    let current = current_here()?;
    let workspace: WorkspaceInfo = call(crate::cli::workspace::resolve_request(&current))?;
    call(Request::RangesEnsure(RangesEnsure {
        workspace_id: workspace.id,
        path: workspace.path,
        declared: declared(&current),
    }))
}

fn reassign_here(range: &str) -> Result<RangeReassignOutcome, HostlerError> {
    let current = current_here()?;
    let decl = declared(&current)
        .into_iter()
        .find(|d| d.name == range)
        .ok_or_else(|| HostlerError {
            code: ErrorCode::BadRequest,
            message: format!(
                "hostler.toml declares no range {}",
                sanitize_for_terminal(range)
            ),
            details: json!({}),
            recovery: Some("hostler ranges".into()),
        })?;
    let workspace = lookup(&current)?.ok_or_else(not_registered)?;
    call(Request::RangesReassign(RangesReassign {
        workspace_id: workspace.id,
        path: workspace.path,
        range: decl,
    }))
}

fn not_registered() -> HostlerError {
    HostlerError {
        code: ErrorCode::BadRequest,
        message: "this checkout is not a registered workspace (new, copied or forgotten), so it \
                  has no ranges to reassign"
            .into(),
        details: json!({}),
        recovery: Some("hostler ranges ensure".into()),
    }
}

// ---------------------------------------------------------------------------------------------
// The person's commands

/// The terminal check, then a typed confirmation. `command` is the command after `hostler`, as
/// the refusals name it.
fn confirmed_by_person(
    command: &str,
    preview: &[String],
    prompt: impl FnOnce(&str) -> String,
    expected: &str,
) -> Result<(), HostlerError> {
    let mut tty = Tty::open(command)?;
    for line in preview {
        errln!("{line}");
    }
    let token = prompt_token(expected);
    if tty.confirm_typed(&prompt(&token), &token)? {
        Ok(())
    } else {
        Err(HostlerError {
            code: ErrorCode::BadRequest,
            message: "the answer did not match; nothing changed".into(),
            details: json!({}),
            recovery: Some(format!("hostler {}", sanitize_for_terminal(command))),
        })
    }
}

/// What a person types to confirm `text` (H1c-5): `text` itself when it is plain (no control
/// or other unprintable character, no leading or trailing whitespace), otherwise its quoted,
/// escaped form (`"a\u{1b}[2J"`, `"name "`). The prompt shows this token, never raw terminal
/// controls, and the answer is compared with it exactly, so a name ending in a space can still be
/// confirmed.
pub(crate) fn prompt_token(text: &str) -> String {
    let escaped: String = text.chars().flat_map(char::escape_debug).collect();
    let plain = !text.is_empty() && escaped == text && text.trim() == text;
    if plain {
        text.to_owned()
    } else {
        format!("{text:?}")
    }
}

fn evict_lines(evict: &[String]) -> Vec<String> {
    evict
        .iter()
        .map(|path| {
            format!(
                "  frees this workspace's blocks in the pool: {}",
                sanitize_for_terminal(path)
            )
        })
        .collect()
}

fn pool_define(
    definition: RangePoolDefinition,
    evict: Vec<String>,
) -> Result<RangePoolOutcome, HostlerError> {
    let name = definition.name.clone();
    let command = format!("ranges pool define {name}");
    let mut preview = vec![format!(
        "[hostler] Define pool {}: {}",
        sanitize_for_terminal(&name),
        definition_text(&definition)
    )];
    preview.extend(evict_lines(&evict));
    confirmed_by_person(
        &command,
        &preview,
        |token| format!("Type the pool name ({token}) to define it:"),
        &name,
    )?;
    call(Request::RangesPoolDefine(RangePoolDefine {
        definition,
        evict,
        person: true,
    }))
}

fn pool_set(
    name: String,
    from: String,
    to: String,
    evict: Vec<String>,
) -> Result<RangePoolOutcome, HostlerError> {
    let command = format!("ranges pool set {name} {from}-{to}");
    let mut preview = vec![format!(
        "[hostler] Set pool {} to {}–{}",
        sanitize_for_terminal(&name),
        sanitize_for_terminal(&from),
        sanitize_for_terminal(&to)
    )];
    preview.extend(evict_lines(&evict));
    confirmed_by_person(
        &command,
        &preview,
        |token| format!("Type the pool name ({token}) to set it:"),
        &name,
    )?;
    call(Request::RangesPoolSet(RangePoolSet {
        name,
        from,
        to,
        evict,
        person: true,
    }))
}

/// Reads the manifest (H1c-8): a regular file only (a FIFO, a device or a folder is refused
/// before anything blocks on it: on Unix it is opened non-blocking and checked on the open
/// handle), and never more than `MAX_MANIFEST_BYTES`, however the file grows meanwhile.
fn read_manifest(path: &Path) -> Result<RangeImportManifest, HostlerError> {
    use std::io::Read;

    let shown = crate::project::display_path(path);
    let bad = |why: String| HostlerError {
        code: ErrorCode::BadRequest,
        message: format!("cannot read the manifest {shown}: {why}"),
        details: json!({}),
        recovery: None,
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| bad(e.to_string()))?;
    let metadata = file.metadata().map_err(|e| bad(e.to_string()))?;
    if !metadata.is_file() {
        return Err(bad("not a regular file".into()));
    }
    let mut text = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut text)
        .map_err(|e| bad(e.to_string()))?;
    if text.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(bad(format!(
            "it is larger than {} MiB",
            MAX_MANIFEST_BYTES / 1024 / 1024
        )));
    }
    // The error names a line and column, never a value from the file.
    serde_json::from_slice(&text).map_err(|e| {
        bad(format!(
            "not a ranges manifest (line {}, column {})",
            e.line(),
            e.column()
        ))
    })
}

fn import(path: &Path) -> Result<RangeImportRecord, HostlerError> {
    // The person check names the command before anything is read.
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let command = "ranges import <manifest.json>";
    let mut tty = Tty::open(command)?;
    let manifest = read_manifest(path)?;
    errln!(
        "[hostler] Import {}: {} pool(s) ({}), {} burned run(s), {} checkout(s) with values.",
        sanitize_for_terminal(&crate::project::display_path(path)),
        manifest.pools.len(),
        manifest
            .pools
            .iter()
            .map(|p| sanitize_for_terminal(&p.name))
            .collect::<Vec<_>>()
            .join(", "),
        manifest.burn.len(),
        manifest.bindings.len()
    );
    errln!(
        "[hostler] It makes no reservations, and `hostler ranges import --undo <id>` undoes it."
    );
    let token = prompt_token(&file);
    if !tty.confirm_typed(
        &format!("Type the manifest's file name ({token}) to import it:"),
        &token,
    )? {
        return Err(HostlerError {
            code: ErrorCode::BadRequest,
            message: "the answer did not match; nothing was imported".into(),
            details: json!({}),
            recovery: Some("hostler ranges import <manifest.json>".into()),
        });
    }
    drop(tty);
    call(Request::RangesImport(RangesImport {
        manifest,
        person: true,
    }))
}

fn import_undo(id: &str) -> Result<RangeImportRecord, HostlerError> {
    let command = format!("ranges import --undo {id}");
    confirmed_by_person(
        &command,
        &[format!(
            "[hostler] Undo import {}: its pools and allocations go; every burned value stays \
             burned.",
            sanitize_for_terminal(id)
        )],
        |token| format!("Type the import id ({token}) to undo it:"),
        id,
    )?;
    call(Request::RangesImportUndo(RangesImportUndo {
        import_id: id.to_owned(),
        person: true,
    }))
}

// ---------------------------------------------------------------------------------------------
// Output

/// A slot's value: a port, or a block `first..last`.
pub(crate) fn slot_text(slot: &RangeSlotValue) -> String {
    match &slot.last {
        Some(last) => format!(
            "{}={}..{}",
            sanitize_for_terminal(&slot.slot),
            sanitize_for_terminal(&slot.value),
            sanitize_for_terminal(last)
        ),
        None => format!(
            "{}={}",
            sanitize_for_terminal(&slot.slot),
            sanitize_for_terminal(&slot.value)
        ),
    }
}

/// `metro (ports, generation 1): looky=12100 pulse=12101`.
pub(crate) fn allocation_text(a: &RangeAllocation) -> String {
    format!(
        "{} ({}, generation {}): {}",
        sanitize_for_terminal(&a.range),
        sanitize_for_terminal(&a.pool),
        a.generation,
        a.slots.iter().map(slot_text).collect::<Vec<_>>().join(" ")
    )
}

fn definition_text(d: &RangePoolDefinition) -> String {
    let mut text = format!(
        "{} {}–{}",
        match d.kind {
            RangePoolKind::Ports => "ports",
            RangePoolKind::Block => "blocks",
        },
        sanitize_for_terminal(&d.from),
        sanitize_for_terminal(&d.to)
    );
    if let Some(size) = d.size {
        text.push_str(&format!(" of {size}"));
    }
    for run in &d.reserved {
        text.push_str(&format!(
            ", reserved {}..{}",
            sanitize_for_terminal(&run.from),
            sanitize_for_terminal(&run.to)
        ));
    }
    text
}

fn pool_text(p: &RangePool) -> String {
    let mut text = format!(
        "{}: {}",
        sanitize_for_terminal(&p.definition.name),
        definition_text(&p.definition)
    );
    if let Some(mark) = &p.high_water {
        text.push_str(&format!("; next from {}", sanitize_for_terminal(mark)));
    }
    if let Some(import) = &p.import_id {
        text.push_str(&format!("; imported ({})", sanitize_for_terminal(import)));
    }
    text
}

/// The lines of `hostler ranges` (also `hostler status`'s, indented).
pub(crate) fn view_lines(view: &RangesView) -> Vec<String> {
    let mut lines = Vec::new();
    if view.workspace_id.is_none() {
        lines.push(
            "This checkout is not a registered workspace (new, copied or forgotten): it has no \
             values yet; `hostler ranges ensure` registers it and allocates them."
                .to_owned(),
        );
    }
    for a in &view.allocations {
        lines.push(allocation_text(a));
    }
    for m in &view.missing {
        let pooled = view.pools.iter().any(|p| p.definition.name == m.pool);
        lines.push(if pooled {
            format!(
                "{} ({}): not allocated yet: hostler ranges ensure",
                sanitize_for_terminal(&m.name),
                sanitize_for_terminal(&m.pool)
            )
        } else {
            format!(
                "{} ({}): no pool {} on this machine; a person runs {}",
                sanitize_for_terminal(&m.name),
                sanitize_for_terminal(&m.pool),
                sanitize_for_terminal(&m.pool),
                crate::contract::ranges::errors::define_command(&m.pool)
            )
        });
    }
    lines
}

fn print_view(view: &RangesView) {
    let lines = view_lines(view);
    if lines.is_empty() {
        outln!("hostler.toml declares no ranges, and this workspace has none.");
    }
    for line in lines {
        outln!("{line}");
    }
    if view.pools.is_empty() {
        outln!(
            "pools: none on this machine; a person sets the ports pool with hostler ranges pool \
             set ports <A-B>"
        );
    } else {
        outln!("pools:");
        for pool in &view.pools {
            outln!("  {}", pool_text(pool));
        }
    }
}

fn print_list(all: &[RangeAllocation]) {
    if all.is_empty() {
        outln!("No allocations.");
    }
    let mut last: Option<&str> = None;
    for a in all {
        if last != Some(a.workspace_id.as_str()) {
            outln!(
                "{} ({})",
                sanitize_for_terminal(&a.workspace_path),
                sanitize_for_terminal(&a.workspace_id)
            );
            last = Some(&a.workspace_id);
        }
        outln!("  {}", allocation_text(a));
    }
}

fn print_reassigned(outcome: &RangeReassignOutcome) {
    outln!(
        "[hostler] Reassigned {}",
        allocation_text(&outcome.allocation)
    );
    outln!(
        "[hostler] Retired: {}",
        outcome
            .retired
            .iter()
            .map(slot_text)
            .collect::<Vec<_>>()
            .join(" ")
    );
    outln!("[hostler] {REBUILD}");
    outln!("[hostler] {REASSIGN_PERMISSION}");
}

fn print_pool_outcome(outcome: &RangePoolOutcome) {
    outln!("[hostler] Pool {}", pool_text(&outcome.pool));
    for a in &outcome.evicted {
        outln!(
            "[hostler] Freed {} of {} ({})",
            allocation_text(a),
            sanitize_for_terminal(&a.workspace_path),
            sanitize_for_terminal(&a.workspace_id)
        );
    }
    for warning in &outcome.warnings {
        outln!("[hostler] warning: {}", sanitize_for_terminal(warning));
    }
}

fn print_import(record: &RangeImportRecord) {
    let id = sanitize_for_terminal(&record.id);
    if record.already_imported {
        outln!("[hostler] This manifest is already imported as {id}; nothing changed.");
    } else {
        outln!(
            "[hostler] Imported {id}: {} pool(s), {} allocation(s), {} value(s) burned.",
            record.pools.len(),
            record.allocations.len(),
            record.burned
        );
    }
    for warning in &record.warnings {
        outln!("[hostler] warning: {}", sanitize_for_terminal(warning));
    }
    outln!("[hostler] Undo: hostler ranges import --undo {id}");
}

fn print_undone(record: &RangeImportRecord) {
    outln!(
        "[hostler] Undid import {}: removed {} pool(s) and {} allocation(s); every burned value \
         stays burned.",
        sanitize_for_terminal(&record.id),
        record.pools.len(),
        record.allocations.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::ranges::fixtures;

    #[test]
    fn a_refusal_lists_its_problems() {
        let e = crate::contract::ranges::errors::conflict(
            "the import is refused; nothing was changed".into(),
            &[
                "at most 16 pools".into(),
                "/w/\u{1b}[2J: not a registered workspace".into(),
            ],
            "fix the manifest",
        );
        assert_eq!(
            problem_lines(&e),
            [
                "[hostler]   - at most 16 pools",
                "[hostler]   - /w/\u{FFFD}[2J: not a registered workspace",
            ]
        );
        assert!(problem_lines(&not_registered()).is_empty());
    }

    #[test]
    fn prompt_tokens_are_plain_or_escaped() {
        assert_eq!(prompt_token("ports"), "ports");
        assert_eq!(prompt_token("looky-ledger.json"), "looky-ledger.json");
        assert_eq!(prompt_token("app\u{1b}[2J"), "\"app\\u{1b}[2J\"");
        assert_eq!(prompt_token("name "), "\"name \"");
        assert_eq!(prompt_token(" name"), "\" name\"");
        assert_eq!(prompt_token("a\u{202e}b"), "\"a\\u{202e}b\"");
        assert_eq!(prompt_token("tab\there"), "\"tab\\there\"");
        assert_eq!(prompt_token(""), "\"\"");
        for token in [prompt_token("app\u{1b}[2J"), prompt_token("a\u{202e}b")] {
            assert!(!token.chars().any(char::is_control), "{token:?}");
        }
    }

    #[test]
    fn bounds_and_runs_parse() {
        assert_eq!(
            parse_bounds("12100-12999"),
            Ok(("12100".into(), "12999".into()))
        );
        assert_eq!(
            parse_bounds("+79990000000-+79990009999"),
            Ok(("+79990000000".into(), "+79990009999".into()))
        );
        assert!(parse_bounds("12100").is_err());
        assert!(parse_bounds("-12999").is_err());
        assert_eq!(
            parse_run("+79990009900..+79990009999"),
            Ok(RangeRun {
                from: "+79990009900".into(),
                to: "+79990009999".into()
            })
        );
        assert!(parse_run("1..").is_err());
    }

    #[test]
    fn allocations_read_as_slot_values() {
        assert_eq!(
            allocation_text(&fixtures::metro_allocation()),
            format!(
                "metro (ports, generation {}): app=12100 admin=12101",
                fixtures::metro_allocation().generation
            )
        );
        let block = fixtures::block_allocation();
        let slot = &block.slots[0];
        assert_eq!(
            slot_text(slot),
            format!(
                "{}={}..{}",
                slot.slot,
                slot.value,
                slot.last.as_deref().unwrap()
            )
        );
    }

    #[test]
    fn the_view_names_missing_ranges_and_their_command() {
        let mut view = fixtures::view();
        view.allocations.clear();
        view.missing = vec![fixtures::metro_decl()];
        view.pools.clear();
        assert_eq!(
            view_lines(&view),
            [
                "metro (ports): no pool ports on this machine; a person runs hostler ranges pool \
              set ports <A-B>"
            ]
        );
        view.pools = vec![fixtures::ports_pool()];
        assert_eq!(
            view_lines(&view),
            ["metro (ports): not allocated yet: hostler ranges ensure"]
        );
        view.workspace_id = None;
        assert!(view_lines(&view)[0].starts_with("This checkout is not a registered workspace"));
    }
}
