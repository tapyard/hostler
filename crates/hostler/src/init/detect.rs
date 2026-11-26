//! Toolchain, app-id, env-file-name and agent-docs detection over a bounded walk (plan P4
//! Task 3). Pure: it reads files and never writes; it never runs a project's build tools; env
//! files contribute names only, through `dotenv::scan_names`, which never reads right of a `=`
//! (plan P6 Task 1).
//!
//! Env files (P6, spec §10.2 step 4):
//! - **value files**: the root's `.env`, `.env.local` and `.env.*.local`, and `.env.local` one
//!   level down; from a linked worktree, the same files in the project's main checkout
//!   (`main_checkout: true`), read only when the common dir is that checkout's own `.git`;
//! - **templates**: `.env.example`, `.env.local.example`, `local-env.example`, `app.env.sample`
//!   and the like ([`is_template_name`]) at depth 1–3, at most [`MAX_TEMPLATES`]; a template's
//!   comment line directly above a name is that name's proposed purpose ([`template_purposes`]).
//!
//! Read safety (fix rounds 1 and 2):
//! - a symlinked root is not walked at all: `detect` answers nothing detected;
//! - every candidate file is opened **without following a symlink and without blocking**
//!   (`O_NOFOLLOW | O_NONBLOCK` on Unix, `FILE_FLAG_OPEN_REPARSE_POINT` on Windows) and the
//!   opened handle is checked, so a symlink, a FIFO, a socket or a device node is never read and
//!   a replacement between a path check and the open cannot be followed;
//! - enumeration is bounded: per directory at most the walk's remaining budget of names is held
//!   in a bounded heap, and no directory is enumerated past `RAW_ENTRIES`.
//!
//! **Residual, accepted (P4-L16, R2-1):** a directory entry is classified with `symlink_metadata`
//! and then recursed by path, so a directory swapped for a symlink between the check and
//! `read_dir` can send the walk outside the root. There is no `openat` walk. The exposure is
//! bounded — detection only proposes, env files give names only, and every file open is
//! no-follow — so it stays as a documented trade-off.
//!
//! The walk's cap is silent, exactly as the plan states it ("at most 5 000 entries"): `Detected`
//! carries no truncation channel and `contract/init.rs` is not Task 3's file, so a cut walk
//! reports what it saw.

use std::collections::BinaryHeap;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::Path;

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::contract::devices::Platform;
use crate::contract::init::{
    AgentDoc, AgentDocKind, Detected, DetectedApp, EnvFile, EnvFileKind, MainCheckout, MainRefusal,
    Toolchain, ToolchainKind,
};
use crate::project::Checkout;
use crate::secrets::dotenv;

/// How far below the root the walk looks: an entry's depth is its number of path components, so
/// `a/b/c/file` is depth 4 and is never seen.
const MAX_DEPTH: usize = 3;
/// The walk visits at most this many directory entries, whatever the tree holds.
const MAX_ENTRIES: usize = 5_000;
/// No single directory is enumerated past this many entries: 20 times the walk's bound, so the
/// enumeration of one huge directory stays bounded while its lexicographically first names win.
const RAW_ENTRIES: usize = 20 * MAX_ENTRIES;
/// No file is read past this.
const MAX_READ: u64 = 2 * 1024 * 1024;
/// At most this many env templates are read, the first ones in the walk's order.
pub const MAX_TEMPLATES: usize = 20;

/// Directories the walk never enters, at any depth. Dot-directories are skipped too, except
/// `.github`.
const SKIPPED_DIRS: [&str; 9] = [
    ".git",
    "node_modules",
    "build",
    ".gradle",
    "Pods",
    "DerivedData",
    "target",
    ".idea",
    ".venv",
];

/// The agent-docs files init looks at, at the root.
const AGENT_DOCS: [&str; 3] = ["AGENTS.md", "CLAUDE.md", ".github/copilot-instructions.md"];

/// The import line Claude Code understands, as a whole line.
const AGENTS_IMPORT: &str = "@AGENTS.md";

/// The lock files `Node`'s evidence names, in preference order.
const LOCK_FILES: [&str; 4] = [
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
];

/// What the checkout at `root` holds. A symlinked, missing or non-directory root holds nothing:
/// the walk never follows it.
pub fn detect(root: &Path) -> Detected {
    // `symlink_metadata` describes the link itself, so a symlinked root is not a directory here.
    let Ok(metadata) = fs::symlink_metadata(root) else {
        return Detected::default();
    };
    if !metadata.is_dir() {
        return Detected::default();
    }
    let tree = Tree::walk(root);
    let mut env_files = value_files(root, &tree, false);
    let (templates, more_templates) = templates(root, &tree);
    env_files.extend(templates);
    Detected {
        toolchains: toolchains(root, &tree),
        apps: apps(root, &tree),
        env_files,
        more_templates,
        main_checkout: MainCheckout::NotAWorktree,
        agent_docs: agent_docs(root),
    }
}

/// [`detect`] for a checkout, plus, from a linked worktree whose main checkout is proven
/// ([`main_checkout_of`]), that checkout's value files (`main_checkout: true`). `main_checkout`
/// says what was found, or why nothing outside this checkout was read.
pub fn detect_checkout(checkout: &Checkout) -> Detected {
    detect_checkout_with(checkout, |_| {})
}

/// [`detect_checkout`] with a hook run between the proof and the walk of the main checkout: a
/// test seam (fix round 2, R2), like `init::run_with`; no command uses it.
#[doc(hidden)]
pub fn detect_checkout_with(checkout: &Checkout, between: impl FnOnce(&Path)) -> Detected {
    let mut detected = detect(&checkout.workspace_root);
    let (state, files) = main_value_files_with(checkout, between);
    detected.main_checkout = state;
    detected.env_files.extend(files);
    detected
}

/// Whether the checkout at `root` is React Native, exactly as [`detect`] decides its
/// `ToolchainKind::ReactNative`: the same walk and the same `package.json` reads, and nothing
/// else (doctor's view of the hostler block, `init::docs::Facts::read`).
pub(crate) fn is_react_native(root: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(root) else {
        return false;
    };
    metadata.is_dir() && react_native_evidence(root, &Tree::walk(root)).is_some()
}

/// This checkout's value files, names only (doctor's `project.env_files`).
pub(crate) fn checkout_value_files(root: &Path) -> Vec<EnvFile> {
    let Ok(metadata) = fs::symlink_metadata(root) else {
        return Vec::new();
    };
    if !metadata.is_dir() {
        return Vec::new();
    }
    value_files(root, &Tree::walk(root), false)
}

/// The main checkout's value files (`main_checkout: true`, paths relative to the main root) and
/// what was found; empty unless the main checkout was proven and still is after the reads.
pub(crate) fn main_value_files(checkout: &Checkout) -> (MainCheckout, Vec<EnvFile>) {
    main_value_files_with(checkout, |_| {})
}

fn main_value_files_with(
    checkout: &Checkout,
    between: impl FnOnce(&Path),
) -> (MainCheckout, Vec<EnvFile>) {
    match main_checkout_of(checkout) {
        Ok(None) => (MainCheckout::NotAWorktree, Vec::new()),
        Err(reason) => (MainCheckout::Refused { reason }, Vec::new()),
        Ok(Some(proof)) => {
            between(&proof.root);
            let tree = Tree::walk(&proof.root);
            let files = value_files(&proof.root, &tree, true);
            // R2: the reads count only if the main checkout is still the one proven.
            if proof.holds() {
                let root = crate::project::display_path(&proof.root);
                (MainCheckout::Found { root }, files)
            } else {
                drop(files);
                (
                    MainCheckout::Refused {
                        reason: MainRefusal::Changed,
                    },
                    Vec::new(),
                )
            }
        }
    }
}

/// A main checkout proven by [`main_checkout_of`], with the identities of its root and its
/// `.git` taken at the proof, so the reads after it can be checked against a swap (R2).
pub struct MainProof {
    /// Canonical.
    pub root: PathBuf,
    root_id: String,
    git_id: String,
}

impl MainProof {
    /// The root and its `.git` are still real directories with the identities they had at the
    /// proof. Residual (P6-L10): a same-user process can swap and swap back between two checks;
    /// there is no handle-relative walk.
    pub fn holds(&self) -> bool {
        let git = self.root.join(".git");
        real_dir(&self.root) == Some(true)
            && real_dir(&git) == Some(true)
            && crate::workspace::dir_identity(&self.root).as_ref() == Some(&self.root_id)
            && crate::workspace::dir_identity(&git).as_ref() == Some(&self.git_id)
    }
}

/// `Some(true)` for a real directory, `Some(false)` for a symlink or (on Windows) a reparse
/// point, `None` for anything else (missing, a file).
fn real_dir(path: &Path) -> Option<bool> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        return Some(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        // A junction is a reparse point that `is_symlink` does not report.
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Some(false);
        }
    }
    metadata.is_dir().then_some(true)
}

/// The project's main checkout, proven from both sides (fix rounds 1 and 2, T1-1, R1); `Ok(None)`
/// when this checkout's `.git` is a directory (it is a main checkout, or a plain clone, itself).
/// Every one of these must hold, or nothing outside this checkout is read:
/// - this checkout's `.git` is a gitfile (not a symlink) whose own text names
///   `<main>/.git/worktrees/<name>`;
/// - **before anything is canonicalized**, each of that raw path's last four components —
///   `<name>`, `worktrees`, `<main>/.git` and `<main>` — is a real directory: a symlink or a
///   reparse point is `refused: symlink`;
/// - the gitfile's target is the git dir `project::find_checkout` resolved;
/// - that directory's `gitdir` file points back to this checkout's `.git` (canonically);
/// - its `commondir` resolves to `<main>/.git`, and the repository is not bare.
///
/// A root `.git` gitfile, a `--separate-git-dir` or a `commondir` that resolves elsewhere has no
/// main checkout. Components above `<main>` are not checked (a system path may hold a symlink).
pub fn main_checkout_of(checkout: &Checkout) -> Result<Option<MainProof>, MainRefusal> {
    let dot_git = checkout.workspace_root.join(".git");
    let metadata = fs::symlink_metadata(&dot_git).map_err(|_| MainRefusal::NotAWorktreeGitdir)?;
    if metadata.file_type().is_symlink() {
        return Err(MainRefusal::Symlink);
    }
    if metadata.is_dir() {
        return Ok(None);
    }
    if !metadata.is_file() {
        return Err(MainRefusal::NotAWorktreeGitdir);
    }
    // The raw target, as the gitfile says it: nothing resolved yet.
    let line = read_first_line(&dot_git).ok_or(MainRefusal::NotAWorktreeGitdir)?;
    let target = line
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|target| !target.is_empty())
        .ok_or(MainRefusal::NotAWorktreeGitdir)?;
    let target = PathBuf::from(target);
    let raw = if target.is_relative() {
        checkout.workspace_root.join(target)
    } else {
        target
    };
    let named = |path: &Path, name: &str| path.file_name().is_some_and(|n| n == name);
    let worktrees = raw
        .parent()
        .filter(|parent| raw.file_name().is_some() && named(parent, "worktrees"))
        .ok_or(MainRefusal::NotAWorktreeGitdir)?;
    let common = worktrees
        .parent()
        .filter(|common| named(common, ".git"))
        .ok_or(MainRefusal::NotAMainGitDir)?;
    let main = common.parent().ok_or(MainRefusal::NotAMainGitDir)?;
    // R1: every component a real directory before any canonicalization.
    for (path, missing) in [
        (raw.as_path(), MainRefusal::NotAWorktreeGitdir),
        (worktrees, MainRefusal::NotAWorktreeGitdir),
        (common, MainRefusal::NotAMainGitDir),
        (main, MainRefusal::NotAMainGitDir),
    ] {
        match real_dir(path) {
            Some(true) => {}
            Some(false) => return Err(MainRefusal::Symlink),
            None => return Err(missing),
        }
    }
    // Only now: identities.
    let canonical = |path: &Path, refusal| fs::canonicalize(path).map_err(|_| refusal);
    let git_dir = canonical(&raw, MainRefusal::NotAWorktreeGitdir)?;
    if fs::canonicalize(&checkout.git_dir).ok().as_ref() != Some(&git_dir) {
        return Err(MainRefusal::NotAWorktreeGitdir);
    }
    // The back-pointer: `<common>/worktrees/<name>/gitdir` names this checkout's `.git`.
    let back = read_first_line(&raw.join("gitdir")).ok_or(MainRefusal::BackPointerMismatch)?;
    let back = PathBuf::from(back);
    let back = if back.is_relative() {
        raw.join(back)
    } else {
        back
    };
    let here = canonical(&dot_git, MainRefusal::BackPointerMismatch)?;
    if fs::canonicalize(&back).ok().as_ref() != Some(&here) {
        return Err(MainRefusal::BackPointerMismatch);
    }
    // `commondir` (which `find_checkout` followed) must lead back to `<main>/.git`.
    let common_canonical = canonical(common, MainRefusal::NotAMainGitDir)?;
    if fs::canonicalize(&checkout.common_dir).ok().as_ref() != Some(&common_canonical) {
        return Err(MainRefusal::CommondirElsewhere);
    }
    if crate::init::share::is_bare(common) {
        return Err(MainRefusal::Bare);
    }
    let root = canonical(main, MainRefusal::NotAMainGitDir)?;
    let this = canonical(&checkout.workspace_root, MainRefusal::NotAMainGitDir)?;
    if root == this {
        return Ok(None);
    }
    let git = root.join(".git");
    if fs::canonicalize(&git).ok().as_ref() != Some(&common_canonical) {
        return Err(MainRefusal::NotAMainGitDir);
    }
    let id = |path: &Path| crate::workspace::dir_identity(path).ok_or(MainRefusal::Changed);
    Ok(Some(MainProof {
        root_id: id(&root)?,
        git_id: id(&git)?,
        root,
    }))
}

/// The first line of a small regular file (at most 4 KiB, no-follow), trimmed; `None` when it is
/// not one, is empty or is not UTF-8.
fn read_first_line(path: &Path) -> Option<String> {
    let file = open_regular(path)?;
    let bytes = read_bounded(file, 4096)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

/// The checkout whose own `.git` directory `common_dir` is ([`main_of_git_dir`]); `None` for a
/// bare repository or a `--separate-git-dir`. The share step names a candidate's checkout with
/// it; no file of that checkout is read through it.
pub fn main_of_common_dir(common_dir: &Path) -> Option<PathBuf> {
    main_of_git_dir(common_dir).ok()
}

/// `<main>` when `common_dir` is named `.git`, its parent's `.git` is that very directory (not a
/// symlink, not a gitfile) and the repository is not bare.
fn main_of_git_dir(common_dir: &Path) -> Result<PathBuf, MainRefusal> {
    let not_main = MainRefusal::NotAMainGitDir;
    if common_dir.file_name().is_none_or(|name| name != ".git") {
        return Err(not_main);
    }
    let parent = common_dir.parent().ok_or(not_main)?;
    let dot_git = parent.join(".git");
    let metadata = fs::symlink_metadata(&dot_git).map_err(|_| not_main)?;
    if !metadata.is_dir() || !fs::symlink_metadata(parent).map_err(|_| not_main)?.is_dir() {
        return Err(not_main);
    }
    let canonical = fs::canonicalize(&dot_git).map_err(|_| not_main)?;
    if canonical != fs::canonicalize(common_dir).map_err(|_| not_main)? {
        return Err(not_main);
    }
    if crate::init::share::is_bare(common_dir) {
        return Err(MainRefusal::Bare);
    }
    fs::canonicalize(parent).map_err(|_| not_main)
}

/// The proposed purpose of each name a template of `detected` defines: the comment directly
/// above it ([`dotenv::names_with_comments`]); the first template that gives a name one wins.
pub fn template_purposes(root: &Path, detected: &Detected) -> BTreeMap<String, String> {
    let mut purposes = BTreeMap::new();
    for file in &detected.env_files {
        if file.kind != EnvFileKind::Template || file.main_checkout {
            continue;
        }
        let Some(bytes) = read_env(root, &file.path) else {
            continue;
        };
        for (name, purpose) in dotenv::names_with_comments(&bytes) {
            if let Some(purpose) = purpose {
                purposes.entry(name).or_insert(purpose);
            }
        }
    }
    purposes
}

/// The regular files and the directories the bounded walk saw, relative to the root,
/// `/`-separated.
#[derive(Default)]
struct Tree {
    files: Vec<String>,
    dirs: Vec<String>,
}

impl Tree {
    fn walk(root: &Path) -> Tree {
        let mut tree = Tree::default();
        let mut budget = MAX_ENTRIES;
        tree.visit(root, "", 0, &mut budget);
        tree
    }

    /// Visits the first names of `dir`'s entries, which are at `depth + 1`. Only a regular file
    /// enters `files`; a symlink, a FIFO, a socket and a device node are neither entered nor
    /// read, so a symlink loop or a blocking special file cannot hold the walk.
    fn visit(&mut self, dir: &Path, prefix: &str, depth: usize, budget: &mut usize) {
        if depth >= MAX_DEPTH || *budget == 0 {
            return;
        }
        let (names, _cut) = first_names(dir, *budget, RAW_ENTRIES);
        for name in names {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let Some(name) = name.to_str().map(str::to_owned) else {
                continue;
            };
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(metadata) = fs::symlink_metadata(dir.join(&name)) else {
                continue;
            };
            let kind = metadata.file_type();
            if kind.is_dir() {
                if SKIPPED_DIRS.contains(&name.as_str())
                    || (name.starts_with('.') && name != ".github")
                {
                    continue;
                }
                self.dirs.push(rel.clone());
                let child_depth = depth + 1;
                if child_depth < MAX_DEPTH {
                    self.visit(&dir.join(&name), &rel, child_depth, budget);
                }
            } else if kind.is_file() {
                self.files.push(rel);
            }
        }
    }

    fn has_file(&self, rel: &str) -> bool {
        self.files.iter().any(|file| file == rel)
    }

    /// Whether a file of this name sits at the root (depth 1).
    fn has_root_file(&self, name: &str) -> bool {
        self.files.iter().any(|file| file == name)
    }

    fn files_named(&self, want: impl Fn(&str) -> bool) -> Vec<&str> {
        let mut found: Vec<&str> = self
            .files
            .iter()
            .filter(|file| want(file))
            .map(String::as_str)
            .collect();
        found.sort_by_key(|rel| (depth(rel), *rel));
        found
    }
}

/// The lexicographically first `keep` names among the first `raw_cap` entries of a directory, in
/// the filesystem's enumeration order; beyond that, the selection depends on that order. The flag
/// says the raw cap was reached. Holds at most `keep` names and reads at most `raw_cap` entries,
/// so memory and enumeration stay bounded whatever the directory holds (R1-3); for the same tree
/// on the same filesystem the answer is the same (P4-L16 R2-5 narrows the promise to this).
fn first_names(dir: &Path, keep: usize, raw_cap: usize) -> (Vec<OsString>, bool) {
    if keep == 0 {
        return (Vec::new(), false);
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return (Vec::new(), false);
    };
    let mut kept: BinaryHeap<OsString> = BinaryHeap::new();
    let mut cut = false;
    for (index, entry) in entries.enumerate() {
        if index == raw_cap {
            cut = true;
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        if kept.len() < keep {
            kept.push(name);
        } else if kept.peek().is_some_and(|largest| name < *largest) {
            kept.pop();
            kept.push(name);
        }
    }
    let mut names = kept.into_vec();
    names.sort_unstable();
    (names, cut)
}

/// An entry's depth: its number of path components.
fn depth(rel: &str) -> usize {
    rel.matches('/').count() + 1
}

fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// A handle to a regular file: opened **without following a symlink** and **without blocking**,
/// then checked on the opened handle (fix round 2, R2-1). A symlink, a FIFO, a socket, a device
/// node and a directory report `None` instead of reading outside the checkout or blocking on a
/// writer, and a replacement between a path check and the open cannot be followed because there
/// is no path check: the type is read from the handle.
pub(crate) fn open_regular(path: &Path) -> Option<fs::File> {
    let file = open_no_follow(path)?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        // A file symlink opened as itself is a reparse point, not the file it names.
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
    }
    Some(file)
}

/// Opens read-only without following a symlink and without blocking: `O_NONBLOCK` makes a FIFO's
/// open return at once, and reading a regular file is unaffected by it.
#[cfg(unix)]
fn open_no_follow(path: &Path) -> Option<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()
}

/// Opens read-only with the reparse point itself as the object, never its target.
#[cfg(windows)]
fn open_no_follow(path: &Path) -> Option<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()
}

/// A platform with neither Unix nor Windows file flags: the open follows what the path names, and
/// the handle check below still rejects everything that is not a regular file.
#[cfg(not(any(unix, windows)))]
fn open_no_follow(path: &Path) -> Option<fs::File> {
    fs::File::open(path).ok()
}

/// At most `limit` bytes of a regular file, through [`open_regular`]; `None` otherwise.
fn read_bytes(root: &Path, rel: &str, limit: u64) -> Option<Vec<u8>> {
    let file = open_regular(&root.join(rel))?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// A build file's text, at most `limit` bytes and only whole lines: when the cap cuts the file,
/// the partial final line is dropped before a parser sees it, so a literal at the boundary cannot
/// be completed by bytes that were never read (fix round 3, R3-2). A non-UTF-8 tail is decoded
/// lossily; no env file is read this way.
fn read_text(root: &Path, rel: &str, limit: u64) -> Option<String> {
    let mut bytes = read_bytes(root, rel, limit + 1)?;
    if bytes.len() as u64 > limit {
        let whole = bytes[..limit as usize]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        bytes.truncate(whole);
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// An env file's bytes for `dotenv::scan_names`: at most one byte past its limit, so the scanner
/// sees that the file is longer and reports it truncated. `None` for a non-regular file or a
/// symlink. The buffer is erased when dropped: it holds the file's values.
fn read_env(root: &Path, rel: &str) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    read_env_path(&root.join(rel))
}

/// [`read_env`] by path (doctor reads the same files).
pub(crate) fn read_env_path(path: &Path) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    read_bounded(open_regular(path)?, dotenv::SCAN_LIMIT + 1)
}

/// At most `cap` bytes of `reader`, into one zeroized buffer of `cap` bytes allocated before the
/// first read and filled through bounded slice reads, so it is never reallocated — not even when
/// the file grows while it is read (fix round 1, T1-2): no copy of its bytes is left behind in a
/// freed allocation. Reading `cap` bytes means "longer than `cap - 1`", which the callers use as
/// their truncation flag. `None` on a read error (the buffer is erased).
pub(crate) fn read_bounded(
    mut reader: impl Read,
    cap: usize,
) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    let mut bytes = zeroize::Zeroizing::new(vec![0u8; cap]);
    let capacity = bytes.capacity();
    let mut filled = 0;
    while filled < cap {
        match reader.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    // Shortening keeps the allocation; the bytes past `filled` were never written.
    bytes.truncate(filled);
    debug_assert_eq!(
        bytes.capacity(),
        capacity,
        "the read buffer was reallocated"
    );
    Some(bytes)
}

fn is_build_gradle(rel: &str) -> bool {
    matches!(file_name(rel), "build.gradle" | "build.gradle.kts")
}

fn toolchains(root: &Path, tree: &Tree) -> Vec<Toolchain> {
    let mut found = Vec::new();
    let mut push = |kind: ToolchainKind, evidence: String| {
        if !found
            .iter()
            .any(|toolchain: &Toolchain| toolchain.kind == kind)
        {
            found.push(Toolchain { kind, evidence });
        }
    };

    if let Some(evidence) = ["settings.gradle.kts", "settings.gradle", "gradlew"]
        .into_iter()
        .find(|name| tree.has_root_file(name))
    {
        push(ToolchainKind::Gradle, evidence.to_owned());
    }
    if let Some(evidence) = kmp_evidence(root, tree) {
        push(ToolchainKind::KotlinMultiplatform, evidence);
    }
    let android = android_build_files(root, tree);
    if let Some((evidence, _)) = android.first() {
        push(ToolchainKind::AndroidApp, (*evidence).to_owned());
    }
    if let Some(evidence) = react_native_evidence(root, tree) {
        push(ToolchainKind::ReactNative, evidence);
    }
    let xcode = xcode_projects(tree);
    if let Some(evidence) = xcode.first() {
        push(ToolchainKind::Xcode, (*evidence).to_owned());
    }
    let podfiles = podfiles(tree);
    if let Some(evidence) = podfiles.first() {
        push(ToolchainKind::CocoaPods, (*evidence).to_owned());
    }
    if tree.has_root_file("Cargo.toml") {
        push(ToolchainKind::Cargo, "Cargo.toml".to_owned());
    }
    if tree.has_root_file("package.json") && !root_package_is_react_native(root, tree) {
        let evidence = LOCK_FILES
            .into_iter()
            .find(|name| tree.has_root_file(name))
            .unwrap_or("package.json");
        push(ToolchainKind::Node, evidence.to_owned());
    }

    found.sort_by_key(|toolchain| toolchain.kind);
    found
}

/// The evidence for the Kotlin Multiplatform plugin: a root or module `build.gradle(.kts)`, or
/// the version catalog's `kotlin-multiplatform`.
fn kmp_evidence(root: &Path, tree: &Tree) -> Option<String> {
    for rel in tree.files_named(is_build_gradle) {
        let Some(text) = read_text(root, rel, MAX_READ) else {
            continue;
        };
        if declares_kotlin_multiplatform(&text) {
            return Some(rel.to_owned());
        }
    }
    let catalog = "gradle/libs.versions.toml";
    if tree.has_file(catalog)
        && read_text(root, catalog, MAX_READ)
            .is_some_and(|text| text.contains("kotlin-multiplatform"))
    {
        return Some(catalog.to_owned());
    }
    None
}

/// Whether a Gradle script declares the Kotlin Multiplatform plugin in code (fix round 3,
/// R3-3): the `libs.plugins.kotlin.multiplatform` alias, `kotlin("multiplatform")`, or an
/// `id`/`apply plugin:` declaration naming the plugin id. A comment or an unrelated string that
/// merely mentions the plugin declares nothing, and the plugin id inside the declaration's own
/// string is only read once the declaration shape is known.
fn declares_kotlin_multiplatform(text: &str) -> bool {
    let mask = code_mask(text);
    if mask.contains("libs.plugins.kotlin.multiplatform") {
        return true;
    }
    let bytes = mask.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'"' || bytes[at] == b'\'' {
            let end = string_end(bytes, at);
            if let Some((id, _)) = string_literal(text, at) {
                let id = id.trim();
                let declared = match plugin_word(&mask, at) {
                    Some("kotlin") => id == "multiplatform",
                    Some("id" | "plugin") => {
                        id == "org.jetbrains.kotlin.multiplatform" || id == "kotlin.multiplatform"
                    }
                    _ => false,
                };
                if declared {
                    return true;
                }
            }
            at = end;
        } else {
            at += 1;
        }
    }
    false
}

/// The identifier that introduces the string at `at` — `id(`, `kotlin(`, `apply plugin:`,
/// `id 'x'` — skipping blanks, an opening parenthesis, a colon, an equals sign and a comma.
/// Comments are blanks in the mask, so a comment between them changes nothing.
fn plugin_word(mask: &str, at: usize) -> Option<&str> {
    let bytes = mask.as_bytes();
    let mut index = at;
    while index > 0 {
        match bytes[index - 1] {
            b' ' | b'\t' | b'\r' | b'\n' | b'(' | b'[' | b':' | b'=' | b',' => index -= 1,
            byte if byte.is_ascii_alphanumeric() || byte == b'_' => break,
            _ => return None,
        }
    }
    let end = index;
    while index > 0 && (bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_') {
        index -= 1;
    }
    (index < end).then(|| &mask[index..end])
}

/// The `build.gradle(.kts)` files that declare `applicationId` in code, shallowest first, with
/// the ids each one declares (a file whose ids are all expressions still detects the toolchain).
fn android_build_files<'a>(root: &Path, tree: &'a Tree) -> Vec<(&'a str, Vec<String>)> {
    let mut found = Vec::new();
    for rel in tree.files_named(is_build_gradle) {
        let Some(text) = read_text(root, rel, MAX_READ) else {
            continue;
        };
        let android = android_ids(&text);
        if android.declared {
            found.push((rel, android.ids));
        }
    }
    found
}

/// What a Groovy or Kotlin Gradle script declares.
struct AndroidIds {
    /// The `applicationId` key appears in code, not in a comment or a string.
    declared: bool,
    /// The values that are a lone string literal.
    ids: Vec<String>,
}

/// The text with every comment and every string literal's contents replaced by spaces, keeping
/// the byte offsets, the quotes and the line breaks: what remains is code only. The Gradle
/// matchers read keys and plugin declarations from this copy, so a mention inside a comment or a
/// string is not code (fix round 3, R3-1, R3-3). Line breaks inside comments and strings are kept
/// so a statement boundary stays where the source has one.
fn code_mask(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut mask = bytes.to_vec();
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'/' && bytes.get(at + 1) == Some(&b'/') {
            let end = line_end(bytes, at);
            blank(&mut mask, at, end);
            at = end;
        } else if byte == b'/' && bytes.get(at + 1) == Some(&b'*') {
            let end = block_comment_end(bytes, at).unwrap_or(bytes.len());
            blank(&mut mask, at, end);
            at = end;
        } else if byte == b'"' || byte == b'\'' {
            let end = string_end(bytes, at);
            if end > at + 1 && bytes[end - 1] == byte {
                // A closed literal keeps its closing quote, so the mask's string is one token.
                blank(&mut mask, at + 1, end - 1);
            } else {
                // Unterminated: `string_end` stopped at a newline or the end of the file, so the
                // whole remainder is content and is blanked through `end`. Keeping the byte
                // before it could cut a multi-byte character in half and break the mask.
                blank(&mut mask, at + 1, end);
            }
            at = end;
        } else {
            at += 1;
        }
    }
    match String::from_utf8(mask) {
        Ok(mask) => mask,
        Err(error) => {
            // Not reachable: every blanked span ends on a character boundary. Should a later
            // change get that wrong, keep the byte length — the offsets must still line up — and
            // stay valid by blanking what is left of every non-ASCII byte.
            debug_assert!(false, "a mask span cut a character in half");
            let mut bytes = error.into_bytes();
            for byte in &mut bytes {
                if !byte.is_ascii() {
                    *byte = b' ';
                }
            }
            String::from_utf8(bytes).expect("ASCII is valid UTF-8")
        }
    }
}

/// Replaces `mask[from..to]` with spaces, keeping line breaks. Both ends sit on character
/// boundaries, which is what keeps the mask valid UTF-8.
fn blank(mask: &mut [u8], from: usize, to: usize) {
    let end = to.min(mask.len());
    for byte in &mut mask[from.min(end)..end] {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

/// Scans a Gradle script the way a reader of code would: the `applicationId` key is looked for in
/// [`code_mask`], so a comment or a string holds no key, the key must stand as a declaration
/// rather than a member access, and the value must be a lone string literal (fix rounds 1 to 3).
fn android_ids(text: &str) -> AndroidIds {
    let mask = code_mask(text);
    let bytes = mask.as_bytes();
    let mut found = AndroidIds {
        declared: false,
        ids: Vec::new(),
    };
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'"' || byte == b'\'' {
            at = string_end(bytes, at);
        } else if ident_start(byte) {
            let end = ident_end(bytes, at);
            if &mask[at..end] == "applicationId" && declaration_context(bytes, at) {
                found.declared = true;
                match application_id_value(text, end) {
                    Some((id, next)) => {
                        found.ids.push(id);
                        at = next;
                    }
                    None => at = end,
                }
            } else {
                at = end;
            }
        } else {
            at += 1;
        }
    }
    found
}

/// Whether the identifier at `at` is the Gradle `applicationId` declaration rather than a member
/// access: only blanks — whitespace and, in [`code_mask`], comments — may separate it from the
/// start of its line, and never a `.` or another identifier (fix rounds 2 and 3, R2-4, R3-1).
fn declaration_context(bytes: &[u8], at: usize) -> bool {
    let mut index = at;
    while index > 0 {
        match bytes[index - 1] {
            b' ' | b'\t' => index -= 1,
            b'.' => return false,
            byte if byte.is_ascii_alphanumeric() || byte == b'_' => return false,
            _ => return true,
        }
    }
    true
}

/// The lone string literal after the `applicationId` key, and the index after it. `None` when
/// the value is an expression — a concatenation, a method or property call, a suffix, a
/// continuation on the next line — because such an id is not a literal init may report
/// (fix rounds 1 and 2, R1-6, R2-2).
fn application_id_value(text: &str, from: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut at = skip_blanks(bytes, from);
    if bytes.get(at) == Some(&b'=') {
        at = skip_blanks(bytes, at + 1);
    }
    let (id, end) = string_literal(text, at)?;
    if id.is_empty() || id.contains('$') || id.contains('\\') {
        return None;
    }
    let next = lone_literal_tail(bytes, end)?;
    Some((id.to_owned(), next))
}

/// Where to resume scanning when the literal at `from` is a complete statement value: spaces,
/// line breaks, a `;` and any number of complete comments may follow, and then a token that
/// starts a new statement — `}`, an identifier, `@`, or the end of the file. `None` when code
/// continues the expression (an operator, `.`, `(`, `as`, …) or a trailing comment never closes
/// (fix round 2, R2-2, R2-3).
fn lone_literal_tail(bytes: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    loop {
        at = skip_space(bytes, at);
        match bytes.get(at) {
            None => return Some(at),
            Some(b';') => return Some(at + 1),
            Some(b'}') | Some(b'@') => return Some(at),
            Some(b'/') if bytes.get(at + 1) == Some(&b'/') => at = line_end(bytes, at),
            Some(b'/') if bytes.get(at + 1) == Some(&b'*') => at = block_comment_end(bytes, at)?,
            Some(byte) if ident_start(*byte) => {
                let word = &bytes[at..ident_end(bytes, at)];
                // `as String`, `is Foo`, `in list`: the value continues on this token.
                let continues =
                    matches!(word, b"as" | b"is" | b"in" | b"instanceof" | b"and" | b"or");
                return (!continues).then_some(at);
            }
            Some(_) => return None,
        }
    }
}

/// A single- or double-quoted literal starting at `at`: its inner text and the index after the
/// closing quote. `None` for a triple-quoted string, an unterminated one or a non-literal.
fn string_literal(text: &str, at: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let quote = *bytes.get(at)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    if bytes.get(at + 1) == Some(&quote) && bytes.get(at + 2) == Some(&quote) {
        return None;
    }
    let mut index = at + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'\n' => return None,
            byte if byte == quote => return Some((&text[at + 1..index], index + 1)),
            _ => index += 1,
        }
    }
    None
}

/// The index after the string literal starting at `at` (the opening quote). A triple-quoted
/// string runs to its closing triple; a simple one honours a backslash escape and gives up at
/// its newline when unterminated.
fn string_end(bytes: &[u8], at: usize) -> usize {
    let quote = bytes[at];
    if bytes.get(at + 1) == Some(&quote) && bytes.get(at + 2) == Some(&quote) {
        let mut index = at + 3;
        while index + 2 < bytes.len() {
            if bytes[index] == quote && bytes[index + 1] == quote && bytes[index + 2] == quote {
                return index + 3;
            }
            index += 1;
        }
        return bytes.len();
    }
    let mut index = at + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'\n' => return index,
            byte if byte == quote => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

/// The index after the block comment at `at`, or `None` when it never closes (fix round 2,
/// R2-2). Nested comments (Kotlin's) are counted.
fn block_comment_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0;
    let mut index = at;
    while index + 1 < bytes.len() {
        if bytes[index] == b'/' && bytes[index + 1] == b'*' {
            depth += 1;
            index += 2;
        } else if bytes[index] == b'*' && bytes[index + 1] == b'/' {
            depth -= 1;
            index += 2;
            if depth == 0 {
                return Some(index);
            }
        } else {
            index += 1;
        }
    }
    None
}

/// The index after the newline ending this line (or the end of the text).
fn line_end(bytes: &[u8], at: usize) -> usize {
    bytes[at..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |offset| at + offset + 1)
}

/// The index after any spaces and tabs; a newline is not skipped.
fn skip_blanks(bytes: &[u8], at: usize) -> usize {
    let mut index = at;
    while bytes
        .get(index)
        .is_some_and(|byte| *byte == b' ' || *byte == b'\t')
    {
        index += 1;
    }
    index
}

/// The index after any blanks and line breaks; comments are not skipped.
fn skip_space(bytes: &[u8], at: usize) -> usize {
    let mut index = at;
    while bytes
        .get(index)
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
    {
        index += 1;
    }
    index
}

fn ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn ident_end(bytes: &[u8], at: usize) -> usize {
    let mut index = at;
    while bytes
        .get(index)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    {
        index += 1;
    }
    index
}

fn react_native_evidence(root: &Path, tree: &Tree) -> Option<String> {
    for rel in tree.files_named(|rel| file_name(rel) == "package.json") {
        if package_is_react_native(root, rel) {
            return Some(rel.to_owned());
        }
    }
    None
}

fn root_package_is_react_native(root: &Path, tree: &Tree) -> bool {
    tree.has_root_file("package.json") && package_is_react_native(root, "package.json")
}

/// Whether `package.json` names `react-native` in its dependencies. A file that does not parse
/// is not React Native.
fn package_is_react_native(root: &Path, rel: &str) -> bool {
    let Some(text) = read_text(root, rel, MAX_READ) else {
        return false;
    };
    let Ok(package) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    ["dependencies", "devDependencies"]
        .into_iter()
        .any(|section| {
            package
                .get(section)
                .and_then(|deps| deps.get("react-native"))
                .is_some()
        })
}

/// The `*.xcodeproj` bundles within depth 2, shallowest first.
fn xcode_projects(tree: &Tree) -> Vec<&str> {
    let mut found: Vec<&str> = tree
        .dirs
        .iter()
        .map(String::as_str)
        .filter(|rel| rel.ends_with(".xcodeproj") && depth(rel) <= 2)
        .collect();
    found.sort_by_key(|rel| (depth(rel), *rel));
    found
}

/// The `Podfile`s the walk saw, shallowest first.
fn podfiles(tree: &Tree) -> Vec<&str> {
    tree.files_named(|rel| file_name(rel) == "Podfile")
}

fn apps(root: &Path, tree: &Tree) -> Vec<DetectedApp> {
    let mut apps = Vec::new();
    for (rel, ids) in android_build_files(root, tree) {
        for id in ids {
            apps.push(DetectedApp {
                platform: Platform::Android,
                id,
                evidence: rel.to_owned(),
            });
        }
    }
    for bundle in xcode_projects(tree) {
        let pbxproj = format!("{bundle}/project.pbxproj");
        let Some(text) = read_text(root, &pbxproj, MAX_READ) else {
            continue;
        };
        for id in bundle_ids(&text) {
            apps.push(DetectedApp {
                platform: Platform::Ios,
                id,
                evidence: pbxproj.clone(),
            });
        }
    }
    apps.sort_by(|a, b| {
        platform_order(a.platform)
            .cmp(&platform_order(b.platform))
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| a.evidence.cmp(&b.evidence))
    });
    apps.dedup_by(|a, b| a.platform == b.platform && a.id == b.id);
    apps
}

fn platform_order(platform: Platform) -> u8 {
    match platform {
        Platform::Android => 0,
        Platform::Ios => 1,
    }
}

/// The `PRODUCT_BUNDLE_IDENTIFIER = x;` values of a `project.pbxproj`. A build setting, an
/// interpolated value (`$(`) and a test target's id are not app ids.
fn bundle_ids(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("PRODUCT_BUNDLE_IDENTIFIER") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.strip_prefix('"') {
            Some(quoted) => match quoted.find('"') {
                Some(end) => &quoted[..end],
                None => continue,
            },
            None => match rest.find(';') {
                Some(end) => rest[..end].trim_end(),
                None => continue,
            },
        };
        let value = value.trim();
        if value.is_empty() || value.contains("$(") {
            continue;
        }
        let last = value.rsplit('.').next().unwrap_or(value);
        if last.ends_with("Tests")
            || last.ends_with("UITests")
            || value.to_lowercase().contains(".tests")
        {
            continue;
        }
        ids.push(value.to_owned());
    }
    ids
}

/// `.env`, `.env.local` and `.env.*.local` at the root, plus `.env.local` one level down, sorted.
/// Names only, through `dotenv::scan_names`: a malformed line is `unparseable` and hides no
/// other name; an unreadable file gives none.
fn value_files(root: &Path, tree: &Tree, main_checkout: bool) -> Vec<EnvFile> {
    let mut paths: Vec<&str> = tree
        .files
        .iter()
        .map(String::as_str)
        .filter(|rel| is_env_path(rel))
        .collect();
    paths.sort_unstable();
    paths
        .into_iter()
        .map(|path| env_file(root, path, EnvFileKind::Values, main_checkout))
        .collect()
}

/// The env templates at depth 1–3, in the walk's order, at most [`MAX_TEMPLATES`]; the flag says
/// more exist.
fn templates(root: &Path, tree: &Tree) -> (Vec<EnvFile>, bool) {
    let mut found = tree
        .files
        .iter()
        .map(String::as_str)
        .filter(|rel| depth(rel) <= MAX_DEPTH && is_template_name(file_name(rel)));
    let files: Vec<EnvFile> = found
        .by_ref()
        .take(MAX_TEMPLATES)
        .map(|path| env_file(root, path, EnvFileKind::Template, false))
        .collect();
    (files, found.next().is_some())
}

fn env_file(root: &Path, rel: &str, kind: EnvFileKind, main_checkout: bool) -> EnvFile {
    let scan = match read_env(root, rel) {
        Some(bytes) => dotenv::scan_names(&bytes),
        None => dotenv::NameScan::default(),
    };
    EnvFile {
        path: rel.to_owned(),
        names: scan.names.into_iter().map(|(_, name)| name).collect(),
        kind,
        main_checkout,
        unparseable: scan.unparseable,
    }
}

/// Whether a file name is an env template's: it ends with `.example`, `.sample`, `.template` or
/// `.dist`, and what remains is `.env` or `env`, starts with `.env.`, or ends with `.env`, `-env`
/// or `_env` (`.env.example`, `.env.local.example`, `local-env.example`, `app.env.sample`).
/// Compared without case.
pub fn is_template_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".example", ".sample", ".template", ".dist"]
        .into_iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .is_some_and(|stem| {
            stem == "env"
                || stem.starts_with(".env.")
                || stem.ends_with(".env")
                || stem.ends_with("-env")
                || stem.ends_with("_env")
        })
}

/// A value file's path relative to its checkout root.
pub(crate) fn is_env_path(rel: &str) -> bool {
    let name = file_name(rel);
    if is_template_name(name) {
        return false;
    }
    match depth(rel) {
        1 => {
            name == ".env"
                || name == ".env.local"
                || (name.starts_with(".env.") && name.ends_with(".local"))
        }
        2 => name == ".env.local",
        _ => false,
    }
}

fn agent_docs(root: &Path) -> Vec<AgentDoc> {
    let mut docs = Vec::new();
    for rel in AGENT_DOCS {
        let Ok(metadata) = fs::symlink_metadata(root.join(rel)) else {
            continue;
        };
        let kind = if metadata.file_type().is_symlink() {
            symlink_target(root, rel).unwrap_or(AgentDocKind::File)
        } else if metadata.is_dir() {
            continue;
        } else if read_text(root, rel, MAX_READ).is_some_and(|text| imports_agents(&text)) {
            AgentDocKind::Imports {
                target: "AGENTS.md".into(),
            }
        } else {
            AgentDocKind::File
        };
        docs.push(AgentDoc {
            path: rel.to_owned(),
            kind,
        });
    }
    docs
}

/// The other agent-docs file a symlink resolves to, when it is one inside the root. Only paths
/// are compared; the target's content is never read.
fn symlink_target(root: &Path, rel: &str) -> Option<AgentDocKind> {
    let target = fs::canonicalize(root.join(rel)).ok()?;
    AGENT_DOCS
        .into_iter()
        .filter(|other| *other != rel)
        .find(|other| fs::canonicalize(root.join(other)).is_ok_and(|path| path == target))
        .map(|other| AgentDocKind::SymlinkTo {
            target: other.to_owned(),
        })
}

/// A line exactly `@AGENTS.md`, as Claude Code's import is (fix round 1, R1-7).
fn imports_agents(text: &str) -> bool {
    text.lines().any(|line| line == AGENTS_IMPORT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_names_keeps_the_smallest_and_stops_at_the_raw_cap() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..50 {
            fs::write(dir.path().join(format!("f{index:02}")), "").unwrap();
        }

        let (names, cut) = first_names(dir.path(), 5, 1_000);
        let names: Vec<&str> = names.iter().map(|name| name.to_str().unwrap()).collect();
        assert_eq!(names, ["f00", "f01", "f02", "f03", "f04"]);
        assert!(!cut);

        // Ten entries of fifty: five names are held, all of them from the first ten read, and
        // the cut is reported instead of the rest being enumerated.
        let (names, cut) = first_names(dir.path(), 5, 10);
        assert_eq!(names.len(), 5);
        assert!(cut, "ten entries read of fifty must report the cut");
        let names: Vec<&str> = names.iter().map(|name| name.to_str().unwrap()).collect();
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]), "{names:?}");

        // A tree smaller than the keep bound is held whole, sorted.
        let (names, cut) = first_names(dir.path(), 100, 1_000);
        assert_eq!(names.len(), 50);
        assert!(!cut);
    }

    /// T1-2: the buffer is allocated once and never grows, whatever the reader delivers.
    #[test]
    fn read_bounded_never_reallocates() {
        /// A reader that never ends: a file that keeps growing.
        struct Growing;
        impl Read for Growing {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = buf.len().min(7);
                buf[..n].fill(b'A');
                Ok(n)
            }
        }
        let cap = dotenv::SCAN_LIMIT + 1;
        let expected = vec![0u8; cap].capacity();
        let bytes = read_bounded(Growing, cap).unwrap();
        assert_eq!(bytes.len(), cap);
        assert_eq!(bytes.capacity(), expected);
        assert!(dotenv::scan_names(&bytes).truncated);

        // A real file that grows between the open and the read.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env.local");
        fs::write(&path, "A=1\n").unwrap();
        let file = open_regular(&path).unwrap();
        let mut more = fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut more, &vec![b'#'; cap + 4096]).unwrap();
        let bytes = read_bounded(file, cap).unwrap();
        assert_eq!(bytes.len(), cap);
        assert_eq!(bytes.capacity(), expected);
        let scan = dotenv::scan_names(&bytes);
        assert!(scan.truncated && scan.unparseable);
        assert_eq!(scan.names, vec![(1, "A".to_owned())]);

        // A short file: its length, the same allocation.
        fs::write(&path, "B=2\n").unwrap();
        let bytes = read_env_path(&path).unwrap();
        assert_eq!(&bytes[..], b"B=2\n");
        assert_eq!(bytes.capacity(), expected);
        assert!(!dotenv::scan_names(&bytes).truncated);
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_skips_a_fifo_and_a_symlink_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("package.json");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if !made.as_ref().is_ok_and(|status| status.success()) {
            eprintln!("note: mkfifo is unavailable ({made:?}); this case is skipped");
            return;
        }
        let outside = dir.path().join("outside.json");
        fs::write(&outside, "{\"dependencies\":{\"react-native\":\"1\"}}").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        // Called directly: no walk, no pre-filter. A plain `File::open` would block here.
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(open_regular(&fifo).is_none());
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("opening a FIFO must not block"),
            "a FIFO must be skipped"
        );
        assert!(
            open_regular(&link).is_none(),
            "a symlink must not be followed"
        );
        assert!(
            open_regular(dir.path()).is_none(),
            "a directory is not a file"
        );
        let file = open_regular(&outside).expect("a regular file opens");
        assert!(file.metadata().unwrap().is_file());
    }
}
