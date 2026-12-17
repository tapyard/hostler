//! Hostler's stored ZIP and the bounded KDBX4 subset accepted from another person.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};

use keepass::Database;
use keepass::config::{CompressionConfig, DatabaseVersion, KdfConfig};
use keepass::db::{CustomDataItem, CustomDataValue, Times, fields};
use quick_xml::events::Event;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;
use zip::unstable::read::ZipIterable;
use zip::{CompressionMethod, ZipReadOptions, ZipWriter, write::SimpleFileOptions};

use super::layout;
use super::value::SecretValue;
use super::vault::{self, KdfChoice, VaultKey};
use crate::contract::HostlerError;
use crate::contract::secrets::{
    ArchiveAccount, ArchiveKeyFile, ArchiveProject, ExportKeyFile, ImportPreview, errors,
};

pub(super) const MAX_BYTES: usize = 16 << 20;
pub(super) const MAX_SMALL: usize = 16 << 10;
// One archive open derives the key twice (R1-1); measured in archive_at_caps.
const ARCHIVE_MAX_ITERATIONS: u64 = 100;
const FORMAT: &str = "hostler-secrets-export";
const DATABASE: &str = "secrets.kdbx";
const KEY: &str = "secrets.keyx";
const CHANGE: &str = "hostler.must_change_password";
const VERSION: &str = "hostler.export_format";
const PROJECT: &str = "hostler.project";

fn refused() -> HostlerError {
    errors::bad_request("this archive was not made by hostler or asks for more work than hostler allows; nothing was read".into())
}

pub(super) fn keyx_path(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let stem = name
        .get(name.len().saturating_sub(4)..)
        .filter(|s| s.eq_ignore_ascii_case(".zip"))
        .map_or(name.as_ref(), |_| &name[..name.len() - 4]);
    path.with_file_name(format!("{stem}.keyx"))
}

fn keyx(random: &[u8; 32]) -> Zeroizing<Vec<u8>> {
    let mut xml = Zeroizing::new(Vec::with_capacity(192));
    xml.extend_from_slice(br#"<KeyFile><Meta><Version>2.0</Version></Meta><Key><Data Hash=""#);
    for b in &Sha256::digest(random)[..4] {
        write!(xml, "{b:02X}").expect("writing to memory");
    }
    xml.extend_from_slice(br#"">"#);
    for b in random {
        write!(xml, "{b:02X}").expect("writing to memory");
    }
    xml.extend_from_slice(b"</Data></Key></KeyFile>");
    xml
}

fn custom(s: &str) -> CustomDataItem {
    CustomDataItem {
        value: Some(CustomDataValue::String(s.to_owned())),
        ..Default::default()
    }
}

fn string(item: Option<&CustomDataItem>) -> Option<&str> {
    match item?.value.as_ref()? {
        CustomDataValue::String(s) => Some(s),
        // keepass 0.17 decodes any valid base64 custom string, including "true".
        CustomDataValue::Binary(bytes) if bytes == &[0xb6, 0xbb, 0x9e] => Some("true"),
        _ => None,
    }
}

pub(super) fn project_group(db: &mut Database, name: &str) -> keepass::db::GroupId {
    let mut root = db.root_mut();
    let mut group = root.add_group();
    group.name = name.to_owned();
    group.custom_data.insert(PROJECT.into(), custom(name));
    group.id()
}

pub(super) struct Export {
    pub zip: Zeroizing<Vec<u8>>,
    pub separate: Option<Zeroizing<Vec<u8>>>,
}

pub(super) fn build_archive(
    mut db: Database,
    password: &SecretValue,
    mode: ExportKeyFile,
    change: bool,
    kdf: KdfChoice,
) -> Result<Export, HostlerError> {
    db.config.kdf_config = vault::kdf_config(kdf);
    if let KdfConfig::Argon2id { iterations, .. } = &mut db.config.kdf_config {
        *iterations = (*iterations).min(ARCHIVE_MAX_ITERATIONS);
    }
    encode(db, password, mode, change)
}

fn encode(
    mut db: Database,
    password: &SecretValue,
    mode: ExportKeyFile,
    change: bool,
) -> Result<Export, HostlerError> {
    db.config.version = DatabaseVersion::KDB4(1);
    db.config.compression_config = CompressionConfig::None;
    db.meta.database_name = Some("hostler export".into());
    db.meta.custom_data.insert(VERSION.into(), custom("1"));
    db.meta
        .custom_data
        .insert(CHANGE.into(), custom(if change { "true" } else { "false" }));
    let failure = || errors::bad_request("could not create the archive".into());
    let key_file = match mode {
        ExportKeyFile::None => None,
        _ => {
            let mut random = Zeroizing::new([0; 32]);
            getrandom::fill(&mut *random).map_err(|_| failure())?;
            Some(keyx(&random))
        }
    };
    let key = VaultKey::from_reader(password, key_file.as_ref().map(|b| b.as_slice()))
        .map_err(|_| failure())?;
    let encrypted = vault::encrypt(&db, &key).map_err(|_| failure())?;
    let manifest = serde_json::json!({
        "format": FORMAT, "version": 1, "database": DATABASE,
        "hostler": env!("CARGO_PKG_VERSION"), "created_at": Times::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "key_file": match mode {ExportKeyFile::None => None, ExportKeyFile::Archive=>Some(KEY), ExportKeyFile::Separate=>Some("separate")}
    }).to_string();
    let mut entries = vec![
        ("manifest.json", manifest.as_bytes()),
        (DATABASE, &encrypted[..]),
    ];
    if mode == ExportKeyFile::Archive
        && let Some(bytes) = &key_file
    {
        entries.push((KEY, bytes));
    }
    let zip = pack(&entries).map_err(|_| failure())?;
    if zip.len() > MAX_BYTES {
        return Err(errors::bad_request(
            "archive exceeds 16 MiB; select fewer entries".into(),
        ));
    }
    Ok(Export {
        zip,
        separate: key_file.filter(|_| mode == ExportKeyFile::Separate),
    })
}

fn pack(entries: &[(&str, &[u8])]) -> zip::result::ZipResult<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    let mut writer = ZipWriter::new(Cursor::new(&mut *bytes));
    for &(name, data) in entries {
        writer.start_file(
            name,
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )?;
        writer.write_all(data)?;
    }
    writer.finish()?;
    Ok(bytes)
}

#[derive(Deserialize)]
struct Manifest {
    format: String,
    version: u32,
    database: String,
    key_file: Option<String>,
    hostler: Option<String>,
    created_at: Option<String>,
}

fn unpack(bytes: &[u8]) -> Option<BTreeMap<String, Zeroizing<Vec<u8>>>> {
    if bytes.len() > MAX_BYTES {
        return None;
    }
    // One central-directory record is used, read one entry at a time: no index is built, so a
    // second, larger directory earlier in the file is never parsed.
    let mut zip = ZipIterable::try_new(Cursor::new(bytes), Default::default())
        .ok()?
        .enforce_header_consistency(true);
    let count = zip.len();
    if count > 8 {
        return None;
    }
    let mut files = zip.files_with_cloned_reader(ZipReadOptions::new()).ok()?;
    let mut entries = BTreeMap::new();
    let mut read = 0;
    while let Some(file) = files.next() {
        let file = file.ok()?;
        read += 1;
        if read > count {
            return None;
        }
        let name = std::str::from_utf8(file.name_raw()).ok()?.to_owned();
        let limit = match name.as_str() {
            "manifest.json" | KEY => MAX_SMALL,
            DATABASE => MAX_BYTES,
            _ => return None,
        };
        let size = file.size();
        if file.compression() != CompressionMethod::Stored
            || size > limit as u64
            || size != file.compressed_size()
        {
            return None;
        }
        let mut data = Zeroizing::new(Vec::with_capacity((size as usize).min(bytes.len())));
        if file.take(size + 1).read_to_end(&mut data).ok()? as u64 != size
            || entries.insert(name, data).is_some()
        {
            return None;
        }
    }
    (read == count).then_some(entries)
}

/// The deepest element nesting hostler writes (KeePassFile, Root, the root group, a project
/// group, Entry, String, Value; Meta and Times are shallower).
const MAX_XML_DEPTH: usize = 7;

/// The longest `<Tags>` text accepted; hostler writes only `hostler-account`. keepass splits
/// tags on `;` and `,` into one `String` each, so a long run of separators multiplies memory.
const MAX_TAGS: usize = 64;

/// The most entries and groups accepted: an export holds at most 1000 entries in at most 64
/// project groups under the root (engine/transfer.rs). Each keepass entry or group costs far
/// more memory than its XML, so their number is bounded too.
const MAX_ENTRIES: usize = 1000;
const MAX_GROUPS: usize = 66;

/// Checks the decrypted XML with the reader keepass's deserializer runs over it (quick-xml
/// 0.42.0, default config with `expand_empty_elements`, buffered events), so both see the same
/// elements. keepass gunzips a `<Binary Compressed="True">` without a bound whatever the outer
/// CompressionFlags, and its parse recurses once per nested element; hostler writes neither
/// binaries, deep nesting, nor any markup but elements and text.
fn check_xml(xml: &[u8]) -> Option<()> {
    let mut reader = quick_xml::Reader::from_reader(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut tags = None;
    let (mut entries, mut groups) = (0usize, 0usize);
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf).ok()? {
            Event::Start(start) => {
                // serde matches keepass's fields on the exact local name, any prefix dropped.
                let local = start.local_name();
                let name = local.into_inner();
                if matches!(name, "Binaries" | "Binary") {
                    return None;
                }
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return None;
                }
                match name {
                    "Entry" => entries += 1,
                    "Group" => groups += 1,
                    _ => {}
                }
                if entries > MAX_ENTRIES || groups > MAX_GROUPS {
                    return None;
                }
                tags = (name == "Tags").then_some(0);
            }
            Event::End(_) => {
                depth = depth.checked_sub(1)?;
                tags = None;
            }
            Event::Text(text) => count_tags(&mut tags, text.len())?,
            Event::GeneralRef(reference) => count_tags(&mut tags, reference.len())?,
            Event::Eof => break,
            _ => return None,
        }
    }
    (depth == 0).then_some(())
}

fn count_tags(tags: &mut Option<usize>, len: usize) -> Option<()> {
    if let Some(total) = tags {
        *total += len;
        if *total > MAX_TAGS {
            return None;
        }
    }
    Some(())
}

/// Opens the archive's database: the XML is decrypted and checked first, then parsed (two key
/// derivations, bounded by ARCHIVE_MAX_ITERATIONS). A panic in keepass's parse of the untrusted
/// bytes (it reads some inner-header fields without a length check) is a refusal.
fn open_checked(data: &[u8], key: &VaultKey) -> Result<Database, HostlerError> {
    let open = || {
        let xml = vault::decrypt_xml(data, key)?;
        check_xml(&xml).ok_or(vault::VaultError::Corrupt)?;
        drop(xml);
        vault::open_db(data, key)
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(open)) {
        Ok(Ok(db)) => Ok(db),
        Ok(Err(vault::VaultError::IncorrectKey)) => Err(errors::bad_request(
            "cannot open the archive; check its password and key file".into(),
        )),
        _ => Err(refused()),
    }
}

pub(super) struct Archive {
    pub preview: ImportPreview,
    pub db: Database,
}

pub(super) fn read_archive(
    bytes: &[u8],
    password: &SecretValue,
    separate: Option<&[u8]>,
) -> Result<Archive, HostlerError> {
    let entries = unpack(bytes).ok_or_else(refused)?;
    let manifest: Manifest =
        serde_json::from_slice(entries.get("manifest.json").ok_or_else(refused)?)
            .map_err(|_| refused())?;
    if manifest.format != FORMAT || manifest.version != 1 || manifest.database != DATABASE {
        return Err(refused());
    }
    let (key_file, key_bytes) = match manifest.key_file.as_deref() {
        Some(KEY) => (
            ArchiveKeyFile::InArchive,
            Some(entries.get(KEY).ok_or_else(refused)?.as_slice()),
        ),
        Some("separate") => (
            ArchiveKeyFile::Separate,
            Some(separate.ok_or_else(|| {
                errors::bad_request("this archive needs its key file; choose it".into())
            })?),
        ),
        None => (ArchiveKeyFile::None, None),
        _ => return Err(refused()),
    };
    if entries.contains_key(KEY) != (key_file == ArchiveKeyFile::InArchive)
        || key_bytes.is_some_and(|k| k.len() > MAX_SMALL)
    {
        return Err(refused());
    }
    let data = entries.get(DATABASE).ok_or_else(refused)?;
    check_kdbx_header(data).ok_or_else(refused)?;
    let key = VaultKey::from_reader(password, key_bytes).map_err(|_| refused())?;
    let db = open_checked(data, &key)?;
    if string(db.meta.custom_data.get(VERSION)) != Some("1") {
        return Err(refused());
    }
    let must_change_password = match string(db.meta.custom_data.get(CHANGE)) {
        Some("true") => true,
        Some("false") => false,
        _ => return Err(refused()),
    };
    let mut projects = Vec::new();
    let mut seen = BTreeSet::new();
    for group in db.root().groups() {
        if !group.custom_data.contains_key(PROJECT) || !seen.insert(group.name.clone()) {
            return Err(refused());
        }
        let mut project = ArchiveProject {
            name: group.name.clone(),
            secrets: vec![],
            accounts: vec![],
        };
        for entry in group.entries() {
            let name = entry.get_title().ok_or_else(refused)?.to_owned();
            if entry.tags.iter().any(|t| t == layout::ACCOUNT_TAG) {
                let mut fields: Vec<_> = entry
                    .fields
                    .keys()
                    .filter(|k| !fields::KNOWN_FIELDS.contains(&k.as_str()))
                    .cloned()
                    .collect();
                fields.sort();
                project.accounts.push(ArchiveAccount { name, fields });
            } else {
                project.secrets.push(name);
            }
        }
        project.secrets.sort();
        project.accounts.sort_by(|a, b| a.name.cmp(&b.name));
        projects.push(project);
    }
    Ok(Archive {
        db,
        preview: ImportPreview {
            created_at: manifest.created_at,
            hostler: manifest.hostler,
            key_file,
            must_change_password,
            projects,
        },
    })
}

fn sized<'a>(input: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = u32::from_le_bytes(input.split_off(..4)?.try_into().ok()?) as usize;
    input.split_off(..len)
}

// Keepass accepts the last occurrence and assumes fixed-width numbers have enough bytes.
fn dictionary(mut data: &[u8]) -> Option<BTreeMap<&str, (u8, &[u8])>> {
    data = data.strip_prefix(&[0, 1])?;
    let mut items = BTreeMap::new();
    while data != [0] {
        let ty = *data.split_off_first()?;
        let key = std::str::from_utf8(sized(&mut data)?).ok()?;
        let value = sized(&mut data)?;
        match ty {
            4 | 12 if value.len() == 4 => (),
            5 | 13 if value.len() == 8 => (),
            8 if matches!(value, [0] | [1]) => (),
            24 if std::str::from_utf8(value).is_ok() => (),
            66 => (),
            _ => return None,
        }
        if items.insert(key, (ty, value)).is_some() {
            return None;
        }
    }
    Some(items)
}

fn check_kdf(data: &[u8]) -> Option<()> {
    let items = dictionary(data)?;
    let &(66, id) = items.get("$UUID")? else {
        return None;
    };
    let &(5, m) = items.get("M")? else {
        return None;
    };
    let &(5, i) = items.get("I")? else {
        return None;
    };
    let &(4, p) = items.get("P")? else {
        return None;
    };
    let id = u128::from_be_bytes(id.try_into().ok()?);
    let memory = u64::from_le_bytes(m.try_into().ok()?);
    let iterations = u64::from_le_bytes(i.try_into().ok()?);
    let lanes = u32::from_le_bytes(p.try_into().ok()?);
    (matches!(
        id,
        0xef636ddf8c29444b91f7a9a403e30a0c | 0x9e298b1956db4773b23dfc3ec6f0a1e6
    ) && (1..=4).contains(&lanes)
        && (1..=ARCHIVE_MAX_ITERATIONS).contains(&iterations)
        && (8192 * u64::from(lanes)..=64 << 20).contains(&memory))
    .then_some(())
}

fn check_kdbx_header(bytes: &[u8]) -> Option<()> {
    let mut input = &bytes[..bytes.len().min(64 << 10)];
    let header = input.split_off(..12)?;
    if header[..8] != [0x03, 0xd9, 0xa2, 0x9a, 0x67, 0xfb, 0x4b, 0xb5] || header[10..] != [4, 0] {
        return None;
    }
    let mut seen = [false; 13];
    loop {
        let id = *input.split_off_first()? as usize;
        let data = sized(&mut input)?;
        if std::mem::replace(seen.get_mut(id)?, true) {
            return None;
        }
        match id {
            0 => break,
            1 | 2 | 4 | 7 => (),
            3 if data == [0; 4] => (),
            11 => check_kdf(data)?,
            12 => {
                dictionary(data)?;
            }
            _ => return None,
        }
    }
    [2, 3, 4, 7, 11].into_iter().all(|i| seen[i]).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use keepass::config::OuterCipherConfig;
    use sha2::Sha512;
    use std::time::Instant;

    #[test]
    #[ignore = "release measurement on the target Mac"]
    fn archive_at_caps() {
        let mut db = Database::new();
        db.config.kdf_config = KdfConfig::Argon2id {
            iterations: ARCHIVE_MAX_ITERATIONS,
            memory: 64 << 20,
            parallelism: 4,
            version: argon2::Version::Version13,
        };
        let password = SecretValue::new("cap-measurement".into());
        let archive = encode(db, &password, ExportKeyFile::Archive, true).unwrap();
        let start = Instant::now();
        read_archive(&archive.zip, &password, None).unwrap();
        eprintln!(
            "64 MiB, 4 lanes, {ARCHIVE_MAX_ITERATIONS} iterations: {:?}",
            start.elapsed()
        );
    }
    fn password() -> SecretValue {
        SecretValue::new("archive-canary-49".into())
    }

    fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let pad = |x: u8| key.iter().map(|k| k ^ x).collect::<Vec<_>>();
        let mut inner = Sha256::new().chain_update(pad(0x36));
        for part in parts {
            inner.update(part);
        }
        Sha256::new()
            .chain_update(pad(0x5c))
            .chain_update(inner.finalize())
            .finalize()
            .into()
    }

    /// Re-seals a ChaCha20 KDBX 4 file after `edit` changed its ciphertext. ChaCha20 is a stream
    /// cipher, so XOR-ing the difference of a known plaintext into the ciphertext changes the
    /// plaintext there; the block HMACs are recomputed from the password, as an attacker who
    /// made the archive could.
    fn reseal(bytes: &[u8], edit: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut input = &bytes[12..];
        let (mut seed, mut kdf) = (&[][..], &[][..]);
        loop {
            let id = *input.split_off_first().unwrap();
            let value = sized(&mut input).unwrap();
            match id {
                0 => break,
                4 => seed = value,
                11 => kdf = value,
                _ => (),
            }
        }
        let header = bytes.len() - input.len();
        let dict = dictionary(kdf).unwrap();
        let number = |k: &str| {
            let mut b = [0; 8];
            b[..dict[k].1.len()].copy_from_slice(dict[k].1);
            u64::from_le_bytes(b)
        };
        let composite = Sha256::digest(Sha256::digest(password().expose().as_bytes()));
        let config = argon2::Config {
            variant: argon2::Variant::Argon2id,
            version: argon2::Version::Version13,
            mem_cost: (number("M") / 1024) as u32,
            time_cost: number("I") as u32,
            lanes: number("P") as u32,
            thread_mode: argon2::ThreadMode::Sequential,
            secret: &[],
            ad: &[],
            hash_length: 32,
        };
        let transformed = argon2::hash_raw(&composite, dict["S"].1, &config).unwrap();
        let key = Sha512::new()
            .chain_update(seed)
            .chain_update(&transformed)
            .chain_update([1])
            .finalize();
        let mut blocks = &bytes[header + 64..];
        let mut ct = Vec::new();
        loop {
            blocks.split_off(..32).unwrap();
            let data = sized(&mut blocks).unwrap();
            if data.is_empty() {
                break;
            }
            ct.extend_from_slice(data);
        }
        edit(&mut ct);
        let mut out = bytes[..header + 64].to_vec();
        for (i, block) in [&ct[..], &[]].into_iter().enumerate() {
            let index = (i as u64).to_le_bytes();
            let size = (block.len() as u32).to_le_bytes();
            let block_key = Sha512::new()
                .chain_update(index)
                .chain_update(key)
                .finalize();
            out.extend(hmac(&block_key, &[&index, &size, block]));
            out.extend(size);
            out.extend(block);
        }
        out
    }

    /// A one-project ChaCha20 export: its files and the database's key.
    fn chacha(mut db: Database) -> (BTreeMap<String, Zeroizing<Vec<u8>>>, VaultKey) {
        db.config.outer_cipher_config = OuterCipherConfig::ChaCha20;
        let archive =
            build_archive(db, &password(), ExportKeyFile::None, true, KdfChoice::Fast).unwrap();
        let key = VaultKey::from_reader(&password(), None::<&[u8]>).unwrap();
        (unpack(&archive.zip).unwrap(), key)
    }

    fn with_database(files: &BTreeMap<String, Zeroizing<Vec<u8>>>, data: &[u8]) -> Vec<u8> {
        pack(&[("manifest.json", &files["manifest.json"]), (DATABASE, data)])
            .unwrap()
            .to_vec()
    }

    fn refusal(zip: &[u8]) -> String {
        read_archive(zip, &password(), None).err().unwrap().message
    }

    #[test]
    fn a_compressed_binary_or_deep_nesting_is_refused_before_keepass_parses_it() {
        let filler = "F".repeat(2000);
        let mut db = Database::new();
        db.meta.database_description = Some(filler.clone());
        let group = project_group(&mut db, "demo");
        layout::put(&mut db, group, "FIRST_KEY", &password());
        let (files, key) = chacha(db);
        let data = &files[DATABASE];
        let xml = vault::decrypt_xml(data, &key).unwrap();
        let text = std::str::from_utf8(&xml).unwrap();
        // gzip of 1 MiB of zeros; a real bomb differs only in its length.
        let gzip = format!(
            "H4sIAAAAAAAA/+3BMQEAAADCoPVPbQhfo{}PgMc6jinAAAQAA==",
            "A".repeat(1355)
        );
        let binaries = |open: &str, close: &str| {
            format!(
                r#"<{open}Binaries><{open}Binary ID="0" Compressed="True">{gzip}</{close}Binary></{close}Binaries>"#
            )
        };
        for carrier in [
            binaries("", ""),
            // Review R2: quotes in a closing tag, and names a hand-written scan split differently.
            format!("<a'><x='></a'><x='>{}'/>", binaries("", "")),
            binaries("a/:", "a/:"),
            binaries("a\x0c:", "a\x0c:"),
        ] {
            let changed =
                text.replacen(&filler, "", 1)
                    .replacen("<Meta>", &format!("<Meta>{carrier}"), 1);
            assert!(changed.len() <= xml.len());
            let tampered = reseal(data, |ct| {
                let at = ct.len() - xml.len();
                for (i, (old, new)) in xml.iter().zip(changed.as_bytes()).enumerate() {
                    ct[at + i] ^= old ^ new;
                }
                ct.truncate(at + changed.len());
            });
            // keepass alone opens it and gunzips the binary; the outer CompressionFlags say 0.
            let opened = vault::open_db(&tampered, &key);
            assert!(opened.is_ok(), "{carrier:?}");
            assert!(check_kdbx_header(&tampered).is_some());
            assert_eq!(
                refusal(&with_database(&files, &tampered)),
                refused().message,
                "{carrier:?}"
            );
        }

        // Nesting one group deeper than hostler writes, made by keepass itself.
        let mut db = Database::new();
        let group = project_group(&mut db, "demo");
        let nested = {
            let mut root = db.root_mut();
            let mut project = root.group_mut(group).unwrap();
            let mut nested = project.add_group();
            nested.name = "nested".into();
            nested.id()
        };
        layout::put(&mut db, nested, "FIRST_KEY", &password());
        let (files, key) = chacha(db);
        assert!(vault::open_db(&files[DATABASE], &key).is_ok());
        assert_eq!(
            refusal(&with_database(&files, &files[DATABASE])),
            refused().message
        );

        let deep = "<a>".repeat(1 << 20);
        let start = Instant::now();
        assert!(check_xml(deep.as_bytes()).is_none());
        assert!(start.elapsed().as_millis() < 100);
        for bad in [
            "<a><!-- x --></a>",
            "<a><![CDATA[x]]></a>",
            "<?xml version=\"1.0\"?><a/>",
            "<?pi?><a/>",
            "<!DOCTYPE a><a/>",
            "</a>",
            "<a>",
            "<a></b>",
            "<a b='>'><Binary/></a>",
            "<a><x:Binaries/></a>",
            "<a><a\x0c:Binary/></a>",
            "<a",
            &*format!("<a><Tags>{}</Tags></a>", ";".repeat(MAX_TAGS + 1)),
            &*format!("<a><Tags>{}</Tags></a>", "&amp;".repeat(22)),
            &*format!("<a>{}</a>", "<Entry/>".repeat(MAX_ENTRIES + 1)),
            &*format!("<a>{}</a>", "<Group/>".repeat(MAX_GROUPS + 1)),
        ] {
            assert!(check_xml(bad.as_bytes()).is_none(), "{bad}");
        }
        for good in [
            "<a b='>'><c/></a>",
            "<a><Tags>hostler-account</Tags><binary/></a>",
        ] {
            assert!(check_xml(good.as_bytes()).is_some(), "{good}");
        }
    }

    #[test]
    fn a_panic_in_keepass_parse_is_a_refusal() {
        let mut db = Database::new();
        project_group(&mut db, "demo");
        let (files, key) = chacha(db);
        // The inner header starts with field 1 (4 bytes); a length of 0 makes keepass panic.
        let tampered = reseal(&files[DATABASE], |ct| ct[1] ^= 4);
        let open = std::panic::AssertUnwindSafe(|| vault::open_db(&tampered, &key));
        assert!(std::panic::catch_unwind(open).is_err());
        assert_eq!(
            refusal(&with_database(&files, &tampered)),
            refused().message
        );
    }

    fn sample(mode: ExportKeyFile, change: bool) -> Export {
        let mut db = Database::new();
        let a = project_group(&mut db, "demo");
        let b = project_group(&mut db, "second-project");
        layout::put(&mut db, a, "FIRST_KEY", &password());
        layout::put(&mut db, b, "SECOND_KEY", &password());
        for field in ["login", "token"] {
            layout::put_account_field(&mut db, a, "tester", field, &password());
        }
        build_archive(db, &password(), mode, change, KdfChoice::Fast).unwrap()
    }

    #[test]
    fn round_trip_all_key_modes_and_password_policies() {
        for (mode, change) in [
            (ExportKeyFile::None, false),
            (ExportKeyFile::Archive, true),
            (ExportKeyFile::Separate, true),
        ] {
            let archive = sample(mode, change);
            let files = unpack(&archive.zip).expect("stored zip");
            assert!(check_kdbx_header(&files[DATABASE]).is_some());
            let manifest = std::str::from_utf8(&files["manifest.json"]).unwrap();
            for name in [
                "demo",
                "second-project",
                "FIRST_KEY",
                "SECOND_KEY",
                "tester",
                "login",
                password().expose(),
            ] {
                assert!(!manifest.contains(name));
            }
            assert_eq!(files.contains_key(KEY), mode == ExportKeyFile::Archive);
            assert_eq!(archive.separate.is_some(), mode == ExportKeyFile::Separate);
            if mode == ExportKeyFile::Separate {
                assert!(
                    read_archive(&archive.zip, &password(), None)
                        .err()
                        .unwrap()
                        .message
                        .contains("choose it")
                );
            }
            let key = archive.separate.as_ref().map(|b| b.as_slice());
            assert!(
                read_archive(&archive.zip, &SecretValue::new("incorrect".into()), key).is_err()
            );
            let opened = read_archive(&archive.zip, &password(), key).unwrap();
            assert_eq!(opened.preview.must_change_password, change);
            assert_eq!(opened.preview.projects.len(), 2);
            let p = opened
                .preview
                .projects
                .iter()
                .find(|p| p.name == "demo")
                .unwrap();
            assert_eq!(p.secrets, ["FIRST_KEY"]);
            assert_eq!(p.accounts[0].fields, ["login", "token"]);
            assert!(
                !serde_json::to_string(&opened.preview)
                    .unwrap()
                    .contains(password().expose())
            );
            let group = opened.db.root().group_by_name("demo").unwrap().id();
            assert!(
                matches!(layout::lookup(&opened.db,group,"FIRST_KEY"),layout::Lookup::Value(v) if v==password())
            );
            assert!(
                matches!(layout::account(&opened.db,group,"tester"),layout::AccountLookup::Found(v) if v.len()==2 && v.iter().all(|(_,v)|*v==password()))
            );
        }
    }

    #[test]
    fn xml_key_and_paths() {
        for name in ["a.zip", "a.ZIP", "a"] {
            assert_eq!(keyx_path(Path::new(name)), Path::new("a.keyx"));
        }
        assert_eq!(keyx_path(Path::new("d/a.txt")), Path::new("d/a.txt.keyx"));
        let xml = keyx(&[0; 32]);
        assert!(
            std::str::from_utf8(&xml)
                .unwrap()
                .contains(r#"Hash="66687AAD""#)
        );
        let key = VaultKey::from_reader(&password(), Some(xml.as_slice())).unwrap();
        let mut db = Database::new();
        db.config.kdf_config = vault::kdf_config(KdfChoice::Fast);
        let bytes = vault::encrypt(&db, &key).unwrap();
        vault::check_key(
            &bytes,
            &VaultKey::from_reader(&password(), Some(&[0; 32][..])).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn hostile_zip_and_manifest() {
        let archive = sample(ExportKeyFile::None, true);
        let files = unpack(&archive.zip).unwrap();
        let manifest = std::str::from_utf8(&files["manifest.json"]).unwrap();
        for changed in [
            manifest.replace(FORMAT, "unknown"),
            manifest.replace(r#""version":1"#, r#""version":2"#),
        ] {
            let zip = pack(&[
                ("manifest.json", changed.as_bytes()),
                (DATABASE, &files[DATABASE]),
            ])
            .unwrap();
            assert!(read_archive(&zip, &password(), None).is_err());
        }
        let extra = pack(&[("../x", b"")]).unwrap();
        assert!(unpack(&extra).is_none());
        let nine = ["a", "b", "c", "d", "e", "f", "g", "h", "i"].map(|s| (s, &[][..]));
        assert!(unpack(&pack(&nine).unwrap()).is_none());
        for name in ["manifest.json", KEY] {
            assert!(unpack(&pack(&[(name, &vec![0; MAX_SMALL + 1])]).unwrap()).is_none());
        }
        assert!(unpack(&pack(&[(DATABASE, &vec![0; 17 << 20])]).unwrap()).is_none());
        let original = pack(&[(DATABASE, b"data")]).unwrap();
        let central = original
            .windows(4)
            .position(|w| w == b"PK\x01\x02")
            .unwrap();
        // A second directory of 20 entries before a one-entry directory whose entry is broken:
        // only the last record is used, so the larger one is never parsed.
        let names: Vec<String> = (0..20).map(|i| format!("e{i}")).collect();
        let many: Vec<_> = names.iter().map(|n| (n.as_str(), &[][..])).collect();
        let mut dual = pack(&many).unwrap().to_vec();
        let broken = dual.len() as u32;
        dual.extend(b"PK\x01\x02");
        dual.extend([0; 43]);
        dual.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
        dual.extend(46u32.to_le_bytes());
        dual.extend(broken.to_le_bytes());
        dual.extend([0, 0]);
        assert!(unpack(&dual).is_none());
        // Two entries named manifest.json: a valid ZIP, renamed in place in both headers.
        let mut twice = pack(&[("manifest.json", b"{}"), ("manifesu.json", b"{}")])
            .unwrap()
            .to_vec();
        let at: Vec<usize> = twice
            .windows(8)
            .enumerate()
            .filter(|(_, w)| w == b"manifesu")
            .map(|(i, _)| i + 7)
            .collect();
        assert_eq!(at.len(), 2);
        for i in at {
            twice[i] = b't';
        }
        let mut zip = ZipIterable::try_new(Cursor::new(&twice[..]), Default::default())
            .unwrap()
            .enforce_header_consistency(true);
        let mut files = zip.files_with_cloned_reader(ZipReadOptions::new()).unwrap();
        let mut names = Vec::new();
        while let Some(file) = files.next() {
            names.push(file.unwrap().name_raw().to_vec());
        }
        assert_eq!(names, [b"manifest.json", b"manifest.json"]);
        assert!(unpack(&twice).is_none());
        for (local, offset, byte) in [(8, 10, 8), (22, 24, 1), (18, 20, 3)] {
            let mut bad = original.clone();
            bad[local] = byte;
            bad[central + offset] = byte;
            assert!(unpack(&bad).is_none());
        }
    }

    fn tlv(out: &mut Vec<u8>, id: u8, value: &[u8]) {
        out.push(id);
        out.extend((value.len() as u32).to_le_bytes());
        out.extend(value);
    }

    #[test]
    fn full_header_walk_and_kdf_limits() {
        let files = unpack(&sample(ExportKeyFile::None, true).zip).unwrap();
        let bytes = &files[DATABASE];
        let mut input = &bytes[12..];
        let mut header = bytes[..12].to_vec();
        let mut kdf = Vec::new();
        while let Some(&id) = input.split_off_first() {
            let value = sized(&mut input).unwrap();
            match id {
                0 => break,
                3 => assert_eq!(value, [0; 4]),
                11 => kdf = value.to_vec(),
                _ => tlv(&mut header, id, value),
            }
        }
        let build = |compression: &[u8], dict: &[u8], extra: Option<(u8, &[u8])>| {
            let mut h = header.clone();
            tlv(&mut h, 3, compression);
            tlv(&mut h, 11, dict);
            if let Some((id, v)) = extra {
                tlv(&mut h, id, v);
            }
            tlv(&mut h, 0, &[]);
            h
        };
        let good = build(&[0; 4], &kdf, None);
        assert!(check_kdbx_header(&good).is_some());
        for end in 0..good.len() {
            assert!(check_kdbx_header(&good[..end]).is_none());
        }
        for index in [0, 4, 10, 13] {
            let mut h = good.clone();
            h[index] ^= 0xff;
            assert!(check_kdbx_header(&h).is_none());
        }
        for h in [
            build(&[0; 3], &kdf, None),
            build(&[1, 0, 0, 0], &kdf, None),
            build(&[0; 4], &kdf, Some((3, &[1, 0, 0, 0]))),
            build(&[0; 4], &kdf, Some((11, &kdf))),
            build(&[0; 4], &kdf, Some((8, &[]))),
            build(&[0; 4], &kdf, Some((1, &vec![0; 65536]))),
            build(
                &[0; 4],
                &kdf,
                Some((12, &[0, 1, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0])),
            ),
        ] {
            assert!(check_kdbx_header(&h).is_none());
        }
        let mut duplicate = kdf.clone();
        duplicate.pop();
        duplicate.extend_from_slice(&kdf[2..]);
        assert!(check_kdbx_header(&build(&[0; 4], &duplicate, None)).is_none());
        for (name, value) in [
            ("M", (65u64 << 20).to_le_bytes().to_vec()),
            ("P", 5u32.to_le_bytes().to_vec()),
            ("I", (ARCHIVE_MAX_ITERATIONS + 1).to_le_bytes().to_vec()),
            (
                "$UUID",
                0xc9d9f39a628a4460bf740d08c18a4feau128
                    .to_be_bytes()
                    .to_vec(),
            ),
        ] {
            let mut bad = kdf.clone();
            let old = dictionary(&kdf).unwrap()[name].1;
            let at = old.as_ptr() as usize - kdf.as_ptr() as usize;
            bad[at..at + value.len()].copy_from_slice(&value);
            let h = build(&[0; 4], &bad, None);
            let start = Instant::now();
            assert!(check_kdbx_header(&h).is_none());
            assert!(start.elapsed().as_millis() < 100);
        }
    }
}
