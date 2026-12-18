//! Pool definitions and their maths (plan "Design / Ranges"): the ports pool's rules and the
//! block pools' aligned blocks with reserved runs. Pure functions; the store applies them
//! inside its transactions.

use crate::contract::ranges::{
    PORTS_POOL, RangePoolDefinition, RangePoolKind, RangeRun, RangeSlotValue,
};

use super::valid_name;
use super::values::{ValueFormat, parse_port};

/// The lowest port a pool may hold: below it are the privileged ports.
pub const PORTS_MIN: u64 = 1024;
pub const PORTS_MAX: u64 = 65535;
/// adb's server (5037) and Metro's fallback ports (8081, 8082): never in the ports pool.
pub const FORBIDDEN_PORTS: [u64; 3] = [5037, 8081, 8082];
/// The warning when the OS ephemeral range cannot be read (projectTooling's parity, L2).
pub const EPHEMERAL_UNREAD: &str = "the ephemeral range could not be read; not checked";

/// A definition, parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    Ports { from: u64, to: u64 },
    Block(BlockShape),
}

/// A block pool: blocks of `size` values aligned to `from`, never inside a reserved run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockShape {
    pub format: ValueFormat,
    pub from: u64,
    pub to: u64,
    pub size: u64,
    /// Sorted, inclusive, aligned to whole blocks, never overlapping.
    pub reserved: Vec<(u64, u64)>,
}

/// Parses and checks a definition on its own: name, kind, value forms, bounds, size and
/// reserved runs. The ports pool's ephemeral check is `check_ephemeral`'s. Every problem is
/// listed.
pub fn shape(def: &RangePoolDefinition) -> Result<Shape, Vec<String>> {
    // Sizes first, before any diagnostic quotes the definition (HR-9).
    if def.name.len() > super::MAX_NAME_BYTES {
        return Err(vec![format!(
            "the pool name must be 1 to {} lowercase letters, digits, - or _, starting with a \
             letter",
            super::MAX_NAME_BYTES
        )]);
    }
    if def.reserved.len() > super::MAX_RESERVED_RUNS {
        return Err(vec![format!(
            "at most {} reserved runs",
            super::MAX_RESERVED_RUNS
        )]);
    }
    let long = |text: &str| text.len() > super::MAX_VALUE_BYTES;
    if long(&def.from)
        || long(&def.to)
        || def
            .reserved
            .iter()
            .any(|run| long(&run.from) || long(&run.to))
    {
        return Err(vec![format!(
            "a value has at most {} digits after an optional +",
            super::values::MAX_DIGITS
        )]);
    }
    let mut problems = Vec::new();
    if !valid_name(&def.name) {
        problems.push(format!(
            "the pool name must be 1 to 32 lowercase letters, digits, - or _, starting with a \
             letter{}",
            named(&def.name)
        ));
    }
    match (def.kind, def.name == PORTS_POOL) {
        (RangePoolKind::Ports, false) => problems.push(format!(
            "only the pool named {PORTS_POOL} has the kind ports"
        )),
        (RangePoolKind::Block, true) => problems.push(format!(
            "the pool named {PORTS_POOL} is the machine's port pool; its kind is ports"
        )),
        _ => {}
    }
    let shape = match def.kind {
        RangePoolKind::Ports => ports_shape(def, &mut problems),
        RangePoolKind::Block => block_shape(def, &mut problems),
    };
    match shape {
        Some(shape) if problems.is_empty() => Ok(shape),
        _ => Err(problems),
    }
}

fn named(name: &str) -> String {
    if valid_name(name) || name.is_empty() || name.chars().count() > 64 {
        String::new()
    } else {
        format!(" ({name:?})")
    }
}

fn ports_shape(def: &RangePoolDefinition, problems: &mut Vec<String>) -> Option<Shape> {
    if def.size.is_some() {
        problems.push("the ports pool takes no size".into());
    }
    if !def.reserved.is_empty() {
        problems.push("the ports pool takes no reserved runs".into());
    }
    let from = parse_port(&def.from).map_err(|e| problems.push(format!("from: {e}")));
    let to = parse_port(&def.to).map_err(|e| problems.push(format!("to: {e}")));
    let (Ok(from), Ok(to)) = (from, to) else {
        return None;
    };
    if from > to {
        problems.push(format!("from ({from}) is above to ({to})"));
        return None;
    }
    if from < PORTS_MIN {
        problems.push(format!(
            "the ports pool must lie inside {PORTS_MIN}-{PORTS_MAX}: {from} is a privileged port"
        ));
    }
    for port in FORBIDDEN_PORTS {
        if (from..=to).contains(&port) {
            problems.push(format!(
                "the ports pool must not contain {port} (adb's server or Metro's fallback ports \
                 5037, 8081, 8082)"
            ));
        }
    }
    Some(Shape::Ports { from, to })
}

fn block_shape(def: &RangePoolDefinition, problems: &mut Vec<String>) -> Option<Shape> {
    let size = match def.size {
        Some(0) => {
            problems.push("size must be at least 1".into());
            None
        }
        Some(size) => Some(size),
        None => {
            problems.push("a block pool needs a size".into());
            None
        }
    };
    let format = ValueFormat::of(&def.from).map_err(|e| problems.push(format!("from: {e}")));
    let format = format.ok()?;
    let from = format
        .parse(&def.from)
        .map_err(|e| problems.push(format!("from: {e}")))
        .ok();
    let to = format
        .parse(&def.to)
        .map_err(|e| problems.push(format!("to: {e}")))
        .ok();
    let (Some(from), Some(to), Some(size)) = (from, to, size) else {
        return None;
    };
    if from > to {
        problems.push(format!("from ({}) is above to ({})", def.from, def.to));
        return None;
    }
    if to - from < size - 1 {
        problems.push(format!(
            "the pool {}-{} is smaller than one block of {size}",
            def.from, def.to
        ));
        return None;
    }
    let mut reserved = Vec::new();
    for run in &def.reserved {
        let label = format!("reserved {}..{}", run.from, run.to);
        let (Ok(start), Ok(end)) = (format.parse(&run.from), format.parse(&run.to)) else {
            problems.push(format!("{label}: not in the pool's form"));
            continue;
        };
        if start > end {
            problems.push(format!("{label}: its start is above its end"));
        } else if start < from || end > to {
            problems.push(format!("{label}: outside the pool"));
        } else if !(start - from).is_multiple_of(size) || (end - from) % size != size - 1 {
            problems.push(format!("{label}: not aligned to the blocks of {size}"));
        } else {
            reserved.push((start, end));
        }
    }
    reserved.sort_unstable();
    for pair in reserved.windows(2) {
        if pair[1].0 <= pair[0].1 {
            problems.push(format!(
                "reserved runs overlap at {}",
                format.format(pair[1].0).unwrap_or_default()
            ));
        }
    }
    Some(Shape::Block(BlockShape {
        format,
        from,
        to,
        size,
        reserved,
    }))
}

/// The ports pool against the OS ephemeral range: `Ok(None)` when outside it, `Ok(Some(warning))`
/// when the range could not be read (the pool is set anyway, L2), `Err` on an overlap.
pub fn check_ephemeral(
    from: u64,
    to: u64,
    ephemeral: &Result<(u16, u16), String>,
) -> Result<Option<String>, String> {
    match ephemeral {
        Ok((low, high)) => {
            let (low, high) = (u64::from(*low), u64::from(*high));
            if from <= high && to >= low {
                Err(format!(
                    "the ports pool {from}-{to} overlaps the OS ephemeral range {low}-{high}; \
                     choose ports outside it"
                ))
            } else {
                Ok(None)
            }
        }
        Err(_) => Ok(Some(EPHEMERAL_UNREAD.into())),
    }
}

impl BlockShape {
    /// The block starting at `start`, when `start` is aligned and the block fits the pool.
    pub fn block_at(&self, start: u64) -> Option<(u64, u64)> {
        if start < self.from || !(start - self.from).is_multiple_of(self.size) {
            return None;
        }
        let end = start.checked_add(self.size - 1)?;
        (end <= self.to).then_some((start, end))
    }

    pub fn overlaps_reserved(&self, block: (u64, u64)) -> bool {
        self.reserved.iter().any(|run| overlap(*run, block))
    }

    /// Why `block` cannot be held in this pool: misaligned, outside, or inside a reserved run.
    pub fn misfit(&self, block: (u64, u64)) -> Option<&'static str> {
        match self.block_at(block.0) {
            Some(aligned) if aligned == block => self
                .overlaps_reserved(block)
                .then_some("inside a reserved run"),
            _ => Some("not an aligned block of the pool"),
        }
    }

    /// The lowest aligned block that overlaps neither `taken` nor a reserved run.
    pub fn first_free(&self, taken: &[(u64, u64)]) -> Option<(u64, u64)> {
        let mut occupied: Vec<(u64, u64)> = taken.iter().chain(&self.reserved).copied().collect();
        occupied.sort_unstable();
        let mut index: u64 = 0;
        loop {
            let start = self.from.checked_add(index.checked_mul(self.size)?)?;
            let block = self.block_at(start)?;
            match occupied.iter().find(|run| overlap(**run, block)) {
                None => return Some(block),
                // Jump past the run; `run.1 >= start`, so the index always grows.
                Some(run) => index = ((run.1 - self.from) / self.size).checked_add(1)?,
            }
        }
    }

    /// The slot value of a block.
    pub fn slot(&self, slot: &str, block: (u64, u64)) -> Result<RangeSlotValue, String> {
        Ok(RangeSlotValue {
            slot: slot.to_string(),
            value: self.format.format(block.0)?,
            last: Some(self.format.format(block.1)?),
        })
    }

    /// The block a stored or imported slot value names (`last` is required and checked).
    pub fn parse_slot(&self, value: &RangeSlotValue) -> Result<(u64, u64), String> {
        let start = self.format.parse(&value.value)?;
        let end = match &value.last {
            Some(last) => self.format.parse(last)?,
            None => {
                return Err(format!(
                    "{}: a block value needs its last value",
                    value.value
                ));
            }
        };
        Ok((start, end))
    }
}

pub fn overlap(a: (u64, u64), b: (u64, u64)) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

/// A definition's text, for messages: `name kind from-to [size] [reserved]`.
pub fn describe(def: &RangePoolDefinition) -> String {
    let mut text = format!(
        "{} ({}) {}-{}",
        def.name,
        match def.kind {
            RangePoolKind::Ports => "ports",
            RangePoolKind::Block => "block",
        },
        def.from,
        def.to
    );
    if let Some(size) = def.size {
        text.push_str(&format!(", size {size}"));
    }
    for RangeRun { from, to } in &def.reserved {
        text.push_str(&format!(", reserved {from}..{to}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(from: &str, to: &str, size: u64, reserved: &[(&str, &str)]) -> RangePoolDefinition {
        RangePoolDefinition {
            name: "phones".into(),
            kind: RangePoolKind::Block,
            from: from.into(),
            to: to.into(),
            size: Some(size),
            reserved: reserved
                .iter()
                .map(|(from, to)| RangeRun {
                    from: (*from).into(),
                    to: (*to).into(),
                })
                .collect(),
        }
    }

    fn ports(from: &str, to: &str) -> RangePoolDefinition {
        RangePoolDefinition {
            name: PORTS_POOL.into(),
            kind: RangePoolKind::Ports,
            from: from.into(),
            to: to.into(),
            size: None,
            reserved: Vec::new(),
        }
    }

    #[test]
    fn first_free_skips_taken_and_reserved_lowest_first() {
        let Shape::Block(shape) = shape(&block("1000", "1999", 100, &[("1100", "1199")])).unwrap()
        else {
            panic!()
        };
        assert_eq!(shape.first_free(&[]), Some((1000, 1099)));
        assert_eq!(shape.first_free(&[(1000, 1099)]), Some((1200, 1299)));
        assert_eq!(
            shape.first_free(&[(1000, 1099), (1300, 1399)]),
            Some((1200, 1299))
        );
        let all: Vec<(u64, u64)> = (0..10)
            .filter(|k| *k != 1)
            .map(|k| (1000 + k * 100, 1099 + k * 100))
            .collect();
        assert_eq!(shape.first_free(&all), None);
        // A partial last block is never issued.
        let Shape::Block(tail) = shape_ok(block("1000", "1150", 100, &[])) else {
            panic!()
        };
        assert_eq!(tail.first_free(&[(1000, 1099)]), None);
    }

    fn shape_ok(def: RangePoolDefinition) -> Shape {
        shape(&def).unwrap()
    }

    /// R1 H1b-4: a run that reaches `u64::MAX` ends the search instead of wrapping the index.
    #[test]
    fn first_free_never_overflows_at_the_top_of_u64() {
        let whole = |reserved: &[(&str, &str)]| {
            let Shape::Block(shape) = shape_ok(block(
                "00000000000000000000",
                "18446744073709551615",
                1,
                reserved,
            )) else {
                panic!()
            };
            shape
        };
        let all = whole(&[("00000000000000000000", "18446744073709551615")]);
        assert_eq!(all.first_free(&[]), None);
        let taken_all = whole(&[]);
        assert_eq!(taken_all.first_free(&[(0, u64::MAX)]), None);
        // A run ending one below the maximum leaves the last singleton free.
        let one_left = whole(&[("00000000000000000000", "18446744073709551614")]);
        assert_eq!(one_left.first_free(&[]), Some((u64::MAX, u64::MAX)));
        assert_eq!(
            whole(&[]).first_free(&[(0, u64::MAX - 1)]),
            Some((u64::MAX, u64::MAX))
        );
    }

    #[test]
    fn block_definitions_are_checked() {
        let bad = |def: RangePoolDefinition| shape(&def).unwrap_err().join("; ");
        assert!(bad(block("1000", "1999", 0, &[])).contains("size must be at least 1"));
        assert!(bad(block("1999", "1000", 10, &[])).contains("is above"));
        assert!(bad(block("1000", "+1999", 10, &[])).contains("form"));
        assert!(bad(block("1000", "19999", 10, &[])).contains("form"));
        assert!(bad(block("1000", "1999", 100, &[("1050", "1149")])).contains("not aligned"));
        assert!(bad(block("1000", "1999", 100, &[("1100", "1150")])).contains("not aligned"));
        assert!(
            bad(block(
                "1000",
                "1999",
                100,
                &[("1100", "1299"), ("1200", "1299")]
            ))
            .contains("overlap")
        );
        assert!(bad(block("1000", "1999", 100, &[("2000", "2099")])).contains("outside"));
        assert!(
            bad(block(
                "18446744073709551600",
                "18446744073709551616",
                1,
                &[]
            ))
            .contains("overflow")
        );
        assert!(bad(block("1000", "1050", 100, &[])).contains("smaller than one block"));
        // The top of u64 is usable without overflow.
        let Shape::Block(top) = shape_ok(block(
            "18446744073709551600",
            "18446744073709551615",
            8,
            &[],
        )) else {
            panic!()
        };
        assert_eq!(
            top.first_free(&[(18_446_744_073_709_551_600, 18_446_744_073_709_551_607)]),
            Some((18_446_744_073_709_551_608, u64::MAX))
        );
        assert_eq!(
            top.first_free(&[(18_446_744_073_709_551_600, u64::MAX)]),
            None
        );
    }

    #[test]
    fn ports_rules() {
        assert_eq!(
            shape_ok(ports("12100", "12999")),
            Shape::Ports {
                from: 12100,
                to: 12999
            }
        );
        let bad = |def: RangePoolDefinition| shape(&def).unwrap_err().join("; ");
        assert!(bad(ports("1000", "2000")).contains("privileged"));
        for (from, to, port) in [
            ("5000", "5100", "5037"),
            ("8000", "8081", "8081"),
            ("8082", "8090", "8082"),
        ] {
            assert!(bad(ports(from, to)).contains(port), "{from}-{to}");
        }
        assert!(bad(ports("12999", "12100")).contains("is above"));
        let mut named = ports("12100", "12999");
        named.name = "metro".into();
        assert!(bad(named).contains("only the pool named ports"));
        let mut sized = ports("12100", "12999");
        sized.size = Some(2);
        assert!(bad(sized).contains("no size"));
    }

    #[test]
    fn ephemeral_overlap_refuses_and_an_unread_probe_warns() {
        let probe = Ok((49152, 65535));
        assert_eq!(check_ephemeral(12100, 12999, &probe), Ok(None));
        assert!(
            check_ephemeral(49000, 49152, &probe)
                .unwrap_err()
                .contains("49152-65535")
        );
        assert_eq!(
            check_ephemeral(12100, 12999, &Err("no sysctl".into())),
            Ok(Some(EPHEMERAL_UNREAD.into()))
        );
    }
}
