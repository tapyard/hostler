//! `hostler init`'s report (plan P4 Task 1; bodies in Tasks 3 and 5). A serialisable contract
//! type that no service method carries: it serves `init --json` and P5. It never holds a secret
//! value: env files contribute names only.
//!
//! Every enum that carries data is internally tagged with `kind`, in snake_case. An
//! `AgentDoc` flattens its `AgentDocKind`, so it has one discriminator:
//! `{"path": "CLAUDE.md", "kind": "symlink_to", "target": "AGENTS.md"}`.

use serde::{Deserialize, Serialize};

use crate::contract::ErrorCode;
use crate::contract::devices::Platform;
use crate::contract::doctor::Who;

/// What `hostler init` found, proposes and (with `--write`) did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct InitReport {
    /// The checkout root init ran for.
    pub root: String,
    pub detected: Detected,
    pub config: ConfigState,
    /// The proposed `hostler.toml`, only when the checkout has none.
    pub proposed_toml: Option<String>,
    pub docs: Vec<DocsChange>,
    pub steps: Vec<Step>,
    /// The other clones of this repository whose secrets init inspected for the share step
    /// (P6), in the order they were inspected; names and set state only.
    #[serde(default)]
    pub share_candidates: Vec<ShareCandidate>,
    /// Whether the share step could look the other clones up at all (fix round 1, T1-3): a
    /// failed `projects.snapshot` is `failed`, never an empty list.
    #[serde(default)]
    pub share_inspection: ShareInspection,
    /// The paths written; empty without `--write`.
    pub written: Vec<String>,
    pub service: ServiceAction,
}

/// The state of the checkout's `hostler.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigState {
    Absent,
    Valid,
    Invalid { problems: Vec<LineProblem> },
}

/// One problem of a file, by line; the message never quotes a value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct LineProblem {
    pub line: usize,
    pub message: String,
}

/// What init does (or would do) to one agent-docs file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct DocsChange {
    /// Relative to the checkout root.
    pub path: String,
    pub action: DocsAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocsAction {
    /// The file is absent and is created holding only the block.
    Create,
    /// The file has no block; the block is appended.
    Insert,
    /// The block differs and is replaced in place.
    Update,
    /// The block is already current.
    Unchanged,
    /// No block: the file links to or imports `path`, which has it.
    CoveredBy { path: String },
}

/// One step for the agent or the person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Step {
    /// Stable, e.g. `init.device_rules`, `init.secrets.JACKETT_API_KEY`.
    pub id: String,
    pub who: Who,
    pub text: String,
    /// The command as a person or an agent types it (paths quoted).
    pub command: Option<String>,
    /// The same command as an argument vector, so nothing need parse `command`.
    pub argv: Option<Vec<String>>,
}

/// What init did, or would do, about the service (R1-11, R2-1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServiceAction {
    /// Reachable with a matching contract; nothing to do.
    Running,
    /// Preview (or `--write` with a dev build, D-Q2): an absent or outdated registration.
    WouldInstall {
        /// The binary running init is a dev build, so init lists `hostler service install`
        /// instead of installing (D-Q2).
        #[serde(default)]
        dev_build: bool,
    },
    /// Preview: a Current registration whose service is down.
    WouldStart,
    /// Preview: a Current registration and an older, locked running service.
    WouldReplace,
    /// `--write`: the older service was stopped atomically and the registered one started.
    Replaced,
    /// A contract mismatch where nothing was stopped; `direction` is `newer`, `older` or
    /// `unknown` (this client against the service).
    MismatchKept {
        direction: String,
        message: String,
    },
    /// `--write` installed the registration (and the manager started the service).
    Installed,
    /// `--write` started a Current registration through the manager.
    Started,
    StartFailed {
        message: String,
    },
    /// Busy, unlocked or unknown lock state, a newer service, a custom home.
    InstallRefused {
        message: String,
    },
    /// E.g. `sandbox_denied`: nothing was attempted.
    Unreachable {
        reason: String,
    },
}

/// What init detected in the checkout.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Detected {
    pub toolchains: Vec<Toolchain>,
    pub apps: Vec<DetectedApp>,
    /// Names only, never values.
    pub env_files: Vec<EnvFile>,
    /// More env templates exist than init reads (20); the first ones in the walk's order are
    /// listed.
    #[serde(default)]
    pub more_templates: bool,
    /// Whether the project's main checkout was found from this checkout, and if not, why its
    /// files were not read (fix round 1, T1-1).
    #[serde(default)]
    pub main_checkout: MainCheckout,
    pub agent_docs: Vec<AgentDoc>,
}

/// The project's main checkout as seen from this one (P6, fix round 1 T1-1). Its value files
/// are read only when it is `found`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MainCheckout {
    /// This checkout's `.git` is a directory: it is a main checkout (or a plain clone) itself.
    #[default]
    NotAWorktree,
    /// A linked worktree of the checkout at `root`, proven both ways.
    Found { root: String },
    /// This checkout's `.git` is a gitfile, but the main checkout could not be proven; nothing
    /// outside this checkout was read.
    Refused { reason: MainRefusal },
}

/// Why a main checkout was not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MainRefusal {
    /// The gitfile does not point to `<common>/worktrees/<name>`: a root gitfile, a
    /// `--separate-git-dir`, or a symlinked `.git`.
    NotAWorktreeGitdir,
    /// `<common>/worktrees/<name>/gitdir` is missing or does not point back to this checkout's
    /// `.git`.
    BackPointerMismatch,
    /// The worktree's `commondir` resolves somewhere other than `<common>`.
    CommondirElsewhere,
    /// `<common>` is not a real `<main>/.git` directory.
    NotAMainGitDir,
    /// The repository is bare: there is no main checkout.
    Bare,
    /// A component of the gitfile's target (`<common>/worktrees/<name>`, `worktrees`, `<common>`
    /// or `<main>`) or this checkout's `.git` is a symlink or a reparse point (fix round 2, R1).
    Symlink,
    /// The main checkout or its `.git` changed between the proof and the end of the reads; every
    /// result from it was dropped (fix round 2, R2).
    Changed,
}

/// What the share step could learn about the other clones (P6, fix round 1 T1-3).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShareInspection {
    /// Not attempted: no service, no missing name, or no readable `origin` here.
    #[default]
    NotRun,
    /// `projects.snapshot` answered and every other project was looked at; `share_candidates` is
    /// what was inspected.
    Done,
    /// `projects.snapshot` answered, but not every clone could be looked at (P6-L16, C-2): a cap
    /// was hit with projects left over, or a project's git config could not be read or its
    /// `origin` classified. `share_candidates` is what was inspected; another clone may hold
    /// what is missing.
    Incomplete {
        /// 32 project configs were read and more projects were left.
        config_limit: bool,
        /// 8 clones were inspected and more projects were left.
        candidate_limit: bool,
        /// Projects whose config could not be read or whose `origin` does not parse.
        unreadable_configs: usize,
    },
    /// The service could not be asked or its answer not read (a failed or timed-out call, a
    /// lost connection, an answer that does not decode): nothing is known about other clones.
    Failed { code: ErrorCode },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Toolchain {
    pub kind: ToolchainKind,
    /// The file that shows it, relative to the root.
    pub evidence: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ToolchainKind {
    Gradle,
    KotlinMultiplatform,
    AndroidApp,
    ReactNative,
    Xcode,
    CocoaPods,
    Cargo,
    Node,
}

/// An app id found in the build files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct DetectedApp {
    pub platform: Platform,
    pub id: String,
    /// Relative to the root.
    pub evidence: String,
}

/// An env file and the names it defines; never a value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct EnvFile {
    /// Relative to the root it lives in: this checkout's, or the main checkout's when
    /// `main_checkout` is set.
    pub path: String,
    pub names: Vec<String>,
    /// A value file (`.env.local`) or a template (`.env.example`, `local-env.example`).
    #[serde(default)]
    pub kind: EnvFileKind,
    /// The file is in the project's main checkout, seen from a linked worktree (P6).
    #[serde(default)]
    pub main_checkout: bool,
    /// Some line could not be read as `NAME=` (the names of the other lines are still listed),
    /// or the file was larger than hostler reads. Never which line or what it holds.
    #[serde(default)]
    pub unparseable: bool,
}

/// What an env file is for (P6).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum EnvFileKind {
    /// It holds values: `secret import` takes it in.
    #[default]
    Values,
    /// It names the variables and their purposes; it gets no import step.
    Template,
}

/// Another clone of this repository on this machine (the same `origin`), as init's share step
/// inspected it (P6, spec §10.2 step 4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ShareCandidate {
    /// The candidate's main checkout, where the person runs `hostler secret share`.
    pub root: String,
    pub outcome: ShareOutcome,
}

/// What `secret.list` answered for a candidate: the names it holds, or why it could not say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShareOutcome {
    /// The names the candidate holds a value of itself (never a value).
    Listed { set: Vec<String> },
    /// The secrets database is locked.
    Locked,
    /// The candidate project is not approved.
    NotApproved,
    /// Anything else, with its code.
    Failed { code: ErrorCode },
}

/// An agent-docs file at the root. On the wire its kind is flattened into it, one
/// discriminator: `{"path": "AGENTS.md", "kind": "file"}`, `{"path": "CLAUDE.md", "kind":
/// "symlink_to", "target": "AGENTS.md"}`, `{"path": "CLAUDE.md", "kind": "imports", "target":
/// "AGENTS.md"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct AgentDoc {
    /// Relative to the root.
    pub path: String,
    #[serde(flatten)]
    pub kind: AgentDocKind,
}

/// The `kind` of an `AgentDoc`. The other file is `target` (not `path`, which is the doc's
/// own path once flattened), relative to the root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentDocKind {
    File,
    /// A symlink to another agent-docs file inside the root.
    SymlinkTo {
        target: String,
    },
    /// A line `@AGENTS.md` (Claude Code's import).
    Imports {
        target: String,
    },
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn every_service_action() -> Vec<ServiceAction> {
        vec![
            ServiceAction::Running,
            ServiceAction::WouldInstall { dev_build: true },
            ServiceAction::WouldStart,
            ServiceAction::WouldReplace,
            ServiceAction::Replaced,
            ServiceAction::MismatchKept {
                direction: "older".into(),
                message: "this hostler is older than the running service".into(),
            },
            ServiceAction::Installed,
            ServiceAction::Started,
            ServiceAction::StartFailed {
                message: "no answer".into(),
            },
            ServiceAction::InstallRefused {
                message: "custom home".into(),
            },
            ServiceAction::Unreachable {
                reason: "sandbox_denied".into(),
            },
        ]
    }

    fn report(service: ServiceAction, config: ConfigState) -> InitReport {
        InitReport {
            root: "/work/muse".into(),
            detected: Detected {
                toolchains: vec![
                    Toolchain {
                        kind: ToolchainKind::Gradle,
                        evidence: "settings.gradle.kts".into(),
                    },
                    Toolchain {
                        kind: ToolchainKind::KotlinMultiplatform,
                        evidence: "build.gradle.kts".into(),
                    },
                ],
                apps: vec![DetectedApp {
                    platform: Platform::Android,
                    id: "com.example.muse".into(),
                    evidence: "androidApp/build.gradle.kts".into(),
                }],
                env_files: vec![
                    EnvFile {
                        path: ".env.local".into(),
                        names: vec!["API_KEY".into(), "TOKEN".into()],
                        kind: EnvFileKind::Values,
                        main_checkout: true,
                        unparseable: false,
                    },
                    EnvFile {
                        path: "scripts/agent/local-env.example".into(),
                        names: vec!["API_KEY".into()],
                        kind: EnvFileKind::Template,
                        main_checkout: false,
                        unparseable: true,
                    },
                ],
                more_templates: false,
                main_checkout: MainCheckout::Found {
                    root: "/work/muse-main".into(),
                },
                agent_docs: vec![
                    AgentDoc {
                        path: "AGENTS.md".into(),
                        kind: AgentDocKind::File,
                    },
                    AgentDoc {
                        path: "CLAUDE.md".into(),
                        kind: AgentDocKind::SymlinkTo {
                            target: "AGENTS.md".into(),
                        },
                    },
                ],
            },
            config,
            proposed_toml: Some("[apps]\nandroid = [\"com.example.muse\"]\n".into()),
            docs: vec![
                DocsChange {
                    path: "AGENTS.md".into(),
                    action: DocsAction::Insert,
                },
                DocsChange {
                    path: "CLAUDE.md".into(),
                    action: DocsAction::CoveredBy {
                        path: "AGENTS.md".into(),
                    },
                },
            ],
            steps: vec![Step {
                id: "init.service".into(),
                who: Who::Agent,
                text: "register this hostler as the machine's service".into(),
                command: Some("'/a b/hostler' service install".into()),
                argv: Some(
                    ["/a b/hostler", "service", "install"]
                        .map(String::from)
                        .to_vec(),
                ),
            }],
            written: vec![],
            service,
            share_inspection: ShareInspection::Done,
            share_candidates: vec![
                ShareCandidate {
                    root: "/work/muse".into(),
                    outcome: ShareOutcome::Listed {
                        set: vec!["API_KEY".into()],
                    },
                },
                ShareCandidate {
                    root: "/work/muse-2".into(),
                    outcome: ShareOutcome::Failed {
                        code: ErrorCode::NotInProject,
                    },
                },
            ],
        }
    }

    #[test]
    fn init_report_round_trips_with_every_service_action() {
        for service in every_service_action() {
            for config in [
                ConfigState::Absent,
                ConfigState::Valid,
                ConfigState::Invalid {
                    problems: vec![LineProblem {
                        line: 3,
                        message: "unknown table [x]".into(),
                    }],
                },
            ] {
                let report = report(service.clone(), config);
                let text = serde_json::to_string(&report).unwrap();
                assert_eq!(
                    serde_json::from_str::<InitReport>(&text).unwrap(),
                    report,
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn service_actions_are_snake_case_and_tagged() {
        let kinds: Vec<String> = every_service_action()
            .iter()
            .map(|a| {
                serde_json::to_value(a).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "running",
                "would_install",
                "would_start",
                "would_replace",
                "replaced",
                "mismatch_kept",
                "installed",
                "started",
                "start_failed",
                "install_refused",
                "unreachable",
            ]
        );
        assert_eq!(
            serde_json::to_value(ServiceAction::MismatchKept {
                direction: "newer".into(),
                message: "m".into(),
            })
            .unwrap(),
            json!({"kind": "mismatch_kept", "direction": "newer", "message": "m"})
        );
        assert_eq!(
            serde_json::to_value(ServiceAction::Unreachable {
                reason: "sandbox_denied".into()
            })
            .unwrap(),
            json!({"kind": "unreachable", "reason": "sandbox_denied"})
        );
        // `dev_build` defaults to false when absent.
        assert_eq!(
            serde_json::from_value::<ServiceAction>(json!({"kind": "would_install"})).unwrap(),
            ServiceAction::WouldInstall { dev_build: false }
        );
    }

    #[test]
    fn env_files_and_share_candidates_on_the_wire() {
        let value =
            serde_json::to_value(report(ServiceAction::Running, ConfigState::Valid)).unwrap();
        assert_eq!(
            value["detected"]["env_files"],
            json!([
                {"path": ".env.local", "names": ["API_KEY", "TOKEN"], "kind": "values",
                 "main_checkout": true, "unparseable": false},
                {"path": "scripts/agent/local-env.example", "names": ["API_KEY"],
                 "kind": "template", "main_checkout": false, "unparseable": true},
            ])
        );
        assert_eq!(value["detected"]["more_templates"], false);
        assert_eq!(
            value["share_candidates"],
            json!([
                {"root": "/work/muse", "outcome": {"kind": "listed", "set": ["API_KEY"]}},
                {"root": "/work/muse-2", "outcome": {"kind": "failed", "code": "not_in_project"}},
            ])
        );
        for (outcome, kind) in [
            (ShareOutcome::Locked, "locked"),
            (ShareOutcome::NotApproved, "not_approved"),
        ] {
            let wire = serde_json::to_value(&outcome).unwrap();
            assert_eq!(wire, json!({"kind": kind}));
            assert_eq!(
                serde_json::from_value::<ShareOutcome>(wire).unwrap(),
                outcome
            );
        }
        assert_eq!(
            value["detected"]["main_checkout"],
            json!({"kind": "found", "root": "/work/muse-main"})
        );
        assert_eq!(value["share_inspection"], json!({"kind": "done"}));
        for (state, wire) in [
            (
                MainCheckout::NotAWorktree,
                json!({"kind": "not_a_worktree"}),
            ),
            (
                MainCheckout::Refused {
                    reason: MainRefusal::NotAWorktreeGitdir,
                },
                json!({"kind": "refused", "reason": "not_a_worktree_gitdir"}),
            ),
            (
                MainCheckout::Refused {
                    reason: MainRefusal::BackPointerMismatch,
                },
                json!({"kind": "refused", "reason": "back_pointer_mismatch"}),
            ),
            (
                MainCheckout::Refused {
                    reason: MainRefusal::CommondirElsewhere,
                },
                json!({"kind": "refused", "reason": "commondir_elsewhere"}),
            ),
            (
                MainCheckout::Refused {
                    reason: MainRefusal::NotAMainGitDir,
                },
                json!({"kind": "refused", "reason": "not_a_main_git_dir"}),
            ),
            (
                MainCheckout::Refused {
                    reason: MainRefusal::Bare,
                },
                json!({"kind": "refused", "reason": "bare"}),
            ),
            (
                MainCheckout::Refused {
                    reason: MainRefusal::Symlink,
                },
                json!({"kind": "refused", "reason": "symlink"}),
            ),
            (
                MainCheckout::Refused {
                    reason: MainRefusal::Changed,
                },
                json!({"kind": "refused", "reason": "changed"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&state).unwrap(), wire);
            assert_eq!(serde_json::from_value::<MainCheckout>(wire).unwrap(), state);
        }
        for (inspection, wire) in [
            (ShareInspection::NotRun, json!({"kind": "not_run"})),
            (
                ShareInspection::Incomplete {
                    config_limit: false,
                    candidate_limit: true,
                    unreadable_configs: 2,
                },
                json!({"kind": "incomplete", "config_limit": false, "candidate_limit": true,
                       "unreadable_configs": 2}),
            ),
            (
                ShareInspection::Failed {
                    code: ErrorCode::ServiceUnavailable,
                },
                json!({"kind": "failed", "code": "service_unavailable"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&inspection).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<ShareInspection>(wire).unwrap(),
                inspection
            );
        }
        // The new fields default, so a report written before them still reads.
        let old: EnvFile = serde_json::from_value(json!({"path": ".env", "names": ["A"]})).unwrap();
        assert_eq!(old.kind, EnvFileKind::Values);
        assert!(!old.main_checkout && !old.unparseable);
    }

    #[test]
    fn init_wire_shapes_are_snake_case() {
        let value = serde_json::to_value(report(
            ServiceAction::Running,
            ConfigState::Invalid {
                problems: vec![LineProblem {
                    line: 7,
                    message: "apps.android[2]: not an application id".into(),
                }],
            },
        ))
        .unwrap();
        assert_eq!(
            value["config"],
            json!({"kind": "invalid", "problems": [
                {"line": 7, "message": "apps.android[2]: not an application id"}
            ]})
        );
        assert_eq!(
            serde_json::to_value(ConfigState::Absent).unwrap(),
            json!({"kind": "absent"})
        );
        assert_eq!(
            value["detected"]["toolchains"][1],
            json!({"kind": "kotlin_multiplatform", "evidence": "build.gradle.kts"})
        );
        assert_eq!(
            value["detected"]["apps"][0],
            json!({"platform": "android", "id": "com.example.muse",
                   "evidence": "androidApp/build.gradle.kts"})
        );
        assert_eq!(
            value["detected"]["agent_docs"][1],
            json!({"path": "CLAUDE.md", "kind": "symlink_to", "target": "AGENTS.md"})
        );
        assert_eq!(
            value["docs"][0],
            json!({"path": "AGENTS.md", "action": {"kind": "insert"}})
        );
        assert_eq!(
            value["docs"][1]["action"],
            json!({"kind": "covered_by", "path": "AGENTS.md"})
        );
        assert_eq!(value["steps"][0]["who"], "agent");
        assert_eq!(value["steps"][0]["argv"][0], "/a b/hostler");
        assert_eq!(value["service"], json!({"kind": "running"}));
        let kinds: Vec<Value> = [
            ToolchainKind::Gradle,
            ToolchainKind::KotlinMultiplatform,
            ToolchainKind::AndroidApp,
            ToolchainKind::ReactNative,
            ToolchainKind::Xcode,
            ToolchainKind::CocoaPods,
            ToolchainKind::Cargo,
            ToolchainKind::Node,
        ]
        .iter()
        .map(|k| serde_json::to_value(k).unwrap())
        .collect();
        assert_eq!(
            kinds,
            [
                "gradle",
                "kotlin_multiplatform",
                "android_app",
                "react_native",
                "xcode",
                "cocoa_pods",
                "cargo",
                "node",
            ]
        );
        for action in [
            DocsAction::Create,
            DocsAction::Update,
            DocsAction::Unchanged,
        ] {
            let value = serde_json::to_value(&action).unwrap();
            assert_eq!(serde_json::from_value::<DocsAction>(value).unwrap(), action);
        }
        // One discriminator per agent doc (fix round 1, R1-1): every kind round-trips.
        for (doc, wire) in [
            (
                AgentDoc {
                    path: "AGENTS.md".into(),
                    kind: AgentDocKind::File,
                },
                json!({"path": "AGENTS.md", "kind": "file"}),
            ),
            (
                AgentDoc {
                    path: "CLAUDE.md".into(),
                    kind: AgentDocKind::SymlinkTo {
                        target: "AGENTS.md".into(),
                    },
                },
                json!({"path": "CLAUDE.md", "kind": "symlink_to", "target": "AGENTS.md"}),
            ),
            (
                AgentDoc {
                    path: "CLAUDE.md".into(),
                    kind: AgentDocKind::Imports {
                        target: "AGENTS.md".into(),
                    },
                },
                json!({"path": "CLAUDE.md", "kind": "imports", "target": "AGENTS.md"}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&doc).unwrap(), wire);
            assert_eq!(serde_json::from_value::<AgentDoc>(wire).unwrap(), doc);
        }
        // No nested object anywhere in the detected agent docs.
        for doc in value["detected"]["agent_docs"].as_array().unwrap() {
            assert!(doc["kind"].is_string(), "{doc}");
        }
    }
}
