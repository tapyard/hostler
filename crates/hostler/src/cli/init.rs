//! `hostler init [--write] [--json]` (plan P4 Task 5): the report, printed for a person or as
//! the contract's JSON envelope.

use std::process::ExitCode;

use clap::Args;

use crate::cli::output::{out_json, outln};
use crate::contract::doctor::Who;
use crate::contract::init::{ConfigState, InitReport, ServiceAction, Step};
use crate::contract::{Envelope, HostlerError};
use crate::init::{InitOptions, run};
use crate::project::config::ConfigProblem;
use crate::project::config_invalid;
use crate::secrets::sanitize_for_terminal;

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Write `hostler.toml` (only when absent) and the docs block, and install or start the
    /// service; without it, init only previews.
    #[arg(long)]
    pub write: bool,
    /// Print the contract's JSON envelope.
    #[arg(long)]
    pub json: bool,
}

pub fn main(args: InitArgs) -> ExitCode {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            let error = HostlerError {
                code: crate::contract::ErrorCode::Internal,
                message: format!("cannot read the current directory: {e}"),
                details: serde_json::json!({}),
                recovery: None,
            };
            return crate::cli::output::report::<InitReport>(Err(error), args.json, |_| {});
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            let error = HostlerError {
                code: crate::contract::ErrorCode::Internal,
                message: format!("cannot start the async runtime: {e}"),
                details: serde_json::json!({}),
                recovery: None,
            };
            return crate::cli::output::report::<InitReport>(Err(error), args.json, |_| {});
        }
    };
    let result = runtime.block_on(run(InitOptions {
        cwd,
        write: args.write,
    }));
    match result {
        Err(error) => crate::cli::output::report::<InitReport>(Err(error), args.json, |_| {}),
        Ok(report) => {
            // An invalid `hostler.toml` writes nothing and exits 1; the report still says what
            // the file's problems are, so a person and an agent both see why.
            let problems = match &report.config {
                ConfigState::Invalid { problems } => Some(to_problems(problems)),
                _ => None,
            };
            let invalid = problems.is_some();
            if args.json {
                let envelope = match problems {
                    None => Envelope {
                        ok: true,
                        data: Some(report),
                        error: None,
                    },
                    Some(problems) => Envelope {
                        ok: false,
                        data: Some(report),
                        error: Some(config_invalid(&problems)),
                    },
                };
                out_json(&envelope);
            } else {
                print_report(&report);
            }
            if invalid {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
    }
}

fn to_problems(problems: &[crate::contract::init::LineProblem]) -> Vec<ConfigProblem> {
    problems
        .iter()
        .map(|problem| ConfigProblem {
            line: problem.line,
            message: problem.message.clone(),
        })
        .collect()
}

fn print_report(report: &InitReport) {
    outln!("{}", sanitize_for_terminal(&report.root));
    for toolchain in &report.detected.toolchains {
        outln!(
            "  toolchain: {} ({})",
            toolchain_label(toolchain.kind),
            sanitize_for_terminal(&toolchain.evidence)
        );
    }
    if !report.detected.apps.is_empty() {
        let apps: Vec<String> = report
            .detected
            .apps
            .iter()
            .map(|app| {
                format!(
                    "{} {}",
                    platform_label(app.platform),
                    sanitize_for_terminal(&app.id)
                )
            })
            .collect();
        outln!("  apps: {}", apps.join(", "));
    }
    if !report.detected.env_files.is_empty() {
        let files: Vec<String> = report
            .detected
            .env_files
            .iter()
            .map(|file| {
                let mut notes = vec![format!("{} names, no values read", file.names.len())];
                if file.kind == crate::contract::init::EnvFileKind::Template {
                    notes.push("template".into());
                }
                if file.main_checkout {
                    notes.push("in the main checkout".into());
                }
                if file.unparseable {
                    notes.push("some lines unreadable".into());
                }
                format!(
                    "{} ({})",
                    sanitize_for_terminal(&file.path),
                    notes.join(", ")
                )
            })
            .collect();
        outln!("  env files: {}", files.join(", "));
    }
    if report.detected.more_templates {
        outln!("  env templates: only the first 20 were read");
    }
    for candidate in &report.share_candidates {
        use crate::contract::init::ShareOutcome;
        let outcome = match &candidate.outcome {
            ShareOutcome::Listed { set } => format!("{} names set", set.len()),
            ShareOutcome::Locked => "locked".into(),
            ShareOutcome::NotApproved => "not approved".into(),
            ShareOutcome::Failed { code } => format!(
                "could not be inspected ({})",
                serde_json::to_value(code)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default()
            ),
        };
        outln!(
            "  clone of this repository: {} ({outcome})",
            sanitize_for_terminal(&candidate.root)
        );
    }
    match &report.config {
        ConfigState::Absent => match &report.proposed_toml {
            Some(toml) => {
                // P6 pilot F-8: `--write` says what it did, not what it would do.
                if report.written.iter().any(|path| path == "hostler.toml") {
                    outln!("  hostler.toml: absent; created it with:");
                } else {
                    outln!("  hostler.toml: absent; --write would create it with:");
                }
                for line in toml.lines() {
                    outln!("    {line}");
                }
            }
            None => outln!("  hostler.toml: absent"),
        },
        ConfigState::Valid => outln!("  hostler.toml: valid (never rewritten)"),
        ConfigState::Invalid { problems } => {
            outln!("  hostler.toml: invalid; nothing was written:");
            for problem in problems {
                outln!(
                    "    line {}: {}",
                    problem.line,
                    sanitize_for_terminal(&problem.message)
                );
            }
        }
    }
    if !report.docs.is_empty() {
        let docs: Vec<String> = report
            .docs
            .iter()
            .map(|change| {
                let action = match &change.action {
                    crate::contract::init::DocsAction::Create => "create".to_string(),
                    crate::contract::init::DocsAction::Insert => "append the block".to_string(),
                    crate::contract::init::DocsAction::Update => "update the block".to_string(),
                    crate::contract::init::DocsAction::Unchanged => "unchanged".to_string(),
                    crate::contract::init::DocsAction::CoveredBy { path } => {
                        format!("covered by {}", sanitize_for_terminal(path))
                    }
                };
                format!("{}: {action}", sanitize_for_terminal(&change.path))
            })
            .collect();
        outln!("  docs: {}", docs.join("; "));
    }
    outln!("  service: {}", service_line(&report.service));
    if !report.written.is_empty() {
        outln!("  written: {}", report.written.join(", "));
    }
    print_steps(report.steps.iter(), "for you (agent)", Who::Agent);
    print_steps(report.steps.iter(), "for the person", Who::Person);
}

fn toolchain_label(kind: crate::contract::init::ToolchainKind) -> &'static str {
    use crate::contract::init::ToolchainKind as Kind;
    match kind {
        Kind::Gradle => "gradle",
        Kind::KotlinMultiplatform => "kotlin multiplatform",
        Kind::AndroidApp => "android app",
        Kind::ReactNative => "react native",
        Kind::Xcode => "xcode",
        Kind::CocoaPods => "cocoa pods",
        Kind::Cargo => "cargo",
        Kind::Node => "node",
    }
}

fn platform_label(platform: crate::contract::devices::Platform) -> &'static str {
    match platform {
        crate::contract::devices::Platform::Android => "android",
        crate::contract::devices::Platform::Ios => "ios",
    }
}

fn service_line(action: &ServiceAction) -> String {
    match action {
        ServiceAction::Running => "running".into(),
        ServiceAction::WouldInstall { dev_build } => {
            if *dev_build {
                "would install (a dev build: not automatically)".into()
            } else {
                "would install".into()
            }
        }
        ServiceAction::WouldStart => "would start".into(),
        ServiceAction::WouldReplace => "would replace the older running service".into(),
        ServiceAction::Replaced => "replaced the older running service".into(),
        ServiceAction::MismatchKept { direction, .. } => match &direction[..] {
            "newer" => "the running service is older and was kept".into(),
            "older" => "the running service is newer and was kept".into(),
            _ => "the running service's version cannot be compared; it was kept".into(),
        },
        ServiceAction::Installed => "installed and started".into(),
        ServiceAction::Started => "started".into(),
        ServiceAction::StartFailed { message } => {
            format!("the start failed: {}", sanitize_for_terminal(message))
        }
        ServiceAction::InstallRefused { message } => {
            format!("not installed: {}", sanitize_for_terminal(message))
        }
        ServiceAction::Unreachable { reason } => format!("unreachable ({reason})"),
    }
}

fn print_steps<'a>(steps: impl Iterator<Item = &'a Step>, heading: &str, who: Who) {
    let selected: Vec<&Step> = steps.filter(|step| step.who == who).collect();
    if selected.is_empty() {
        return;
    }
    outln!("{heading}:");
    for (index, step) in selected.iter().enumerate() {
        outln!("  {}. [{}]", index + 1, step.id);
        print_text(&step.text, "     ");
        if let Some(command) = &step.command {
            print_text(command, "     $ ");
        }
    }
}

/// One text for the terminal: each line is sanitized on its own, so a step's line breaks
/// survive while agent-chosen text (a path, a purpose) cannot reach it raw.
fn print_text(text: &str, prefix: &str) {
    for line in text.split('\n') {
        outln!("{prefix}{}", sanitize_for_terminal(line));
    }
}
