//! Terminal-only, whole-project archive transfers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use clap::Args;
use serde::de::DeserializeOwned;

use super::{call, current_project, internal, target_project, unlock};
use crate::cli::output::{errln, outln};
use crate::cli::tty::Tty;
use crate::client::Client;
use crate::contract::accounts::AccountInfo;
use crate::contract::secrets::{
    ExportKeyFile, ExportOutcome, ExportProject, ExportRequest, ImportArchiveOutcome,
    ImportArchiveRequest, ImportItem, ImportPreview, ImportPreviewRequest, ImportProject,
    LockState, NewVault, ProjectInfo, ProjectRef, Prove, SecretList, SecretSource, SecretState,
    SecretsStatus, errors,
};
use crate::contract::wire::Request;
use crate::contract::{ErrorCode, HostlerError};
use crate::project::display_path;
use crate::secrets::sanitize_for_terminal as safe;
use crate::secrets::value::SecretValue;
use crate::service::harden::harden_value_holder;

#[derive(Debug, Args)]
pub(super) struct ExportArgs {
    zip: PathBuf,
    /// Repeat to include several projects. Defaults to this checkout.
    #[arg(long, value_name = "NAME", conflicts_with = "all")]
    project: Vec<String>,
    /// Include every approved project.
    #[arg(long)]
    all: bool,
    #[arg(long)]
    no_accounts: bool,
    /// Generate a fresh key file inside or beside the archive.
    #[arg(long,value_parser=["none","archive","separate"])]
    key_file: Option<String>,
    /// Require a different password when importing into a new database.
    #[arg(long,default_value_t=true,action=clap::ArgAction::Set)]
    must_change_password: bool,
    #[arg(long)]
    overwrite: bool,
}

#[derive(Debug, Args)]
pub(super) struct ImportArgs {
    zip: PathBuf,
    /// The separate key file, if the sender supplied one.
    #[arg(long, value_name = "PATH")]
    key_file: Option<PathBuf>,
    /// Map an archive project to a local project name or checkout path.
    #[arg(long, value_name = "FROM=TO")]
    map: Vec<String>,
    /// Replace existing secrets and whole accounts.
    #[arg(long)]
    overwrite: bool,
}

fn canonical(path: &Path) -> Result<String, HostlerError> {
    path.canonicalize()
        .map(|p| display_path(&p))
        .map_err(|_| errors::bad_request(format!("cannot resolve {}", safe(&display_path(path)))))
}

/// Typed master passwords before giving up, as `hostler unlock` and `queue stop`.
const TRIES: usize = 3;
/// The longest wait of the service's limit on password checks that this sits out.
const LIMIT_WAIT_MAX_MS: u64 = 30_000;

// The proof grants only this connection. Prompts run outside the runtime.
fn proven<T: DeserializeOwned>(
    tty: &mut Tty,
    request: impl FnOnce(&mut Tty) -> Result<Request, HostlerError>,
) -> Result<T, HostlerError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| internal("cannot start the async runtime"))?;
    let mut client = runtime.block_on(Client::connect(&crate::client::resolve_paths()?))?;
    let mut last = None;
    for _ in 0..TRIES {
        let password = tty.hidden("Master password:")?;
        match runtime.block_on(prove(&mut client, password)) {
            Ok(()) => {
                last = None;
                break;
            }
            Err(e) if e.code == ErrorCode::UnlockFailed => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    if let Some(e) = last {
        return Err(e);
    }
    let answer = runtime.block_on(client.call(request(tty)?))?;
    serde_json::from_value(answer).map_err(|_| internal("unreadable answer from the service"))
}

/// `secrets.prove` of one typed password. A short `proof_limited` (after a mistyped password the
/// next check waits 1, 2, 4 … s) is waited out and the same password sent again.
async fn prove(client: &mut Client, password: SecretValue) -> Result<(), HostlerError> {
    loop {
        let request = Request::SecretsProve(Prove {
            password: password.clone(),
            key_file: None,
        });
        match client.call(request).await {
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
                tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

pub(super) fn export(args: ExportArgs) -> Result<(), HostlerError> {
    harden_value_holder();
    let mut tty = Tty::open("secret export")?;
    let status: SecretsStatus = call(Request::SecretsStatus)?;
    if status.state != LockState::Unlocked {
        return Err(errors::secrets_locked(status.state == LockState::Missing));
    }
    let path = std::env::current_dir()
        .map_err(|_| internal("cannot read the current directory"))?
        .join(args.zip);
    let name = path
        .file_name()
        .ok_or_else(|| errors::bad_request("choose the archive's file name".into()))?;
    let parent = canonical(path.parent().unwrap_or(Path::new(".")))?;
    let path = display_path(&Path::new(&parent).join(name));
    let selected = if args.all {
        call::<Vec<ProjectInfo>>(Request::ProjectList)?
            .into_iter()
            .filter(|p| p.approved)
            .collect()
    } else if args.project.is_empty() {
        vec![call(Request::ProjectResolve(current_project()?))?]
    } else {
        args.project
            .iter()
            .map(|name| target_project(name))
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut projects = Vec::new();
    for p in selected {
        let project = ProjectRef {
            name: p.name,
            common_dir: p.common_dir,
        };
        let list: SecretList = call(Request::SecretList {
            project: project.clone(),
            declared: vec![],
        })?;
        let secrets: Vec<_> = list
            .secrets
            .into_iter()
            .filter(|s| s.state == SecretState::Set && s.source == Some(SecretSource::Own))
            .map(|s| s.name)
            .collect();
        let accounts: Vec<_> = if args.no_accounts {
            vec![]
        } else {
            call::<Vec<AccountInfo>>(Request::AccountList { project })?
                .into_iter()
                .filter(|a| !a.fields.is_empty())
                .map(|a| a.name)
                .collect()
        };
        // A project with nothing to export is left out of the archive.
        if !secrets.is_empty() || !accounts.is_empty() {
            projects.push(ExportProject {
                project_id: list.project.id,
                secrets,
                accounts,
            });
        }
    }
    if projects.is_empty() {
        return Err(errors::bad_request("nothing is selected to export".into()));
    }
    let key_file = match args.key_file.as_deref() {
        Some("separate") => ExportKeyFile::Separate,
        Some("archive") => ExportKeyFile::Archive,
        None if status.key_file.is_some() => ExportKeyFile::Archive,
        _ => ExportKeyFile::None,
    };
    let result: ExportOutcome = proven(&mut tty, |tty| {
        Ok(Request::SecretsExport(ExportRequest {
            path,
            overwrite: args.overwrite,
            password: unlock::password_twice(tty, "Archive password:")?,
            key_file,
            must_change_password: args.must_change_password,
            projects,
        }))
    })?;
    outln!(
        "Exported {} secrets and {} accounts to {}.",
        result.secrets,
        result.accounts,
        safe(&result.path)
    );
    if let Some(key) = result.key_file_path {
        outln!("Key file: {}", safe(&key));
    }
    Ok(())
}

pub(super) fn import(args: ImportArgs) -> Result<(), HostlerError> {
    harden_value_holder();
    let mut tty = Tty::open("secret import-archive")?;
    let path = canonical(&args.zip)?;
    let key_file = args.key_file.as_deref().map(canonical).transpose()?;
    let password = tty.hidden("Archive password:")?;
    let preview: ImportPreview = call(Request::SecretsImportPreview(ImportPreviewRequest {
        path: path.clone(),
        key_file: key_file.clone(),
        password: password.clone(),
    }))?;
    let mut maps = BTreeMap::new();
    for mapping in &args.map {
        let Some((from, to)) = mapping.split_once('=') else {
            return Err(errors::bad_request("use --map FROM=TO".into()));
        };
        if maps.insert(from, target_project(to)?).is_some() {
            return Err(errors::bad_request("map each archive project once".into()));
        }
    }
    let local: Vec<ProjectInfo> = call(Request::ProjectList)?;
    let mut missing = Vec::new();
    let mut projects = Vec::new();
    for source in preview.projects {
        let mut same = local.iter().filter(|p| p.approved && p.name == source.name);
        let target = maps
            .remove(source.name.as_str())
            .or_else(|| {
                let p = same.next()?;
                same.next().is_none().then(|| p.clone())
            })
            .filter(|p| p.approved);
        errln!(
            "{} ({} secrets, {} accounts) → {}",
            safe(&source.name),
            source.secrets.len(),
            source.accounts.len(),
            target
                .as_ref()
                .map_or_else(|| "unmapped".to_owned(), |p| safe(&p.name))
        );
        let Some(target) = target else {
            missing.push(safe(&source.name));
            continue;
        };
        let item = |name| ImportItem {
            name,
            overwrite: args.overwrite,
        };
        projects.push(ImportProject {
            from: source.name,
            to_project_id: target.id,
            secrets: source.secrets.into_iter().map(item).collect(),
            accounts: source.accounts.into_iter().map(|a| item(a.name)).collect(),
        });
    }
    if !maps.is_empty() {
        return Err(errors::bad_request(
            "a --map source is not in the archive".into(),
        ));
    }
    if !missing.is_empty() {
        return Err(errors::bad_request(format!(
            "unmapped projects: {}; use --map FROM=TO with an approved project",
            missing.join(", ")
        )));
    }
    let status: SecretsStatus = call(Request::SecretsStatus)?;
    if status.state == LockState::Locked {
        return Err(errors::secrets_locked(false));
    }
    let prompt = if args.overwrite {
        "Import and overwrite existing secrets and whole accounts? [y/N]"
    } else {
        "Import these entries? [y/N]"
    };
    if !tty.confirm(prompt)? {
        return Err(errors::bad_request("nothing was imported".into()));
    }
    let request = |new_vault| {
        Request::SecretsImportArchive(ImportArchiveRequest {
            path,
            password,
            key_file,
            projects,
            new_vault,
        })
    };
    let result: ImportArchiveOutcome = if status.state == LockState::Missing {
        if preview.must_change_password {
            errln!("The new master password must differ from the archive's password.");
        }
        call(request(Some(NewVault {
            password: unlock::new_password(&mut tty)?,
            key_file: None,
        })))?
    } else {
        proven(&mut tty, |_| Ok(request(None)))?
    };
    outln!(
        "Imported {}, replaced {}, skipped {}.",
        result.stored.len(),
        result.overwritten.len(),
        result.skipped.len()
    );
    Ok(())
}
