//! Init's share step (plan P6 Task 1, P1-2, P2-4; spec §10.2 step 4): a fresh clone is a new
//! project, so when another project on this machine is a clone of the same repository and holds
//! values for names this one misses, init lists the person's `hostler secret share` for them.
//!
//! - **Candidates** come from `projects.snapshot`: every other project whose common dir is an
//!   existing directory and whose repository config names the same `origin` as this checkout's.
//!   The projects are put in a fixed order first (the newest workspace's `last_seen_ms`, newest
//!   first, then the common dir); at most [`MAX_CONFIGS`] configs are read and at most
//!   [`MAX_INSPECTED`] candidates are inspected.
//! - **A config** is read through detect's no-follow, non-blocking opener (a symlink, a FIFO, a
//!   socket, a device or a directory is not read and that project is no candidate), at most
//!   [`MAX_CONFIG`] bytes, and only `[remote "origin"] url` and `[core] bare` are taken from it.
//!   `include`s and `insteadOf` are not followed. The `url` is reduced at once to an
//!   [`OriginKey`] (scheme, host, path; any userinfo dropped): the raw URL is never kept past
//!   [`origin_key`], never logged, never put in an error, a report field or a step, and the file's
//!   bytes are erased when the read ends. Only keys are compared; none is emitted.
//! - **Inspection** is one `secret.list { declared: [] }` per candidate, reduced at once to the
//!   names it holds itself. Values never cross: `secret.list` returns none.
//! - **"Could not inspect" is never "nothing to share":** a missing name with no listed source
//!   while some candidate was locked or failed gives `init.secrets.share.unknown`.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::client::Client;
use crate::contract::ErrorCode;
use crate::contract::doctor::Who;
use crate::contract::init::{ShareCandidate, ShareOutcome, Step};
use crate::contract::projects::{ProjectView, ProjectsSnapshot};
use crate::contract::secrets::{ProjectRef, SecretList, SecretSource, SecretState};
use crate::contract::wire::Request;
use crate::project::display_path;

use super::detect::{main_of_common_dir, open_regular};
use super::{Shell, join_argv};

/// At most this much of a repository config is read.
pub const MAX_CONFIG: u64 = 64 * 1024;
/// At most this many other projects' configs are read per run.
pub const MAX_CONFIGS: usize = 32;
/// At most this many candidates are inspected with `secret.list` per run.
pub const MAX_INSPECTED: usize = 8;

/// A repository's `origin`, reduced: the scheme family, the host (lowercased, no userinfo, no
/// default port) and the path (no leading or trailing `/`, no `.git`). `git@h:a/b.git`,
/// `ssh://git@h/a/b` and `ssh://h/a/b/` are one key; `https://h/a/b` is another. Never emitted.
#[derive(Clone, PartialEq, Eq)]
pub struct OriginKey {
    scheme: &'static str,
    host: String,
    path: String,
}

impl std::fmt::Debug for OriginKey {
    /// Neither the host nor the path is printed, even in a debug line.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OriginKey(..)")
    }
}

/// What a repository config says about `origin`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The config could not be read as a regular file (absent, a symlink, a FIFO, …).
    NoConfig,
    /// No `[remote "origin"] url`.
    Absent,
    /// A `url` that does not parse; nothing of it is kept ("origin unreadable").
    Unreadable,
    Key(OriginKey),
}

/// The two things init takes from a repository config.
#[derive(Default)]
struct RepoConfig {
    origin: Option<Option<OriginKey>>,
    bare: bool,
}

/// `<common_dir>/config`'s `origin`.
pub fn origin_of(common_dir: &Path) -> Origin {
    match read_config(common_dir) {
        None => Origin::NoConfig,
        Some(config) => match config.origin {
            None => Origin::Absent,
            Some(None) => Origin::Unreadable,
            Some(Some(key)) => Origin::Key(key),
        },
    }
}

/// Whether `<common_dir>/config` says `core.bare = true`; an unreadable config is not bare.
pub fn is_bare(common_dir: &Path) -> bool {
    read_config(common_dir).is_some_and(|config| config.bare)
}

/// The config through the no-follow opener, at most [`MAX_CONFIG`] bytes, erased after the parse
/// (one fixed buffer, never reallocated: `detect::read_bounded`). When the file is longer, the
/// line the cut falls in is dropped: a URL cut in half is not read as another one.
fn read_config(common_dir: &Path) -> Option<RepoConfig> {
    let file = open_regular(&common_dir.join("config"))?;
    let mut bytes = super::detect::read_bounded(file, MAX_CONFIG as usize + 1)?;
    if bytes.len() as u64 > MAX_CONFIG {
        let whole = bytes[..MAX_CONFIG as usize]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        bytes.truncate(whole);
    }
    Some(parse_config(&bytes))
}

/// Which section a config line is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Origin,
    Core,
    Other,
}

/// The `[remote "origin"] url` (the first one) and `[core] bare` of a git config file. Lines that
/// are not UTF-8 are skipped; `include` and `insteadOf` are not followed.
fn parse_config(bytes: &[u8]) -> RepoConfig {
    let mut config = RepoConfig::default();
    let mut section = Section::Other;
    for raw in bytes.split(|byte| *byte == b'\n') {
        let Ok(line) = std::str::from_utf8(raw) else {
            continue;
        };
        let mut line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let Some(end) = header.find(']') else {
                section = Section::Other;
                continue;
            };
            section = classify_header(&header[..end]);
            line = header[end + 1..].trim();
            if line.is_empty() {
                continue;
            }
        }
        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => (line, "true"),
        };
        match section {
            Section::Origin if key.eq_ignore_ascii_case("url") && config.origin.is_none() => {
                let value = unquote(value);
                config.origin = Some(origin_key(&value));
            }
            Section::Core if key.eq_ignore_ascii_case("bare") => {
                config.bare = matches!(
                    unquote(value).to_ascii_lowercase().as_str(),
                    "true" | "yes" | "on" | "1"
                );
            }
            _ => {}
        }
    }
    config
}

/// `remote "origin"` (and the old `remote.origin`) is the origin; `core` is core.
fn classify_header(header: &str) -> Section {
    let header = header.trim();
    let (name, sub) = match header.split_once(char::is_whitespace) {
        Some((name, sub)) => (name, Some(sub.trim())),
        None => match header.split_once('.') {
            Some((name, sub)) => (name, Some(sub)),
            None => (header, None),
        },
    };
    if name.eq_ignore_ascii_case("core") && sub.is_none() {
        return Section::Core;
    }
    if !name.eq_ignore_ascii_case("remote") {
        return Section::Other;
    }
    match sub {
        Some("\"origin\"") => Section::Origin,
        // The deprecated `[remote.origin]` form compares the subsection without case.
        Some(sub) if !sub.starts_with('"') && sub.eq_ignore_ascii_case("origin") => Section::Origin,
        _ => Section::Other,
    }
}

/// A config value: a quoted part with `\"` and `\\` escapes, or the text up to an unquoted `#` or
/// `;`, trimmed. Held so it is erased when dropped: an origin URL may carry a token.
fn unquote(value: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(value.len()));
    let mut quoted = false;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            },
            '#' | ';' if !quoted => break,
            c => out.push(c),
        }
    }
    let trimmed = out.trim().to_owned();
    Zeroizing::new(trimmed)
}

/// An origin URL reduced to its key; `None` when it does not parse. Nothing of the URL outlives
/// this function except the key.
pub fn origin_key(url: &str) -> Option<OriginKey> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = match scheme.to_ascii_lowercase().as_str() {
            "ssh" | "git+ssh" | "ssh+git" => "ssh",
            "https" => "https",
            "http" => "http",
            "git" => "git",
            "file" => "file",
            _ => return None,
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, ""),
        };
        let host = host_of(authority, scheme);
        if scheme != "file" && host.is_empty() {
            return None;
        }
        return Some(key(scheme, host, path));
    }
    // `[user@]host:path`: git's scp-like form, when the `:` comes before any `/` (and is not a
    // Windows drive letter).
    if let Some((authority, path)) = url.split_once(':')
        && !authority.contains('/')
        && !authority.contains('\\')
        && !(authority.len() == 1 && authority.chars().all(|c| c.is_ascii_alphabetic()))
    {
        let host = host_of(authority, "ssh");
        if host.is_empty() {
            return None;
        }
        return Some(key("ssh", host, path));
    }
    // A local path.
    Some(key("file", String::new(), url))
}

/// The host of an authority: the userinfo (up to the last `@`) dropped, lowercased, without the
/// scheme's default port.
fn host_of(authority: &str, scheme: &str) -> String {
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let default = match scheme {
        "ssh" => ":22",
        "https" => ":443",
        "http" => ":80",
        "git" => ":9418",
        _ => "",
    };
    match host.strip_suffix(default) {
        Some(bare) if !default.is_empty() => bare.to_owned(),
        _ => host,
    }
}

fn key(scheme: &'static str, host: String, path: &str) -> OriginKey {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let path = path.replace('\\', "/");
    let mut path = path.trim_end_matches('/');
    if let Some(stem) = path.strip_suffix(".git") {
        path = stem.trim_end_matches('/');
    }
    let path = if scheme == "file" {
        path.to_owned()
    } else {
        path.trim_start_matches('/').to_owned()
    };
    OriginKey { scheme, host, path }
}

// ---------------------------------------------------------------------------------------------
// The inspection

/// Every other project of the snapshot that is a clone of `origin`, inspected in order. `Err`
/// with the code when the snapshot could not be had — the call failed or timed out, the
/// connection was lost, or the answer does not decode — which is never "no candidates" (fix
/// round 1, T1-3).
pub(crate) async fn inspect(
    client: &mut Client,
    this_common_dir: &Path,
    origin: &OriginKey,
) -> Result<Inspected, ErrorCode> {
    let value = client
        .call(Request::ProjectsSnapshot)
        .await
        .map_err(|e| e.code)?;
    let snapshot: ProjectsSnapshot =
        serde_json::from_value(value).map_err(|_| ErrorCode::Internal)?;
    let this = std::fs::canonicalize(this_common_dir).unwrap_or(this_common_dir.to_path_buf());
    let mut projects: Vec<&ProjectView> = snapshot
        .projects
        .iter()
        .filter(|view| !same_dir(Path::new(&view.info.common_dir), &this))
        .collect();
    // The snapshot's order is not trusted: newest workspace first, then the common dir.
    projects.sort_by(|a, b| {
        newest_seen(b)
            .cmp(&newest_seen(a))
            .then_with(|| a.info.common_dir.cmp(&b.info.common_dir))
    });
    let mut configs = 0;
    let mut inspected = Vec::new();
    let mut gaps = Gaps::default();
    let exists = |view: &ProjectView| {
        std::fs::metadata(&view.info.common_dir).is_ok_and(|metadata| metadata.is_dir())
    };
    for view in projects {
        if !exists(view) {
            continue;
        }
        // A cap with a project still to look at: not every clone was checked (C-2).
        if inspected.len() == MAX_INSPECTED || configs == MAX_CONFIGS {
            gaps.candidate_limit = inspected.len() == MAX_INSPECTED;
            gaps.config_limit = configs == MAX_CONFIGS;
            break;
        }
        let dir = PathBuf::from(&view.info.common_dir);
        configs += 1;
        match origin_of(&dir) {
            Origin::Key(key) if key == *origin => {}
            // Read, and another repository or none: not a clone.
            Origin::Key(_) | Origin::Absent => continue,
            // Could not be read (a symlink, a FIFO, a directory, absent) or classified: it may
            // be a clone (C-2).
            Origin::NoConfig | Origin::Unreadable => {
                gaps.unreadable_configs += 1;
                continue;
            }
        }
        let Some(main) = candidate_root(&dir, view) else {
            inspected.push(ShareCandidate {
                root: display_path(&dir),
                outcome: ShareOutcome::Failed {
                    code: ErrorCode::NotInProject,
                },
            });
            continue;
        };
        let request = Request::SecretList {
            project: ProjectRef {
                common_dir: view.info.common_dir.clone(),
                name: view.info.name.clone(),
            },
            declared: Vec::new(),
        };
        let outcome = match client.call(request).await {
            Ok(value) => match serde_json::from_value::<SecretList>(value) {
                Ok(list) => ShareOutcome::Listed {
                    set: list
                        .secrets
                        .into_iter()
                        // Only a value the candidate holds itself can be shared on: `share`
                        // refuses a name that is shared into the source.
                        .filter(|secret| {
                            secret.state == SecretState::Set
                                && matches!(secret.source, Some(SecretSource::Own))
                        })
                        .map(|secret| secret.name)
                        .collect(),
                },
                Err(_) => ShareOutcome::Failed {
                    code: ErrorCode::Internal,
                },
            },
            Err(e) => match e.code {
                ErrorCode::SecretsLocked => ShareOutcome::Locked,
                ErrorCode::ProjectNotApproved => ShareOutcome::NotApproved,
                code => ShareOutcome::Failed { code },
            },
        };
        inspected.push(ShareCandidate {
            root: display_path(&main),
            outcome,
        });
    }
    Ok(Inspected {
        candidates: inspected,
        gaps,
    })
}

/// What [`inspect`] found: the inspected candidates, and what it could not look at.
pub(crate) struct Inspected {
    pub candidates: Vec<ShareCandidate>,
    pub gaps: Gaps,
}

/// Why an inspection is incomplete (C-2); all clear means it is complete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Gaps {
    pub config_limit: bool,
    pub candidate_limit: bool,
    pub unreadable_configs: usize,
}

impl Gaps {
    pub fn any(&self) -> bool {
        self.config_limit || self.candidate_limit || self.unreadable_configs > 0
    }

    /// What was not looked at, for a step's text.
    fn text(&self) -> String {
        let mut parts = Vec::new();
        if self.config_limit {
            parts.push(format!("only the first {MAX_CONFIGS} projects were read"));
        }
        if self.candidate_limit {
            parts.push(format!(
                "only the first {MAX_INSPECTED} clones were inspected"
            ));
        }
        if self.unreadable_configs > 0 {
            parts.push(format!(
                "{} project config(s) could not be read",
                self.unreadable_configs
            ));
        }
        parts.join(", ")
    }
}

/// The newest `last_seen_ms` of a project's workspaces; a project without one sorts last.
fn newest_seen(view: &ProjectView) -> Option<i64> {
    view.workspaces.iter().map(|ws| ws.last_seen_ms).max()
}

/// A candidate's main checkout: the checkout whose `.git` its common dir is, else its newest
/// workspace that still exists.
fn candidate_root(common_dir: &Path, view: &ProjectView) -> Option<PathBuf> {
    if let Some(main) = main_of_common_dir(common_dir) {
        return Some(main);
    }
    let mut workspaces: Vec<_> = view.workspaces.iter().collect();
    workspaces.sort_by_key(|ws| std::cmp::Reverse(ws.last_seen_ms));
    workspaces
        .into_iter()
        .map(|ws| PathBuf::from(&ws.path))
        .find(|path| std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()))
}

fn same_dir(a: &Path, canonical_b: &Path) -> bool {
    match std::fs::canonicalize(a) {
        Ok(a) => a == canonical_b,
        Err(_) => a == canonical_b,
    }
}

// ---------------------------------------------------------------------------------------------
// The steps

/// The person's share steps for the `missing` names: one per name a listed candidate holds (the
/// first in the inspection order), and one `init.secrets.share.unknown` when a name has no
/// listed source while some candidate could not be inspected, or the clones could not be looked
/// up at all (`lookup_failed`, T1-3).
pub(crate) fn share_steps(
    candidates: &[ShareCandidate],
    lookup_failed: Option<ErrorCode>,
    gaps: Gaps,
    missing: &[String],
    this_root: &Path,
    shell: Shell,
) -> Vec<Step> {
    let mut steps = Vec::new();
    let target = display_path(this_root);
    let mut unsourced = false;
    for name in missing {
        let source = candidates.iter().find(|candidate| {
            matches!(&candidate.outcome, ShareOutcome::Listed { set } if set.contains(name))
        });
        let Some(source) = source else {
            unsourced = true;
            continue;
        };
        let argv: Vec<String> = ["hostler", "secret", "share", "--to", &target, name.as_str()]
            .map(str::to_owned)
            .to_vec();
        steps.push(Step {
            id: format!("init.secrets.share.{name}"),
            who: Who::Person,
            text: format!(
                "in {}: share {name} with this clone (the person's command)",
                source.root
            ),
            command: Some(join_argv(&argv, shell)),
            argv: Some(argv),
        });
    }
    if unsourced && let Some(code) = lookup_failed {
        steps.push(Step {
            id: "init.secrets.share.unknown".into(),
            who: Who::Person,
            text: format!(
                "the other clones of this repository could not be looked up (failed: {}); run \
                 hostler init again (hostler doctor checks the service)",
                code_name(code)
            ),
            command: None,
            argv: None,
        });
        return steps;
    }
    let unknown: Vec<String> = candidates
        .iter()
        .filter_map(|candidate| match &candidate.outcome {
            ShareOutcome::Locked => Some("locked".to_owned()),
            ShareOutcome::Failed { code } => Some(format!("failed: {}", code_name(*code))),
            ShareOutcome::Listed { .. } | ShareOutcome::NotApproved => None,
        })
        .collect();
    let not_inspected = (unsourced && !unknown.is_empty()).then(|| {
        format!(
            "{} clone(s) of this repository could not be inspected ({})",
            unknown.len(),
            unknown.join(", ")
        )
    });
    // C-2: when not every clone was looked at, every missing name may be held in one that was
    // not, listed source or not.
    let not_checked = (gaps.any() && !missing.is_empty()).then(|| {
        format!(
            "not every clone of this repository was inspected ({}), so another clone may hold \
             {}",
            gaps.text(),
            missing.join(", ")
        )
    });
    let text = match (not_inspected, not_checked) {
        (None, None) => return steps,
        (Some(inspected), None) => {
            format!("{inspected}; unlock the database (hostler unlock) and run hostler init again")
        }
        (None, Some(checked)) => format!(
            "{checked}; in a clone you know of, the person sees what it holds with hostler \
             secret list"
        ),
        (Some(inspected), Some(checked)) => format!(
            "{inspected}; {checked}; unlock the database (hostler unlock) and run hostler init \
             again"
        ),
    };
    steps.push(Step {
        id: "init.secrets.share.unknown".into(),
        who: Who::Person,
        text,
        command: None,
        argv: None,
    });
    steps
}

/// An error code's wire name (`not_in_project`).
fn code_name(code: ErrorCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_of(url: &str) -> OriginKey {
        origin_key(url).unwrap_or_else(|| panic!("{url} does not parse"))
    }

    #[test]
    fn ssh_forms_are_one_key_and_https_another() {
        let scp = key_of("git@h:a/b.git");
        assert_eq!(key_of("ssh://git@h/a/b"), scp);
        assert_eq!(key_of("ssh://h/a/b/"), scp);
        assert_eq!(key_of("ssh://git@H:22/a/b.git"), scp);
        assert_eq!(key_of("git+ssh://h/a/b"), scp);
        let https = key_of("https://h/a/b.git");
        assert_ne!(https, scp);
        assert_eq!(key_of("https://user:token@H/a/b/"), https);
        assert_eq!(key_of("https://h:443/a/b"), https);
        assert_ne!(key_of("https://h/a/c"), https);
        assert_ne!(key_of("https://g/a/b"), https);
        assert_ne!(key_of("http://h/a/b"), https);
        // A local path is a key of its own; a Windows drive is not a host.
        assert_eq!(key_of("/srv/repo.git"), key_of("/srv/repo/"));
        assert_ne!(key_of("/srv/repo.git"), key_of("/srv/other.git"));
        assert_eq!(key_of(r"C:\repos\a.git").scheme, "file");
        assert_eq!(origin_key("ftp+x://h/a"), None);
        assert_eq!(origin_key("ssh:///a/b"), None);
        assert_eq!(origin_key(""), None);
    }

    #[test]
    fn a_key_never_prints_its_parts() {
        let key = key_of("https://p6user:hunter2-token@example.test/a/b.git");
        let shown = format!("{key:?} {:?}", Origin::Key(key.clone()));
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(!shown.contains("example"), "{shown}");
        assert!(!key.host.contains('@') && !key.host.contains("hunter2"));
    }

    #[test]
    fn the_config_gives_the_first_origin_url_and_bare() {
        let config = parse_config(
            b"[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = git@h:x/y.git\n\
              [remote \"origin\"]\n\turl = \"git@h:a/b.git\" ; a comment\n\
              \turl = git@h:other.git\n[branch \"main\"]\n\tremote = origin\n",
        );
        assert_eq!(config.origin, Some(Some(key_of("git@h:a/b.git"))));
        assert!(!config.bare);
        let bare = parse_config(b"[core]\n\tbare = true\n");
        assert!(bare.bare);
        assert_eq!(bare.origin, None);
        // The deprecated form, case-insensitive section names, a value-less key.
        let old = parse_config(b"[Remote.Origin]\n  URL = https://h/a/b\n[CORE]\nbare\n");
        assert_eq!(old.origin, Some(Some(key_of("https://h/a/b"))));
        assert!(old.bare);
        // An unparseable url is "unreadable", a quoted subsection is case-sensitive, and a
        // line that is not UTF-8 is skipped.
        assert_eq!(
            parse_config(b"[remote \"origin\"]\nurl = ftp+x://h/a\n").origin,
            Some(None)
        );
        assert_eq!(
            parse_config(b"[remote \"Origin\"]\nurl = git@h:a\n").origin,
            None
        );
        let mut bytes = b"[remote \"origin\"]\nurl = git@h:\xff\n".to_vec();
        bytes.extend_from_slice(b"url = git@h:a/b\n");
        assert_eq!(parse_config(&bytes).origin, Some(Some(key_of("git@h:a/b"))));
    }

    #[test]
    fn a_config_is_read_to_64_kib_and_a_cut_line_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = b"[remote \"origin\"]\n".to_vec();
        while config.len() < MAX_CONFIG as usize - 10 {
            config.extend_from_slice(b"\t# padding\n");
        }
        // The url line straddles the cut: it is dropped, not read as `git@h:a`.
        config.extend_from_slice(b"\turl = git@h:a/b/c/d/e/f.git\n");
        std::fs::write(dir.path().join("config"), &config).unwrap();
        assert_eq!(origin_of(dir.path()), Origin::Absent);
        // Within the limit it is read.
        std::fs::write(
            dir.path().join("config"),
            b"[remote \"origin\"]\n\turl = git@h:a/b.git\n",
        )
        .unwrap();
        assert_eq!(origin_of(dir.path()), Origin::Key(key_of("git@h:a/b")));
        // No config at all.
        std::fs::remove_file(dir.path().join("config")).unwrap();
        assert_eq!(origin_of(dir.path()), Origin::NoConfig);
    }

    #[test]
    fn steps_name_the_first_listed_source_and_never_hide_the_unknown() {
        let listed = |root: &str, set: &[&str]| ShareCandidate {
            root: root.into(),
            outcome: ShareOutcome::Listed {
                set: set.iter().map(|name| (*name).to_owned()).collect(),
            },
        };
        let candidates = vec![
            listed("/w/new", &["B"]),
            listed("/w/old", &["A", "B"]),
            ShareCandidate {
                root: "/w/locked".into(),
                outcome: ShareOutcome::Locked,
            },
        ];
        let missing = vec!["A".to_owned(), "B".to_owned()];
        let steps = share_steps(
            &candidates,
            None,
            Gaps::default(),
            &missing,
            Path::new("/w/me"),
            Shell::Posix,
        );
        let ids: Vec<&str> = steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, ["init.secrets.share.A", "init.secrets.share.B"]);
        assert_eq!(
            steps[0].text,
            "in /w/old: share A with this clone (the person's command)"
        );
        assert_eq!(
            steps[1].text,
            "in /w/new: share B with this clone (the person's command)"
        );
        assert_eq!(steps[0].who, Who::Person);
        assert_eq!(
            steps[0].argv.as_deref().unwrap(),
            ["hostler", "secret", "share", "--to", "/w/me", "A"]
        );
        assert_eq!(
            steps[0].command.as_deref(),
            Some("hostler secret share --to /w/me A")
        );

        // A name nobody lists, while one candidate was locked and one failed.
        let missing = vec!["C".to_owned()];
        let mut with_failed = candidates.clone();
        with_failed.push(ShareCandidate {
            root: "/w/gone".into(),
            outcome: ShareOutcome::Failed {
                code: ErrorCode::NotInProject,
            },
        });
        let steps = share_steps(
            &with_failed,
            None,
            Gaps::default(),
            &missing,
            Path::new("/w/me"),
            Shell::Posix,
        );
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].id, "init.secrets.share.unknown");
        assert_eq!(
            steps[0].text,
            "2 clone(s) of this repository could not be inspected (locked, failed: \
             not_in_project); unlock the database (hostler unlock) and run hostler init again"
        );
        // Only listed and unapproved candidates: nothing to say.
        let quiet = vec![
            listed("/w/a", &[]),
            ShareCandidate {
                root: "/w/b".into(),
                outcome: ShareOutcome::NotApproved,
            },
        ];
        assert!(
            share_steps(
                &quiet,
                None,
                Gaps::default(),
                &missing,
                Path::new("/w/me"),
                Shell::Posix
            )
            .is_empty()
        );

        // T1-3: the clones could not be looked up at all: the unknown step, never nothing.
        let steps = share_steps(
            &[],
            Some(ErrorCode::ServiceUnavailable),
            Gaps::default(),
            &missing,
            Path::new("/w/me"),
            Shell::Posix,
        );
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].id, "init.secrets.share.unknown");
        assert_eq!(steps[0].who, Who::Person);
        assert_eq!(
            steps[0].text,
            "the other clones of this repository could not be looked up (failed: \
             service_unavailable); run hostler init again (hostler doctor checks the service)"
        );
        // C-2: an incomplete inspection adds the unknown step beside a listed source, for every
        // missing name; with a locked candidate too, both are said.
        let gaps = Gaps {
            config_limit: false,
            candidate_limit: true,
            unreadable_configs: 1,
        };
        let missing = vec!["A".to_owned(), "B".to_owned()];
        let steps = share_steps(
            &candidates,
            None,
            gaps,
            &missing,
            Path::new("/w/me"),
            Shell::Posix,
        );
        let ids: Vec<&str> = steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "init.secrets.share.A",
                "init.secrets.share.B",
                "init.secrets.share.unknown"
            ]
        );
        assert_eq!(
            steps[2].text,
            "not every clone of this repository was inspected (only the first 8 clones were \
             inspected, 1 project config(s) could not be read), so another clone may hold A, B; \
             in a clone you know of, the person sees what it holds with hostler secret list"
        );
        let missing = vec!["C".to_owned()];
        let gaps = Gaps {
            config_limit: true,
            candidate_limit: false,
            unreadable_configs: 0,
        };
        let steps = share_steps(
            &candidates,
            None,
            gaps,
            &missing,
            Path::new("/w/me"),
            Shell::Posix,
        );
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0].text,
            "1 clone(s) of this repository could not be inspected (locked); not every clone of \
             this repository was inspected (only the first 32 projects were read), so another \
             clone may hold C; unlock the database (hostler unlock) and run hostler init again"
        );

        // Nothing missing: nothing to say, even then.
        assert!(
            share_steps(
                &[],
                Some(ErrorCode::Internal),
                Gaps::default(),
                &[],
                Path::new("/w/me"),
                Shell::Posix
            )
            .is_empty()
        );
    }
}
