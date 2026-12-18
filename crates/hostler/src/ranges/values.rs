//! The values of a pool (plan "Design / Ranges"): ports are plain decimal numbers; a block pool's
//! values are decimal digit strings of one length with an optional leading `+`, which is kept.
//! Both compare as u64. Values never live in a signed SQLite integer: ports fit in 16 bits, and
//! block values stay text inside the JSON columns.

/// The text form of a block pool's values: whether they carry a leading `+`, and their digit
/// count (leading zeros kept).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValueFormat {
    pub plus: bool,
    pub digits: usize,
}

/// At most 20 digits: `u64::MAX` has 20. A 20-digit value above it is refused as an overflow.
pub const MAX_DIGITS: usize = 20;

impl ValueFormat {
    /// The format a pool's `from` value sets for every value of the pool.
    pub fn of(text: &str) -> Result<ValueFormat, String> {
        let (plus, digits) = split(text)?;
        Ok(ValueFormat {
            plus,
            digits: digits.len(),
        })
    }

    /// Parses `text`, which must have exactly this format.
    pub fn parse(&self, text: &str) -> Result<u64, String> {
        let (plus, digits) = split(text)?;
        if plus != self.plus || digits.len() != self.digits {
            return Err(format!(
                "{text} does not have the pool's form ({})",
                self.describe()
            ));
        }
        digits
            .parse::<u64>()
            .map_err(|_| format!("{text} overflows a 64-bit value"))
    }

    /// The text of `value` in this format; an error when it needs more digits.
    pub fn format(&self, value: u64) -> Result<String, String> {
        let digits = format!("{value:0width$}", width = self.digits);
        if digits.len() != self.digits {
            return Err(format!(
                "{value} does not fit the pool's form ({})",
                self.describe()
            ));
        }
        Ok(if self.plus {
            format!("+{digits}")
        } else {
            digits
        })
    }

    fn describe(&self) -> String {
        format!(
            "{} decimal digits{}",
            self.digits,
            if self.plus { " after a leading +" } else { "" }
        )
    }
}

fn split(text: &str) -> Result<(bool, &str), String> {
    let (plus, digits) = match text.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("a value must be decimal digits with an optional leading +".into());
    }
    if digits.len() > MAX_DIGITS {
        return Err(format!("a value has at most {MAX_DIGITS} digits"));
    }
    Ok((plus, digits))
}

/// A port as the wire carries it: canonical decimal (no sign, no leading zero), 1–65535.
pub fn parse_port(text: &str) -> Result<u64, String> {
    let value = text
        .parse::<u64>()
        .ok()
        .filter(|value| value.to_string() == text)
        .ok_or_else(|| "a port must be a plain decimal number".to_string())?;
    if !(1..=65535).contains(&value) {
        return Err(format!("{value} is not a port (1-65535)"));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_values_keep_their_plus_and_width() {
        let format = ValueFormat::of("+79996660000").unwrap();
        assert_eq!(
            format,
            ValueFormat {
                plus: true,
                digits: 11
            }
        );
        assert_eq!(format.parse("+79996660100").unwrap(), 79_996_660_100);
        assert_eq!(format.format(79_996_660_100).unwrap(), "+79996660100");
        // Mixed forms are refused.
        assert!(format.parse("79996660100").is_err());
        assert!(format.parse("+7999666010").is_err());
        assert!(format.format(100_000_000_000).is_err());

        let padded = ValueFormat::of("0100").unwrap();
        assert_eq!(padded.format(7).unwrap(), "0007");
        assert_eq!(padded.parse("0007").unwrap(), 7);
    }

    #[test]
    fn overflow_and_garbage_are_refused() {
        let format = ValueFormat::of("00000000000000000000").unwrap();
        assert_eq!(format.parse("18446744073709551615").unwrap(), u64::MAX);
        assert!(format.parse("18446744073709551616").is_err());
        for bad in ["", "+", "1-2", "++1", " 1", "1e3", "١٢"] {
            assert!(ValueFormat::of(bad).is_err(), "{bad:?}");
        }
        assert!(ValueFormat::of("123456789012345678901").is_err());
    }

    #[test]
    fn ports_are_canonical() {
        assert_eq!(parse_port("12100").unwrap(), 12100);
        for bad in ["012100", "+12100", "0", "65536", "", "12 100"] {
            assert!(parse_port(bad).is_err(), "{bad:?}");
        }
    }
}
