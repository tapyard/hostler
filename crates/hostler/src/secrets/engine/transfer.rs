//! Database replacement and archive transfer (spec §8.1).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::sync::{MutexGuard, TryLockError};

use keepass::Database;
use keepass::db::GroupId;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{
    Caller, GrantMeta, HostlerError, KEY_FILE_SETTING, MAX_ACCOUNT_FIELDS, SecretsEngine,
    bad_request, gate, group_of, internal, store_error,
};
use crate::contract::accounts::{valid_account_name, valid_field_name};
use crate::contract::secrets::{
    ExportKeyFile, ExportOutcome, ExportRequest, ImportArchiveOutcome, ImportArchiveRequest,
    ImportItem, ImportKind, ImportPreview, ImportPreviewRequest, ImportedItem, LockState,
    ProjectInfo, ProofGrant, RecreateRequest, SkipReason, SkippedItem, UnlockOutcome, errors,
};
use crate::project::display_path;
use crate::secrets::layout::{self, AccountLookup, Lookup};
use crate::secrets::transfer::{self, Archive, Export};
use crate::secrets::value::SecretValue;
use crate::secrets::vault::{self, VaultError, VaultKey};
use crate::secrets::{check_value, sanitize_for_terminal, valid_secret_name};

impl SecretsEngine {
    fn new_grant(&self, generation_at_grant: u64) -> (ProofGrant, GrantMeta) {
        let expires_at_ms = self.now().saturating_add(gate::proof_ttl_ms());
        (
            ProofGrant { expires_at_ms },
            GrantMeta {
                expires_at_ms,
                generation_at_grant,
            },
        )
    }

    fn remember_new_key<T>(
        &self,
        result: Result<T, VaultError>,
        path: Option<&str>,
    ) -> Result<T, VaultError> {
        if result.is_ok() || matches!(result, Err(VaultError::NotDurable)) {
            self.store()
                .map_err(VaultError::Rejected)?
                .set_setting(KEY_FILE_SETTING, path)
                .map_err(|e| VaultError::Rejected(store_error(e)))?;
        }
        result
    }

    pub(super) fn recreate(
        &self,
        req: RecreateRequest,
        caller: &Caller,
    ) -> Result<(UnlockOutcome, GrantMeta), HostlerError> {
        if req.confirm != "recreate" {
            return Err(bad_request(
                r#"confirm must be "recreate"; nothing was changed"#,
            ));
        }
        let _publishing = self.publishing();
        let (kept, generation) = self
            .vault_section(true, |vault| {
                if !vault.path().is_file() {
                    return Err(VaultError::Rejected(bad_request(
                        "there is no secrets database to replace; create one (hostler unlock)",
                    )));
                }
                if let Some(path) = &req.key_file
                    && let Ok(key) = fs::canonicalize(path)
                    && Some(key) == vault.path().canonicalize().ok()
                {
                    return Err(VaultError::Rejected(bad_request(
                        "choose a key file other than the database",
                    )));
                }
                let key = new_key(&req.password, req.key_file.as_deref())?;
                let kept =
                    self.remember_new_key(vault.replace(key, self.kdf), req.key_file.as_deref())?;
                Ok((kept, vault.generation()))
            })
            .map_err(|e| e.to_hostler())?;
        tracing::info!(
            "replaced the secrets database; the old one is kept as {} (peer pid {})",
            kept.file_name().unwrap_or_default().to_string_lossy(),
            caller.pid_text()
        );
        let (grant, meta) = self.new_grant(generation);
        Ok((
            UnlockOutcome {
                status: self.status_answer()?,
                grant,
            },
            meta,
        ))
    }

    fn approved_id(&self, id: &str) -> Result<ProjectInfo, HostlerError> {
        let project = self
            .store()?
            .project(id)
            .map_err(store_error)?
            .ok_or_else(|| errors::project_not_approved(id, ""))?;
        if !project.approved {
            return Err(errors::project_not_approved(
                &project.name,
                &project.common_dir,
            ));
        }
        Ok(project)
    }

    pub(super) fn export(
        &self,
        mut req: ExportRequest,
        caller: &Caller,
    ) -> Result<ExportOutcome, HostlerError> {
        // A project with nothing selected is not part of the archive.
        req.projects
            .retain(|p| !p.secrets.is_empty() || !p.accounts.is_empty());
        self.require_unlocked()?;
        let path = Path::new(&req.path);
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(bad_request("choose an absolute archive path"));
        }
        if req.password.is_empty() {
            return Err(bad_request("the archive password must not be empty"));
        }
        let key_path = (req.key_file == ExportKeyFile::Separate).then(|| transfer::keyx_path(path));
        let database = self.kdbx.canonicalize().ok();
        let remembered = self
            .store()?
            .setting(KEY_FILE_SETTING)
            .map_err(store_error)?
            .and_then(|p| fs::canonicalize(p).ok());
        for dest in [Some(path), key_path.as_deref()].into_iter().flatten() {
            if vault::exists(dest) && !req.overwrite {
                return Err(bad_request(format!("{} exists", display_path(dest))));
            }
            if let Ok(file) = dest.canonicalize()
                && (remembered.as_ref() == Some(&file)
                    || database.as_ref().is_some_and(|db| {
                        file == *db
                            || (file.parent() == db.parent()
                                && file.file_name().is_some_and(|n| {
                                    let name = n.to_string_lossy();
                                    name.starts_with("hostler.kdbx.replaced-")
                                        || name.starts_with("hostler.kdbx.prev-")
                                }))
                    }))
            {
                return Err(bad_request(
                    "the export would replace the secrets database or its key file",
                ));
            }
        }
        let secrets: usize = req.projects.iter().map(|p| p.secrets.len()).sum();
        let accounts: usize = req.projects.iter().map(|p| p.accounts.len()).sum();
        if secrets + accounts == 0 {
            return Err(bad_request("nothing is selected to export"));
        }
        if req.projects.len() > 64 || secrets + accounts > 1000 {
            return Err(bad_request("select at most 64 projects and 1000 entries"));
        }
        let db = {
            let _publishing = self.publishing();
            let projects = req
                .projects
                .iter()
                .map(|p| self.approved_id(&p.project_id))
                .collect::<Result<Vec<_>, _>>()?;
            self.admitted_vault(caller.grant.as_ref(), |v| {
                v.read(|db| selection(db, &req, &projects))
            })??
        };
        let archive = transfer::build_archive(
            db,
            &req.password,
            req.key_file,
            req.must_change_password,
            self.kdf,
        )?;
        write_export(&archive, path, key_path.as_deref(), req.overwrite)
            .map_err(|e| bad_request(format!("cannot write the export: {}", e.kind())))?;
        tracing::info!(
            "exported {secrets} secrets and {accounts} accounts of {} projects to {} (peer pid {})",
            req.projects.len(),
            sanitize_for_terminal(&req.path),
            caller.pid_text()
        );
        Ok(ExportOutcome {
            path: req.path,
            key_file_path: key_path.as_deref().map(display_path),
            projects: req.projects.len() as u32,
            secrets: secrets as u32,
            accounts: accounts as u32,
        })
    }

    fn archive_slot(&self) -> Result<MutexGuard<'_, ()>, HostlerError> {
        match self.archive_slot.try_lock() {
            Ok(slot) => Ok(slot),
            // The slot guards no data: a panic while it was held must not close it for good.
            Err(TryLockError::Poisoned(slot)) => Ok(slot.into_inner()),
            Err(TryLockError::WouldBlock) => Err(bad_request(
                "another archive is being opened; try again in a moment",
            )),
        }
    }

    pub(super) fn import_preview(
        &self,
        req: ImportPreviewRequest,
    ) -> Result<ImportPreview, HostlerError> {
        let _slot = self.archive_slot()?;
        Ok(open_archive(&req.path, &req.password, req.key_file.as_deref())?.preview)
    }

    pub(super) fn import_archive(
        &self,
        req: ImportArchiveRequest,
        caller: &Caller,
    ) -> Result<(ImportArchiveOutcome, Option<GrantMeta>), HostlerError> {
        let _slot = self.archive_slot()?;
        if self.kdbx.exists() {
            if req.new_vault.is_some() {
                return Err(bad_request("a secrets database already exists"));
            }
            self.require_unlocked()?;
            self.precheck(caller.grant.as_ref())?;
        } else if req.new_vault.is_none() {
            return Err(bad_request(
                "choose a new master password to create the secrets database",
            ));
        }
        let archive = open_archive(&req.path, &req.password, req.key_file.as_deref())?;
        let _publishing = self.publishing();
        let mut targets = BTreeMap::new();
        for p in &req.projects {
            targets.insert(p.to_project_id.clone(), self.approved_id(&p.to_project_id)?);
        }
        // A retry starts over with the outside writer's database and a fresh summary.
        let applied = RefCell::new(None);
        let fill = |db: &mut Database| {
            applied.replace(Some(apply(db, &req, &archive, &targets)));
        };
        let result = if let Some(new) = &req.new_vault {
            if archive.preview.must_change_password && same_password(&new.password, &req.password) {
                return Err(bad_request(
                    "the new master password must differ from the archive's password",
                ));
            }
            let key =
                new_key(&new.password, new.key_file.as_deref()).map_err(|e| e.to_hostler())?;
            self.vault_section(true, |v| {
                if v.state() != LockState::Missing {
                    return Err(VaultError::Exists);
                }
                self.remember_new_key(v.create_with(key, self.kdf, fill), new.key_file.as_deref())?;
                Ok(Some(v.generation()))
            })
        } else {
            self.with_vault(|v| {
                gate::admit(caller.grant.as_ref(), self.now(), v.generation())
                    .map_err(VaultError::Rejected)?;
                v.write(|db| {
                    fill(db);
                    Ok(None)
                })
            })
        };
        if let Err(e) = &result
            && *e != VaultError::NotDurable
        {
            return Err(e.to_hostler());
        }
        let (mut out, groups) = applied
            .into_inner()
            .ok_or_else(|| internal("the import was not applied"))?;
        for (id, group) in groups {
            if Some(group) != group_of(&targets[&id]) {
                self.store()?
                    .set_project_group(&id, Some(&group.uuid().to_string()))
                    .map_err(store_error)?;
                self.events.mark_projects_dirty();
            }
        }
        let generation = result.map_err(|e| e.to_hostler())?;
        // The publish guard excludes new requests. Avoid rereading the vault for every account.
        let pending = self.requests_snapshot()?;
        let mut secrets = 0;
        let mut accounts = 0;
        for item in out.stored.iter().chain(&out.overwritten) {
            let project = &targets[&item.project_id];
            match item.kind {
                ImportKind::Secret => {
                    secrets += 1;
                    // Another project may be waiting for this name through a share.
                    if !pending.secrets.iter().any(|r| r.name == item.name) {
                        continue;
                    }
                    out.answered_requests
                        .extend(self.answer_stored(project, std::iter::once(item.name.as_str()))?);
                }
                ImportKind::Account => {
                    accounts += 1;
                    if !pending
                        .accounts
                        .iter()
                        .any(|r| r.project_id == project.id && r.name == item.name)
                    {
                        continue;
                    }
                    out.answered_requests.extend(
                        self.answer_account_requests_for(project, &item.name)?
                            .into_iter()
                            .map(|i| i.id),
                    );
                }
            }
        }
        let grant = if let Some(generation) = generation {
            let (grant, meta) = self.new_grant(generation);
            out.grant = Some(grant);
            out.status = Some(self.status_answer()?);
            Some(meta)
        } else {
            None
        };
        tracing::info!(
            "imported {secrets} secrets and {accounts} accounts from {} (peer pid {})",
            sanitize_for_terminal(&req.path),
            caller.pid_text()
        );
        Ok((out, grant))
    }
}

fn new_key(password: &SecretValue, path: Option<&str>) -> Result<VaultKey, VaultError> {
    if password.is_empty() {
        return Err(VaultError::Rejected(bad_request(
            "the new master password must not be empty",
        )));
    }
    VaultKey::new(password, path.map(Path::new))
}

// Compare fixed-size digests without an early exit on the first different byte.
fn same_password(a: &SecretValue, b: &SecretValue) -> bool {
    let hash = |v: &SecretValue| {
        sha2::digest::CtOutput::<Sha256>::from(Sha256::digest(v.expose().as_bytes()))
    };
    hash(a) == hash(b)
}

fn read_file(path: &str, limit: usize) -> Result<Zeroizing<Vec<u8>>, HostlerError> {
    let fail = || bad_request("cannot read the archive or key file, or the file is too large");
    // Refuse e.g. a FIFO before a blocking open can hold the service-wide slot.
    if !Path::new(path).is_file() {
        return Err(fail());
    }
    let file = File::open(path).map_err(|_| fail())?;
    let meta = file.metadata().map_err(|_| fail())?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err(fail());
    }
    let mut data = Zeroizing::new(Vec::with_capacity(meta.len() as usize));
    file.take(limit as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| fail())?;
    if data.len() > limit {
        return Err(fail());
    }
    Ok(data)
}

fn open_archive(
    path: &str,
    password: &SecretValue,
    key: Option<&str>,
) -> Result<Archive, HostlerError> {
    let zip = read_file(path, transfer::MAX_BYTES)?;
    let key = key.map(|p| read_file(p, transfer::MAX_SMALL)).transpose()?;
    transfer::read_archive(&zip, password, key.as_ref().map(|k| k.as_slice()))
}

fn selection(
    db: &Database,
    req: &ExportRequest,
    projects: &[ProjectInfo],
) -> Result<Database, HostlerError> {
    let mut out = Database::new();
    let mut seen = BTreeSet::new();
    let mut total = 0;
    let mut count = |value: &SecretValue| {
        check_value(value)?;
        total += value.len();
        if total > transfer::MAX_BYTES {
            return Err(bad_request("archive exceeds 16 MiB; select fewer entries"));
        }
        Ok(())
    };
    for (p, project) in req.projects.iter().zip(projects) {
        if !seen.insert(&project.name) {
            return Err(bad_request("select projects with distinct names"));
        }
        let dest = transfer::project_group(&mut out, &project.name);
        let source = group_of(project);
        let mut names = BTreeSet::new();
        for name in &p.secrets {
            if !valid_secret_name(name) || !names.insert(name) {
                return Err(bad_request("invalid or duplicate secret name"));
            }
            let Some(Lookup::Value(value)) = source.map(|g| layout::lookup(db, g, name)) else {
                return Err(bad_request(format!(
                    "{name} is not an own stored secret of {}",
                    project.name
                )));
            };
            count(&value)?;
            layout::put(&mut out, dest, name, &value);
        }
        for name in &p.accounts {
            if !valid_account_name(name) || !names.insert(name) {
                return Err(bad_request("invalid or duplicate account name"));
            }
            let Some(AccountLookup::Found(fields)) = source.map(|g| layout::account(db, g, name))
            else {
                return Err(bad_request(format!(
                    "account {name} is not in {}",
                    project.name
                )));
            };
            if !(1..=MAX_ACCOUNT_FIELDS).contains(&fields.len()) {
                return Err(bad_request("invalid number of account fields"));
            }
            for (field, value) in fields {
                count(&value)?;
                layout::put_account_field(&mut out, dest, name, &field, &value);
            }
        }
    }
    Ok(out)
}

fn write_export(
    archive: &Export,
    path: &Path,
    key_path: Option<&Path>,
    overwrite: bool,
) -> io::Result<()> {
    let place = |from: &Path, to: &Path| {
        if overwrite {
            fs::rename(from, to)
        } else {
            vault::no_replace_rename(from, to)
        }
    };
    let tmp = vault::sibling(path, "tmp");
    let _cleanup = vault::RemoveOnDrop(&tmp);
    vault::write_new_file(&tmp, &archive.zip)?;
    if let (Some(key), Some(data)) = (key_path, &archive.separate) {
        let key_tmp = vault::sibling(key, "tmp");
        let _cleanup = vault::RemoveOnDrop(&key_tmp);
        vault::write_new_file(&key_tmp, data)?;
        // Preserve the key for an existing archive until both new files are in place.
        let backup = vault::sibling(key, "tmp");
        let _cleanup = vault::RemoveOnDrop(&backup);
        let previous = overwrite && key.is_file();
        if previous {
            fs::hard_link(key, &backup)?;
        }
        place(&key_tmp, key)?;
        if let Err(e) = place(&tmp, path) {
            // Best effort: the archive's own error is the one to report.
            let _ = if previous {
                fs::rename(&backup, key)
            } else {
                fs::remove_file(key)
            };
            return Err(e);
        }
        return Ok(());
    }
    place(&tmp, path)
}

fn apply(
    db: &mut Database,
    req: &ImportArchiveRequest,
    archive: &Archive,
    targets: &BTreeMap<String, ProjectInfo>,
) -> (ImportArchiveOutcome, BTreeMap<String, GroupId>) {
    let mut groups = BTreeMap::new();
    let mut out = ImportArchiveOutcome {
        created_vault: req.new_vault.is_some(),
        stored: vec![],
        overwritten: vec![],
        skipped: vec![],
        answered_requests: vec![],
        grant: None,
        status: None,
    };
    for p in &req.projects {
        let project = &targets[&p.to_project_id];
        let dest = *groups
            .entry(project.id.clone())
            .or_insert_with(|| layout::ensure_group(db, group_of(project), &project.name));
        let source = archive
            .db
            .root()
            .groups()
            .find(|g| g.name == p.from)
            .map(|g| g.id());
        for (kind, items) in [
            (ImportKind::Secret, &p.secrets),
            (ImportKind::Account, &p.accounts),
        ] {
            for item in items {
                let name = item.name.clone();
                let project_id = project.id.clone();
                match import_one(db, dest, &archive.db, source, kind, item) {
                    Ok(replaced) => {
                        let list = if replaced {
                            &mut out.overwritten
                        } else {
                            &mut out.stored
                        };
                        list.push(ImportedItem {
                            project_id,
                            kind,
                            name,
                        });
                    }
                    Err(why) => out.skipped.push(SkippedItem {
                        project_id,
                        kind,
                        name,
                        why,
                    }),
                }
            }
        }
    }
    (out, groups)
}

fn import_one(
    db: &mut Database,
    dest: GroupId,
    archive: &Database,
    source: Option<GroupId>,
    kind: ImportKind,
    item: &ImportItem,
) -> Result<bool, SkipReason> {
    use SkipReason::*;
    let name = &item.name;
    match kind {
        ImportKind::Secret => {
            if !valid_secret_name(name) {
                return Err(InvalidName);
            }
            let source = source.ok_or(NotInArchive)?;
            let value = match layout::lookup(archive, source, name) {
                Lookup::Value(value) => value,
                Lookup::Missing if !layout::names(archive, source).contains(name) => {
                    return Err(NotInArchive);
                }
                _ => return Err(InvalidValue),
            };
            check_value(&value).map_err(|_| InvalidValue)?;
            let exists = match layout::lookup(db, dest, name) {
                Lookup::Missing => false,
                Lookup::Value(_) if item.overwrite => true,
                _ => return Err(Exists),
            };
            layout::put(db, dest, name, &value);
            Ok(exists)
        }
        ImportKind::Account => {
            if !valid_account_name(name) {
                return Err(InvalidName);
            }
            let source = source.ok_or(NotInArchive)?;
            let fields = match layout::account(archive, source, name) {
                AccountLookup::Found(fields) => fields,
                AccountLookup::Missing => return Err(NotInArchive),
                AccountLookup::Duplicate => return Err(InvalidValue),
            };
            // layout::account filters invalid or empty fields in a local KeePass database.
            let group = archive.group(source).ok_or(NotInArchive)?;
            let entry = group
                .entries()
                .find(|e| {
                    e.get_title() == Some(name) && e.tags.iter().any(|t| t == layout::ACCOUNT_TAG)
                })
                .ok_or(NotInArchive)?;
            for (field, value) in &entry.fields {
                if keepass::db::fields::KNOWN_FIELDS.contains(&field.as_str()) {
                    continue;
                }
                if !valid_field_name(field) {
                    return Err(InvalidName);
                }
                if value.get().is_empty() {
                    return Err(InvalidValue);
                }
            }
            if !(1..=MAX_ACCOUNT_FIELDS).contains(&fields.len())
                || fields.iter().any(|(_, v)| check_value(v).is_err())
            {
                return Err(InvalidValue);
            }
            let exists = match layout::account(db, dest, name) {
                AccountLookup::Missing => false,
                AccountLookup::Found(_) if item.overwrite => true,
                _ => return Err(Exists),
            };
            if exists {
                layout::remove_account(db, dest, name, None);
            }
            for (field, value) in fields {
                layout::put_account_field(db, dest, name, &field, &value);
            }
            Ok(exists)
        }
    }
}
