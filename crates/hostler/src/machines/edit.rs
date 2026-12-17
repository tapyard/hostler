//! Changes to `machines.toml` that hostler writes itself (`machines.thresholds`,
//! `machines.main_disk`): the file is
//! edited in place, so its comments, order and layout stay as the person wrote them. A change
//! is checked by `config::parse` before anything is written.

use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, Value};

use super::config::{self, MAX_FREE_GB};
use crate::contract::machines::{DiskAlert, ThresholdsRequest};

#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    /// No `[[machine]]` with that name.
    UnknownMachine,
    /// The request, or the file it would make, is not valid.
    Invalid(String),
}

const MACHINE_KEYS: [&str; 4] = [
    "disk_percent",
    "disk_free_gb",
    "memory_percent",
    "cpu_percent",
];

/// The keys `reset` removes from a disk's entry; its `alert` stays.
const DISK_KEYS: [&str; 2] = ["disk_percent", "disk_free_gb"];

/// `text` with the thresholds and alert switch of `req` applied.
pub fn set_thresholds(text: &str, req: &ThresholdsRequest) -> Result<String, EditError> {
    let invalid = |m: String| EditError::Invalid(m);
    let nothing = req.disk_percent.is_none()
        && req.disk_free_bytes.is_none()
        && req.memory_percent.is_none()
        && req.cpu_percent.is_none()
        && req.alert.is_none();
    if nothing && !req.reset {
        return Err(invalid("give a threshold to set, or reset".into()));
    }
    if req.mount.is_none() && req.alert.is_some() {
        return Err(invalid(
            "the alert switch belongs to a disk: give its mount".into(),
        ));
    }
    if req.mount.is_some() && (req.memory_percent.is_some() || req.cpu_percent.is_some()) {
        return Err(invalid(
            "a disk has disk thresholds only (disk_percent, disk_free_gb)".into(),
        ));
    }
    if let Some(mount) = &req.mount
        && !config::valid_mount(mount)
    {
        return Err(invalid(format!(
            "mount {mount:?}: a mount point is 1–255 characters, no control ones"
        )));
    }
    let free_gb = match req.disk_free_bytes {
        Some(b) if b as f64 / 1e9 > MAX_FREE_GB => {
            return Err(invalid(format!(
                "disk_free_gb = {}: it must be 0–100000",
                b as f64 / 1e9
            )));
        }
        Some(b) => Some(gb_value(b)),
        None => None,
    };

    let mut doc = document(text)?;
    let machine = find_machine(&mut doc, &req.machine)?;

    let mut values: Vec<(&str, Value)> = Vec::new();
    if let Some(p) = req.disk_percent {
        values.push(("disk_percent", Value::from(i64::from(p))));
    }
    if let Some(v) = free_gb {
        values.push(("disk_free_gb", v));
    }
    if let Some(p) = req.memory_percent {
        values.push(("memory_percent", Value::from(i64::from(p))));
    }
    if let Some(p) = req.cpu_percent {
        values.push(("cpu_percent", Value::from(i64::from(p))));
    }

    match &req.mount {
        Some(mount) => {
            let mut remove: Vec<&str> = Vec::new();
            if req.reset {
                remove.extend(DISK_KEYS);
            }
            match req.alert {
                Some(DiskAlert::On) => values.insert(0, ("alert", Value::from(true))),
                Some(DiskAlert::Off) => values.insert(0, ("alert", Value::from(false))),
                Some(DiskAlert::Default) => remove.push("alert"),
                None => {}
            }
            set_disk(machine, mount, &remove, values)?
        }
        None => set_machine(machine, req.reset, values)?,
    }
    checked(doc)
}

/// `text` with the machine's `main_disk` set to `mount`, or removed (the system disk again).
pub fn set_main_disk(text: &str, machine: &str, mount: Option<&str>) -> Result<String, EditError> {
    if let Some(mount) = mount
        && !config::valid_mount(mount)
    {
        return Err(EditError::Invalid(format!(
            "mount {mount:?}: a mount point is 1–255 characters, no control ones"
        )));
    }
    let mut doc = document(text)?;
    let table = find_machine(&mut doc, machine)?;
    match mount {
        Some(mount) => put(table, vec![("main_disk", Value::from(mount))]),
        None => {
            table.remove("main_disk");
        }
    }
    checked(doc)
}

fn document(text: &str) -> Result<DocumentMut, EditError> {
    text.parse()
        .map_err(|e| EditError::Invalid(format!("machines.toml is not valid: {e}")))
}

fn find_machine<'a>(doc: &'a mut DocumentMut, name: &str) -> Result<&'a mut Table, EditError> {
    doc.get_mut("machine")
        .and_then(Item::as_array_of_tables_mut)
        .and_then(|machines| {
            machines
                .iter_mut()
                .find(|m| m.get("name").and_then(Item::as_str) == Some(name))
        })
        .ok_or(EditError::UnknownMachine)
}

/// The edited text, once the parser accepts it.
fn checked(doc: DocumentMut) -> Result<String, EditError> {
    let out = doc.to_string();
    config::parse(&out).map_err(EditError::Invalid)?;
    Ok(out)
}

/// The machine's own `thresholds`: an inline table unless the file has it as a table.
fn set_machine(
    machine: &mut Table,
    reset: bool,
    values: Vec<(&str, Value)>,
) -> Result<(), EditError> {
    if machine.get("thresholds").is_none() {
        if values.is_empty() {
            return Ok(());
        }
        machine.insert(
            "thresholds",
            Item::Value(Value::InlineTable(InlineTable::new())),
        );
    }
    let table = machine
        .get_mut("thresholds")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| EditError::Invalid("the machine's thresholds is not a table".into()))?;
    if reset {
        for key in MACHINE_KEYS {
            table.remove(key);
        }
    }
    put(table, values);
    if let Some(t) = machine
        .get_mut("thresholds")
        .and_then(Item::as_inline_table_mut)
    {
        t.fmt();
    }
    if machine
        .get("thresholds")
        .and_then(Item::as_table_like)
        .is_some_and(|t| t.is_empty())
    {
        machine.remove("thresholds");
    }
    Ok(())
}

/// `[machine.disks."<mount>"]` under the machine; an inline `disks = { … }` stays inline.
/// `remove` goes first, then `values`; an entry left empty goes.
fn set_disk(
    machine: &mut Table,
    mount: &str,
    remove: &[&str],
    values: Vec<(&str, Value)>,
) -> Result<(), EditError> {
    if machine.get("disks").is_none() {
        if values.is_empty() {
            return Ok(());
        }
        let mut disks = Table::new();
        disks.set_implicit(true);
        machine.insert("disks", Item::Table(disks));
    }
    let inline = machine.get("disks").is_some_and(Item::is_inline_table);
    let disks = machine
        .get_mut("disks")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| EditError::Invalid("the machine's disks is not a table".into()))?;
    if let Some(disk) = disks.get_mut(mount).and_then(Item::as_table_like_mut) {
        for key in remove {
            disk.remove(key);
        }
    }
    if !values.is_empty() {
        if disks.get(mount).is_none() {
            let item = if inline || disks.is_dotted() {
                Item::Value(Value::InlineTable(InlineTable::new()))
            } else {
                Item::Table(Table::new())
            };
            disks.insert(mount, item);
        }
        let disk = disks
            .get_mut(mount)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| {
                EditError::Invalid(format!("disks {mount:?} in machines.toml is not a table"))
            })?;
        put(disk, values);
    }
    if disks
        .get(mount)
        .and_then(Item::as_table_like)
        .is_some_and(|d| d.is_empty())
    {
        disks.remove(mount);
    }
    if disks.is_empty() {
        machine.remove("disks");
    } else if let Some(t) = machine.get_mut("disks").and_then(Item::as_inline_table_mut) {
        t.fmt();
    }
    Ok(())
}

fn put(table: &mut dyn TableLike, values: Vec<(&str, Value)>) {
    for (key, value) in values {
        match table.get_mut(key) {
            // Keeps the comment after the old value.
            Some(Item::Value(old)) => {
                let decor = old.decor().clone();
                *old = value;
                *old.decor_mut() = decor;
            }
            _ => {
                table.insert(key, Item::Value(value));
            }
        }
    }
}

/// Bytes as `disk_free_gb`: whole GB as an integer, else GB with up to three decimals.
fn gb_value(bytes: u64) -> Value {
    if bytes.is_multiple_of(1_000_000_000) {
        Value::from((bytes / 1_000_000_000) as i64)
    } else {
        Value::from((bytes as f64 / 1e6).round() / 1e3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"# my machines
interval = 60

[thresholds]
disk_percent = 90   # everywhere

# ---- here ----

[[machine]]
name = "mbp"
host = "local"

# ---- servers ----

[[machine]]
name = "vps"
host = "vps"
thresholds = { disk_percent = 80 }  # small disks
"#;

    fn req(machine: &str, mount: Option<&str>) -> ThresholdsRequest {
        ThresholdsRequest {
            machine: machine.into(),
            mount: mount.map(Into::into),
            disk_percent: None,
            disk_free_bytes: None,
            memory_percent: None,
            cpu_percent: None,
            reset: false,
            alert: None,
        }
    }

    #[test]
    fn a_disk_gets_its_own_table_under_its_machine() {
        let mut r = req("mbp", Some("/Volumes/Transcend"));
        r.disk_percent = Some(97);
        let out = set_thresholds(FILE, &r).unwrap();
        assert_eq!(
            out,
            FILE.replace(
                "host = \"local\"\n",
                "host = \"local\"\n\n[machine.disks.\"/Volumes/Transcend\"]\ndisk_percent = 97\n"
            )
        );
        let config = config::parse(&out).unwrap();
        assert_eq!(
            config.machines[0].thresholds.disk("/Volumes/Transcend"),
            (97, 20_000_000_000)
        );
        assert_eq!(
            config.machines[0].thresholds.disk("/"),
            (90, 20_000_000_000)
        );

        // A second value goes into the same table; the free limit in whole GB.
        let mut r = req("mbp", Some("/Volumes/Transcend"));
        r.disk_free_bytes = Some(5_000_000_000);
        let again = set_thresholds(&out, &r).unwrap();
        assert!(again.contains(
            "[machine.disks.\"/Volumes/Transcend\"]\ndisk_percent = 97\ndisk_free_gb = 5\n"
        ));
        // Reset removes the disk and the empty disks table with it.
        let mut r = req("mbp", Some("/Volumes/Transcend"));
        r.reset = true;
        assert_eq!(set_thresholds(&again, &r).unwrap(), FILE);
    }

    #[test]
    fn machine_thresholds_keep_the_inline_table_and_its_comment() {
        let mut r = req("vps", None);
        r.disk_percent = Some(85);
        r.memory_percent = Some(99);
        let out = set_thresholds(FILE, &r).unwrap();
        assert!(
            out.contains("thresholds = { disk_percent = 85, memory_percent = 99 }  # small disks"),
            "{out}"
        );
        let mut r = req("vps", None);
        r.reset = true;
        let reset = set_thresholds(&out, &r).unwrap();
        assert!(!reset.contains("thresholds = {"), "{reset}");
        assert!(reset.starts_with("# my machines\ninterval = 60\n"));

        // A machine without thresholds gets an inline table.
        let mut r = req("mbp", None);
        r.cpu_percent = Some(99);
        let out = set_thresholds(FILE, &r).unwrap();
        assert!(
            out.contains("host = \"local\"\nthresholds = { cpu_percent = 99 }\n"),
            "{out}"
        );
    }

    #[test]
    fn an_inline_disks_table_stays_inline() {
        let file =
            "[[machine]]\nname = \"a\"\nhost = \"h\"\ndisks = { \"D:\" = { disk_percent = 95 } }\n";
        let mut r = req("a", Some("E:"));
        r.disk_percent = Some(99);
        let out = set_thresholds(file, &r).unwrap();
        let config = config::parse(&out).unwrap();
        assert_eq!(config.machines[0].thresholds.disk("D:").0, 95);
        assert_eq!(config.machines[0].thresholds.disk("E:").0, 99);
        assert!(!out.contains("[machine.disks"), "{out}");
    }

    #[test]
    fn bad_requests_are_refused_and_nothing_is_made() {
        let mut r = req("nope", None);
        r.disk_percent = Some(95);
        assert_eq!(set_thresholds(FILE, &r), Err(EditError::UnknownMachine));

        let r = req("mbp", None);
        assert!(matches!(
            set_thresholds(FILE, &r),
            Err(EditError::Invalid(_))
        ));

        let mut r = req("mbp", Some("/"));
        r.memory_percent = Some(95);
        assert!(matches!(
            set_thresholds(FILE, &r),
            Err(EditError::Invalid(_))
        ));

        // Out of range: caught by the parser the result must pass.
        let mut r = req("mbp", Some("/"));
        r.disk_percent = Some(0);
        let Err(EditError::Invalid(m)) = set_thresholds(FILE, &r) else {
            panic!()
        };
        assert!(m.contains("disk_percent = 0"), "{m}");

        let mut r = req("mbp", Some("/"));
        r.disk_free_bytes = Some(200_000 * 1_000_000_000);
        assert!(matches!(
            set_thresholds(FILE, &r),
            Err(EditError::Invalid(_))
        ));

        // Reset of something never set changes nothing.
        let mut r = req("mbp", Some("/"));
        r.reset = true;
        assert_eq!(set_thresholds(FILE, &r).unwrap(), FILE);
    }

    #[test]
    fn the_alert_switch_is_kept_apart_from_the_thresholds() {
        let mut r = req("mbp", Some("D:"));
        r.alert = Some(DiskAlert::On);
        r.disk_percent = Some(97);
        let on = set_thresholds(FILE, &r).unwrap();
        assert!(
            on.contains("[machine.disks.\"D:\"]\nalert = true\ndisk_percent = 97\n"),
            "{on}"
        );
        let t = &config::parse(&on).unwrap().machines[0].thresholds;
        assert!(t.disk_alerts("D:", false));

        // Reset removes the thresholds only; the switch stays.
        let mut r = req("mbp", Some("D:"));
        r.reset = true;
        let reset = set_thresholds(&on, &r).unwrap();
        assert!(
            reset.contains("[machine.disks.\"D:\"]\nalert = true\n\n"),
            "{reset}"
        );
        assert!(!reset.contains("disk_percent = 97"), "{reset}");

        // Off replaces the value in place; default removes it and the then-empty entry.
        let mut r = req("mbp", Some("D:"));
        r.alert = Some(DiskAlert::Off);
        let off = set_thresholds(&reset, &r).unwrap();
        assert!(
            off.contains("[machine.disks.\"D:\"]\nalert = false\n"),
            "{off}"
        );
        assert!(
            !config::parse(&off).unwrap().machines[0]
                .thresholds
                .disk_alerts("D:", true)
        );
        let mut r = req("mbp", Some("D:"));
        r.alert = Some(DiskAlert::Default);
        assert_eq!(set_thresholds(&off, &r).unwrap(), FILE);

        // An inline disks table stays inline.
        let file =
            "[[machine]]\nname = \"a\"\nhost = \"h\"\ndisks = { \"D:\" = { disk_percent = 95 } }\n";
        let mut r = req("a", Some("D:"));
        r.alert = Some(DiskAlert::Off);
        let out = set_thresholds(file, &r).unwrap();
        assert!(!out.contains("[machine.disks"), "{out}");
        let t = &config::parse(&out).unwrap().machines[0].thresholds;
        assert_eq!((t.disk("D:").0, t.disk_alerts("D:", true)), (95, false));

        // The switch needs a disk.
        let mut r = req("mbp", None);
        r.alert = Some(DiskAlert::On);
        assert!(matches!(
            set_thresholds(FILE, &r),
            Err(EditError::Invalid(_))
        ));
    }

    #[test]
    fn the_main_disk_is_set_and_cleared_in_place() {
        let out = set_main_disk(FILE, "vps", Some("/data")).unwrap();
        assert_eq!(
            out,
            FILE.replace(
                "thresholds = { disk_percent = 80 }  # small disks\n",
                "thresholds = { disk_percent = 80 }  # small disks\nmain_disk = \"/data\"\n"
            )
        );
        assert_eq!(
            config::parse(&out).unwrap().machines[1]
                .thresholds
                .main_disk
                .as_deref(),
            Some("/data")
        );
        let commented = out.replace("main_disk = \"/data\"", "main_disk = \"/data\" # mine");
        let again = set_main_disk(&commented, "vps", Some("/srv")).unwrap();
        assert!(again.contains("main_disk = \"/srv\" # mine"), "{again}");
        assert_eq!(set_main_disk(&out, "vps", None).unwrap(), FILE);
        assert_eq!(
            set_main_disk(FILE, "nope", None),
            Err(EditError::UnknownMachine)
        );
        assert!(matches!(
            set_main_disk(FILE, "vps", Some("")),
            Err(EditError::Invalid(_))
        ));
    }

    #[test]
    fn free_space_in_gb() {
        assert_eq!(gb_value(20_000_000_000).to_string(), "20");
        assert_eq!(gb_value(2_500_000_000).to_string(), "2.5");
        assert_eq!(gb_value(0).to_string(), "0");
    }
}
