//! The `.env` parser of `hostler secret import` (plan P2, Task 2), and the names-only scanner
//! of `hostler init` and `hostler doctor` (plan P6 Task 1).

use zeroize::Zeroizing;

use crate::secrets::valid_secret_name;
use crate::secrets::value::SecretValue;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DotenvEntry {
    pub line: usize,
    pub name: String,
    pub value: SecretValue,
}

/// A problem that can be shown to a person: it never contains anything right of a `=`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DotenvProblem {
    pub line: usize,
    pub message: String,
}

/// Parses `KEY=VALUE` lines. The import is all-or-nothing, so any problem is an `Err`.
pub fn parse(src: &str) -> Result<Vec<DotenvEntry>, Vec<DotenvProblem>> {
    let mut entries = Vec::new();
    let mut problems = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    for (index, raw) in src.lines().enumerate() {
        let line = index + 1;
        let (name, value_start) = match head(raw, line) {
            Ok(None) => continue,
            Ok(Some(head)) => head,
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        if !seen.insert(name.to_string()) {
            problems.push(problem(line, format!("duplicate name {name}")));
            continue;
        }
        match parse_value(&raw[value_start..]) {
            Ok(value) => entries.push(DotenvEntry {
                line,
                name: name.to_string(),
                value: SecretValue::new(value),
            }),
            Err(message) => problems.push(problem(line, message)),
        }
    }

    if problems.is_empty() {
        Ok(entries)
    } else {
        Err(problems)
    }
}

/// The line and name of every `KEY=…` line of a file that `parse` accepts whole (plan P4 Task 3;
/// fix round 1, R1-1). Any problem at all — a missing `=`, an invalid or duplicate name, a value
/// shape `parse` rejects — gives no names, and no text right of a `=` is kept: the value is only
/// validated, never built.
pub fn names(src: &str) -> Vec<(usize, String)> {
    let mut names = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (index, raw) in src.lines().enumerate() {
        let line = index + 1;
        let (name, value_start) = match head(raw, line) {
            Ok(None) => continue,
            Ok(Some(head)) => head,
            Err(_) => return Vec::new(),
        };
        if !seen.insert(name.to_string()) || !value_shape_ok(&raw[value_start..]) {
            return Vec::new();
        }
        names.push((line, name.to_string()));
    }
    names
}

/// `scan_names` reads at most this many bytes of a file.
pub const SCAN_LIMIT: usize = 1024 * 1024;

/// A comment's text is cut to this many characters before it becomes a purpose.
const PURPOSE_CHARS: usize = 120;

/// No line's prefix is examined past this many bytes: a name is at most 128 bytes, so a longer
/// prefix with no `=` is unparseable whatever follows.
const PREFIX_LIMIT: usize = 1024;

/// What [`scan_names`] found: the names of the `NAME=` lines and whether some line could not be
/// read. It never holds anything right of a `=`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameScan {
    /// `(line, name)`, each name once (its first line), in file order.
    pub names: Vec<(usize, String)>,
    /// A line whose prefix is not UTF-8, that has no `=` or whose name is invalid; or the file
    /// was cut at [`SCAN_LIMIT`].
    pub unparseable: bool,
    /// The file is larger than [`SCAN_LIMIT`]; only the whole lines before the cut were read.
    pub truncated: bool,
}

/// The names of a `.env`-shaped file, **names only** (plan P6 Task 1, P1-10, P2-2).
///
/// Per line: blank lines and `#` comments are skipped; an optional `export ` prefix; a name
/// `^[A-Za-z_][A-Za-z0-9_]{0,127}$`, optional spaces or tabs, then `=`. Only that prefix — the
/// bytes from the line's start up to and including its first `=` — is ever examined: the
/// scanner stops at the `=` (or at the first byte that cannot belong to a valid prefix), and the
/// bytes right of it are skipped unread. The prefix's grammar is ASCII, so a prefix that is not
/// UTF-8 is a prefix that does not match. Finding where a line ends compares bytes with `\n` and
/// nothing else; that search is the only thing that passes over a right-hand side.
///
/// Unlike [`names`] a malformed line does not hide the others: it sets `unparseable` and the
/// remaining lines still count.
pub fn scan_names(bytes: &[u8]) -> NameScan {
    scan_source(&bytes)
}

/// For each name of [`scan_names`], the comment line directly above its run of `NAME=` lines
/// (no blank line between), with `#` and spaces trimmed, control characters dropped and at most
/// 120 characters; `None` when there is none, or when the comment is not UTF-8. A header comment
/// separated from the names by a blank line belongs to no name. Only comment lines and the
/// prefixes `scan_names` examines are read.
pub fn names_with_comments(bytes: &[u8]) -> Vec<(String, Option<String>)> {
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    // The comment line just read, waiting for the line below it.
    let mut pending: Option<Option<String>> = None;
    // The purpose of the run of `NAME=` lines being read, while a run is open.
    let mut run: Option<Option<String>> = None;
    let mut seen = std::collections::BTreeSet::new();
    scan_lines(&bytes, |line| match line {
        Line::Blank | Line::Bad => {
            pending = None;
            run = None;
        }
        Line::Comment { from, to } => {
            pending = Some(comment_text(&bytes[from..to]));
            run = None;
        }
        Line::Name { name, .. } => {
            let purpose = match (run.take(), pending.take()) {
                (Some(open), _) => open,
                (None, Some(comment)) => comment,
                (None, None) => None,
            };
            run = Some(purpose.clone());
            if seen.insert(name.clone()) {
                out.push((name, purpose));
            }
        }
    });
    out
}

/// A comment line's text as a purpose: leading `#`s and blanks trimmed, trailing blanks too,
/// control characters dropped, at most [`PURPOSE_CHARS`] characters. `None` when the line is
/// not UTF-8, when nothing is left, when the text is itself a `NAME=` line (a commented-out
/// assignment may hold a value), or when it holds a credential-shaped token.
fn comment_text(raw: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw).ok()?;
    let text = text.trim_start_matches(|c: char| c == '#' || c.is_whitespace());
    // A commented-out assignment (`# API_KEY=sk-…`) may hold a value: it is no purpose.
    let bytes = text.as_bytes();
    if matches!(classify(&bytes, 0, bytes.len(), 1), Line::Name { .. }) {
        return None;
    }
    // Nor is a comment that holds a credential-shaped token (P6-L16, C-1), checked on the whole
    // comment before it is cut.
    if has_credential_token(text) {
        return None;
    }
    let text: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(PURPOSE_CHARS)
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Prefixes of well-known credentials: OpenAI-style keys, GitHub tokens, Slack tokens, AWS access
/// key ids, GitLab personal tokens.
const CREDENTIAL_PREFIXES: [&str; 6] = ["sk-", "ghp_", "gho_", "xox", "AKIA", "glpat-"];

/// A run of this many token characters is credential-shaped, whatever it says.
const CREDENTIAL_RUN: usize = 20;

/// Whether `text` holds a credential-shaped token (P6-L16, C-1): a run of at least 20 characters
/// from `[A-Za-z0-9+/=_-]`, or a run that starts with one of [`CREDENTIAL_PREFIXES`].
fn has_credential_token(text: &str) -> bool {
    let token_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-');
    text.split(|c: char| !token_char(c)).any(|run| {
        run.len() >= CREDENTIAL_RUN || CREDENTIAL_PREFIXES.iter().any(|p| run.starts_with(p))
    })
}

/// Where the scanner reads from. `byte` is the only way it looks at a byte's value; `line_end`
/// finds the next `\n` before `limit` without the scanner examining what lies before it. A test
/// wraps it to record every offset `byte` is asked for.
trait ScanSource {
    fn size(&self) -> usize;
    fn byte(&self, at: usize) -> u8;
    fn line_end(&self, from: usize, limit: usize) -> Option<usize>;
}

impl ScanSource for &[u8] {
    fn size(&self) -> usize {
        self.len()
    }

    fn byte(&self, at: usize) -> u8 {
        self[at]
    }

    fn line_end(&self, from: usize, limit: usize) -> Option<usize> {
        self[from..limit]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|offset| from + offset)
    }
}

/// One line as the scanner saw it.
enum Line {
    Blank,
    /// A comment: the bytes `from..to` hold it from its `#`; only `names_with_comments` reads
    /// them.
    Comment {
        from: usize,
        to: usize,
    },
    /// A `NAME=` line.
    Name {
        line: usize,
        name: String,
    },
    /// A line whose prefix does not match.
    Bad,
}

fn scan_source(source: &impl ScanSource) -> NameScan {
    let truncated = source.size() > SCAN_LIMIT;
    let mut scan = NameScan {
        names: Vec::new(),
        unparseable: truncated,
        truncated,
    };
    let mut seen = std::collections::BTreeSet::new();
    scan_lines(source, |line| match line {
        Line::Name { line, name } => {
            if seen.insert(name.clone()) {
                scan.names.push((line, name));
            }
        }
        Line::Bad => scan.unparseable = true,
        Line::Blank | Line::Comment { .. } => {}
    });
    scan
}

/// Calls `each` for every whole line within [`SCAN_LIMIT`]: when the file is longer, the line
/// the cut falls in is dropped, so a name is never completed by bytes that were not read.
fn scan_lines(source: &impl ScanSource, mut each: impl FnMut(Line)) {
    let truncated = source.size() > SCAN_LIMIT;
    let limit = source.size().min(SCAN_LIMIT);
    let mut start = 0;
    let mut number = 0;
    while start < limit {
        number += 1;
        let end = match source.line_end(start, limit) {
            Some(newline) => newline,
            // The cut fell inside this line: it was not read whole.
            None if truncated => break,
            None => limit,
        };
        each(classify(source, start, end, number));
        start = end + 1;
    }
}

/// The kind of the line `start..end` (without its `\n`), examining its prefix only.
fn classify(source: &impl ScanSource, start: usize, end: usize, number: usize) -> Line {
    let stop = end.min(start + PREFIX_LIMIT);
    let mut at = skip_blanks(source, start, stop);
    if at == end || (at + 1 == end && source.byte(at) == b'\r') {
        return Line::Blank;
    }
    if at == stop {
        return Line::Bad;
    }
    if source.byte(at) == b'#' {
        return Line::Comment { from: at, to: end };
    }
    // `export` followed by a blank is a prefix; `export=` is the name `export`.
    if at + 7 <= stop
        && (0..6).all(|offset| source.byte(at + offset) == b"export"[offset])
        && matches!(source.byte(at + 6), b' ' | b'\t')
    {
        at = skip_blanks(source, at + 7, stop);
    }
    let mut name = String::new();
    while at < stop {
        let byte = source.byte(at);
        if !(byte.is_ascii_alphanumeric() || byte == b'_') {
            break;
        }
        name.push(char::from(byte));
        at += 1;
    }
    if !crate::secrets::valid_env_name(&name) {
        return Line::Bad;
    }
    at = skip_blanks(source, at, stop);
    if at < stop && source.byte(at) == b'=' {
        Line::Name { line: number, name }
    } else {
        Line::Bad
    }
}

/// The offset after any spaces and tabs from `at`, at most `stop`.
fn skip_blanks(source: &impl ScanSource, mut at: usize, stop: usize) -> usize {
    while at < stop && matches!(source.byte(at), b' ' | b'\t') {
        at += 1;
    }
    at
}

/// A line's name and the byte offset of the text right of its `=`; `None` for a blank or
/// comment line. This is the one place the name rules live: `parse` and `names` both call it.
fn head(raw: &str, line: usize) -> Result<Option<(&str, usize)>, DotenvProblem> {
    let mut text = raw.trim_start();
    if text.is_empty() || text.starts_with('#') {
        return Ok(None);
    }
    if let Some(rest) = text.strip_prefix("export")
        && rest.starts_with(char::is_whitespace)
    {
        text = rest.trim_start();
    }
    // `text` is a suffix of `raw`, so this offset also indexes `raw`.
    let start = raw.len() - text.len();
    let Some(equals) = text.find('=') else {
        return Err(problem(line, "missing `=`"));
    };
    let name = text[..equals].trim();
    if !valid_secret_name(name) {
        return Err(problem(line, invalid_name_message(name)));
    }
    Ok(Some((name, start + equals + 1)))
}

fn parse_value(raw: &str) -> Result<String, &'static str> {
    // Decoded bytes never exceed the source, so one reservation means no reallocation can
    // leave an earlier plaintext buffer unerased.
    let mut value = Zeroizing::new(String::with_capacity(raw.trim_start().len()));
    scan_value(raw, |c| value.push(c))?;
    Ok(std::mem::take(&mut *value))
}

/// Whether a value's shape is one `parse` accepts, without decoding it: `names` validates every
/// value this way, so it never builds a `SecretValue` and never keeps value text (fix round 1,
/// R1-1).
fn value_shape_ok(raw: &str) -> bool {
    scan_value(raw, |_| {}).is_ok()
}

/// The value rules, shared by `parse`, which decodes into `push`, and `names`, which passes a
/// no-op sink and only learns whether the shape is valid.
fn scan_value(raw: &str, mut push: impl FnMut(char)) -> Result<(), &'static str> {
    let text = raw.trim_start();
    if let Some(rest) = text.strip_prefix('\'') {
        let Some(end) = rest.find('\'') else {
            return Err("unclosed quote");
        };
        check_trailing(&rest[end + 1..])?;
        for c in rest[..end].chars() {
            push(c);
        }
        return Ok(());
    }
    if let Some(rest) = text.strip_prefix('"') {
        let mut chars = rest.char_indices();
        while let Some((index, c)) = chars.next() {
            match c {
                '"' => {
                    check_trailing(&rest[index + 1..])?;
                    return Ok(());
                }
                '\\' => match chars.next() {
                    Some((_, 'n')) => push('\n'),
                    Some((_, 'r')) => push('\r'),
                    Some((_, 't')) => push('\t'),
                    Some((_, '"')) => push('"'),
                    Some((_, '\\')) => push('\\'),
                    Some(_) => return Err("invalid escape in a quoted value"),
                    None => return Err("unclosed quote"),
                },
                c => push(c),
            }
        }
        return Err("unclosed quote");
    }

    let mut end = text.len();
    for (index, c) in text.char_indices() {
        if c == '#' && (index == 0 || text[..index].ends_with([' ', '\t'])) {
            end = index;
            break;
        }
    }
    for c in text[..end].trim_end().chars() {
        push(c);
    }
    Ok(())
}

fn check_trailing(rest: &str) -> Result<(), &'static str> {
    let rest = rest.trim_start();
    if rest.is_empty() || rest.starts_with('#') {
        Ok(())
    } else {
        Err("unexpected text after the closing quote")
    }
}

fn invalid_name_message(name: &str) -> String {
    if is_safe_to_echo(name) {
        format!("invalid name {name}")
    } else {
        "an invalid name".into()
    }
}

/// The name may be echoed only from this conservative alphabet; anything else could hide a value.
fn is_safe_to_echo(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn problem(line: usize, message: impl Into<String>) -> DotenvProblem {
    DotenvProblem {
        line,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(entries: &[DotenvEntry]) -> Vec<(&str, &str)> {
        entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.value.expose()))
            .collect()
    }

    #[test]
    fn parses_quotes_export_and_comments() {
        let entries = parse(
            "# the pilot keys\n\
             \n\
             export JACKETT_URL=\"https://jackett.test\"\n\
             JACKETT_API_KEY='abc-def-123'\n\
             RT_INDEX_URL=https://rt.test # trailing comment\n\
             RT_INDEX_API_KEY = \"line1\\nline2\\t\\\"quoted\\\"\\\\done\"\n",
        )
        .unwrap();
        assert_eq!(
            values(&entries),
            vec![
                ("JACKETT_URL", "https://jackett.test"),
                ("JACKETT_API_KEY", "abc-def-123"),
                ("RT_INDEX_URL", "https://rt.test"),
                ("RT_INDEX_API_KEY", "line1\nline2\t\"quoted\"\\done"),
            ]
        );
        assert_eq!(
            entries.iter().map(|entry| entry.line).collect::<Vec<_>>(),
            [3, 4, 5, 6]
        );
    }

    #[test]
    fn problems_never_contain_values() {
        let problems = parse("bad-name=hunter2-x\nNO_EQUALS hunter2-y\nA=\"hunter2-z\n")
            .expect_err("expected problems");
        assert_eq!(problems.len(), 3, "{problems:?}");
        for problem in &problems {
            assert!(!problem.message.contains("hunter2"), "{problem:?}");
        }
        assert_eq!(problems[0].line, 1);
        assert_eq!(problems[0].message, "invalid name bad-name");
        assert_eq!(problems[1].message, "missing `=`");
        assert_eq!(problems[2].message, "unclosed quote");
    }

    #[test]
    fn duplicate_names_are_problems() {
        let problems = parse("A=one\nA=two\n").expect_err("expected problems");
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].line, 2);
        assert_eq!(problems[0].message, "duplicate name A");
    }

    #[test]
    fn an_unsafe_name_is_not_echoed() {
        let problems = parse("A B=hunter2-x\n").expect_err("expected problems");
        assert_eq!(problems[0].message, "an invalid name");
    }

    #[test]
    fn decode_errors_after_a_long_prefix_are_problems_without_the_value() {
        let prefix = "hunter2-".repeat(20);
        let unclosed = format!("A=\"{prefix}\n");
        let bad_escape = format!("A=\"{prefix}\\q\"\n");
        let trailing = format!("A='{prefix}'tail\n");
        for source in [unclosed, bad_escape, trailing] {
            let problems = parse(&source).expect_err("expected problems");
            for problem in &problems {
                assert!(!problem.message.contains("hunter2"), "{problem:?}");
            }
        }
    }

    #[test]
    fn a_long_quoted_value_decodes_completely() {
        let prefix = "hunter2-".repeat(20);
        let source = format!("A=\"{prefix} tail\"\n");
        let entries = parse(&source).unwrap();
        assert_eq!(entries[0].value.expose(), format!("{prefix} tail"));
    }

    #[test]
    fn bad_escapes_and_trailing_text_are_problems() {
        let problems = parse("A=\"\\q\"\nB='x'y\n").expect_err("expected problems");
        assert_eq!(problems[0].message, "invalid escape in a quoted value");
        assert_eq!(
            problems[1].message,
            "unexpected text after the closing quote"
        );
    }

    #[test]
    fn names_give_nothing_for_a_file_with_any_problem() {
        for source in [
            "GOOD=ok\nBAD=\"unterminated\n",
            "GOOD=ok\nBAD=\"hunter2\\q\"\n",
            "GOOD=ok\nBAD='hunter2'tail\n",
            "A=one\nA=two\n",
            "GOOD=ok\nBAD-NAME=hunter2\n",
            "GOOD=ok\nNO_EQUALS\n",
        ] {
            assert!(
                names(source).is_empty(),
                "{source:?} gave {:?}",
                names(source)
            );
        }
        // A file with no problem keeps its names, and no value.
        assert_eq!(
            names("GOOD=ok\n# c\n\nOTHER=\"x\"\nexport THIRD='y'\n"),
            vec![
                (1, "GOOD".to_owned()),
                (4, "OTHER".to_owned()),
                (5, "THIRD".to_owned()),
            ]
        );
    }

    // -----------------------------------------------------------------------------------------
    // `scan_names` (plan P6 Task 1). No test asserts or snapshots a right-hand side.

    fn scanned(bytes: &[u8]) -> Vec<String> {
        scan_names(bytes)
            .names
            .into_iter()
            .map(|(_, n)| n)
            .collect()
    }

    #[test]
    fn scan_names_keeps_the_names_of_a_file_with_a_malformed_line() {
        let scan = scan_names(b"API_KEY=x\nthis line has no equals\nOTHER = y\n");
        assert_eq!(
            scan.names,
            vec![(1, "API_KEY".to_owned()), (3, "OTHER".to_owned())]
        );
        assert!(scan.unparseable);
        assert!(!scan.truncated);
        for bad in [&b"BAD-NAME=x\n"[..], b"1ABC=x\n", b"=x\n", b"export =x\n"] {
            let scan = scan_names(bad);
            assert!(scan.names.is_empty(), "{bad:?}");
            assert!(scan.unparseable, "{bad:?}");
        }
        // Comments, blank lines, CRLF, `export` and spaces are not problems.
        let scan = scan_names(b"# c\r\n\r\n  \t\nexport  A=1\r\n\tB\t=2\nexport=3\n#x=y\n");
        assert_eq!(
            scanned(b"# c\r\n\r\n  \t\nexport  A=1\r\n\tB\t=2\nexport=3\n"),
            ["A", "B", "export"]
        );
        assert!(!scan.unparseable);
        // Lower-case variable names are names; a 129-character one is not.
        assert_eq!(scanned(b"lower_case=1\n_X=2\n"), ["lower_case", "_X"]);
        let long = format!("{}=1\n", "A".repeat(129));
        assert!(scan_names(long.as_bytes()).unparseable);
        assert!(scan_names(long.as_bytes()).names.is_empty());
    }

    #[test]
    fn scan_names_reports_a_duplicate_once() {
        let scan = scan_names(b"A=1\nB=2\nA=3\n");
        assert_eq!(scan.names, vec![(1, "A".to_owned()), (2, "B".to_owned())]);
        assert!(!scan.unparseable);
    }

    #[test]
    fn scan_names_cuts_a_large_file_at_a_whole_line() {
        // Lines of growing length, so the cut falls inside one; `ends[i]` is where line `i` ends.
        let mut big = Vec::new();
        let mut ends = Vec::new();
        let mut index = 0;
        while big.len() <= SCAN_LIMIT + 100 {
            big.extend_from_slice(format!("KEY_{index}=0123456789\n").as_bytes());
            ends.push(big.len());
            index += 1;
        }
        let scan = scan_names(&big);
        assert!(scan.truncated);
        assert!(scan.unparseable);
        // Exactly the lines that end before the cut give their names, in order.
        let whole = ends.iter().filter(|end| **end <= SCAN_LIMIT).count();
        assert!(whole < ends.len());
        assert_eq!(scan.names.len(), whole);
        assert_eq!(
            scan.names.last().unwrap(),
            &(whole, format!("KEY_{}", whole - 1))
        );
        // At the limit exactly, nothing is cut.
        assert!(!scan_names(&big[..SCAN_LIMIT]).truncated);
    }

    #[test]
    fn scan_names_invalid_utf8_in_the_prefix_is_unparseable() {
        // Inside the name, and between the name and `=`.
        let scan = scan_names(b"GOOD=1\nAP\xffI=2\nKEY \xfe=3\nLAST=4\n");
        assert_eq!(
            scanned(b"GOOD=1\nAP\xffI=2\nKEY \xfe=3\nLAST=4\n"),
            ["GOOD", "LAST"]
        );
        assert!(scan.unparseable);
        // Before an `export`.
        let scan = scan_names(b"\xc3export A=1\nB=2\n");
        assert_eq!(scan.names, vec![(2, "B".to_owned())]);
        assert!(scan.unparseable);
    }

    #[test]
    fn scan_names_invalid_utf8_right_of_the_equals_changes_nothing() {
        let scan = scan_names(b"API_KEY=\xff\xfe\n");
        assert_eq!(scan.names, vec![(1, "API_KEY".to_owned())]);
        assert!(!scan.unparseable);
        assert!(!scan.truncated);
        // A quote that never closes, a bad escape: the right-hand side is not validated either.
        let scan = scan_names(b"A=\"never closed\nB='x'tail\nC=\"\\q\"\n");
        assert_eq!(
            scanned(b"A=\"never closed\nB='x'tail\nC=\"\\q\"\n"),
            ["A", "B", "C"]
        );
        assert!(!scan.unparseable);
    }

    /// Records every offset the scanner asks for, so the test can prove it never looked right
    /// of a line's first `=` (P2-2).
    struct Recording<'a> {
        bytes: &'a [u8],
        seen: std::cell::RefCell<Vec<usize>>,
    }

    impl ScanSource for Recording<'_> {
        fn size(&self) -> usize {
            self.bytes.len()
        }

        fn byte(&self, at: usize) -> u8 {
            self.seen.borrow_mut().push(at);
            self.bytes[at]
        }

        fn line_end(&self, from: usize, limit: usize) -> Option<usize> {
            (&self.bytes).line_end(from, limit)
        }
    }

    /// The fixture of the right-hand-side tests: names, odd prefixes, and right-hand sides that
    /// hold `=`, `#`, `export`, names, invalid UTF-8 and quotes.
    fn rhs_fixture(rhs: &[&[u8]]) -> Vec<u8> {
        let prefixes: [&[u8]; 8] = [
            b"API_KEY=",
            b"  export TOKEN =",
            b"\tSPACED\t=",
            b"lower=",
            b"BAD-NAME=",
            b"export=",
            b"DUP=",
            b"DUP=",
        ];
        let mut out = b"# header\n\n".to_vec();
        for (prefix, rhs) in prefixes.iter().zip(rhs.iter().cycle()) {
            out.extend_from_slice(prefix);
            out.extend_from_slice(rhs);
            out.push(b'\n');
        }
        out.extend_from_slice(b"no equals at all\n");
        out
    }

    #[test]
    fn scan_names_never_reads_right_of_the_first_equals() {
        let bytes = rhs_fixture(&[
            b"OTHER=1 # NAME=2",
            b"\xff\xfe=\x00",
            b"\"x=y\"",
            b"export Z=",
        ]);
        let source = Recording {
            bytes: &bytes,
            seen: Default::default(),
        };
        let scan = scan_source(&source);
        let seen = source.seen.into_inner();
        assert!(!seen.is_empty());
        // The first `=` of each line, by line.
        let mut start = 0;
        for line in bytes.split(|byte| *byte == b'\n') {
            let end = start + line.len();
            if let Some(equals) = line.iter().position(|byte| *byte == b'=') {
                let rhs = start + equals + 1..end;
                let inside: Vec<&usize> = seen.iter().filter(|at| rhs.contains(at)).collect();
                assert!(
                    inside.is_empty(),
                    "read {inside:?} right of the `=` at {}",
                    start + equals
                );
            }
            start = end + 1;
        }
        // Other bytes of other lengths right of every `=` give the same scan.
        for other in [
            &[&b""[..]][..],
            &[b"x"],
            &[
                b"a much longer right-hand side with = signs = and # hashes",
                b"\x80",
            ],
            &[b"\xc3\x28", b"'unterminated", b"export NOT_A_NAME=1"],
        ] {
            assert_eq!(scan_names(&rhs_fixture(other)), scan, "{other:?}");
        }
        assert_eq!(
            scan.names
                .iter()
                .map(|(_, n)| n.as_str())
                .collect::<Vec<_>>(),
            ["API_KEY", "TOKEN", "SPACED", "lower", "export", "DUP"]
        );
        assert!(scan.unparseable);
    }

    /// C-1: a comment holding a credential-shaped token gives no purpose; ordinary prose does.
    #[test]
    fn a_comment_with_a_credential_shaped_token_is_no_purpose() {
        let purpose = |comment: &str| {
            let source = format!("# {comment}\nKEY=\n");
            names_with_comments(source.as_bytes()).remove(0).1
        };
        for bad in [
            "Jackett API key: sample-credential-shaped-token (the test's own text)",
            "the key looks like abcdefghijABCDEFGHIJ (twenty characters)",
            "base64 dGhpcyBpcyBhIHRlc3QgdG9rZW4=",
            "use sk-x here",
            "a ghp_ token",
            "a gho_x token",
            "the xoxb-1 bot",
            "id AKIAX",
            "glpat-x",
        ] {
            assert_eq!(purpose(bad), None, "{bad}");
        }
        for good in [
            "The developer's Jackett: integration and end-to-end tests (`:desktopApp:e2eTest`).",
            "The private RuTracker index (`tools/rt-index`, Torznab): the UI end-to-end test and \
             the app preset.",
            "nineteen characters: abcdefghijABCDEFGHI",
            "ask (sk) the person",
        ] {
            assert_eq!(purpose(good).as_deref(), Some(good), "{good}");
        }
    }

    #[test]
    fn names_with_comments_takes_the_comment_above_each_run() {
        // A KMP project's template, with markers for values.
        let template = b"# Template of `.env.local`: copy it to the main checkout's root.\n\
            # Never commit or print the keys.\n\
            \n\
            # The developer's Jackett: integration and end-to-end tests (`:desktopApp:e2eTest`).\n\
            JACKETT_URL=\n\
            JACKETT_API_KEY=\n\
            \n\
            # The private RuTracker index (`tools/rt-index`, Torznab): the UI end-to-end test and the app preset.\n\
            RT_INDEX_URL=\n\
            RT_INDEX_API_KEY=\n";
        let jackett = "The developer's Jackett: integration and end-to-end tests \
                       (`:desktopApp:e2eTest`).";
        let rt = "The private RuTracker index (`tools/rt-index`, Torznab): the UI end-to-end \
                  test and the app preset.";
        assert_eq!(
            names_with_comments(template),
            vec![
                ("JACKETT_URL".to_owned(), Some(jackett.to_owned())),
                ("JACKETT_API_KEY".to_owned(), Some(jackett.to_owned())),
                ("RT_INDEX_URL".to_owned(), Some(rt.to_owned())),
                ("RT_INDEX_API_KEY".to_owned(), Some(rt.to_owned())),
            ]
        );
        // A header separated by a blank line belongs to no name; the last of stacked comments
        // is the one above; a bad line ends a run; trimming, the 120-character cut, control
        // characters, non-UTF-8 comments and commented-out assignments.
        // Prose, so the 120-character cut is tested (a 120-character run would be a token).
        let long = "word ".repeat(40);
        let source = format!(
            "# header\n\nA=\n# first\n## \t second \t\nB=\nC=\nbad line\nD=\n# {long}\nE=\n\
             #\nF=\n# API_KEY=sk-not-a-purpose\nG=\n#   export TOKEN=x\nH=\n"
        );
        let mut bytes = source.into_bytes();
        bytes.extend_from_slice(b"# caf\xff\nI=\n# a\x07b\nJ=\n");
        let got = names_with_comments(&bytes);
        let want: Vec<(String, Option<String>)> = vec![
            ("A".into(), None),
            ("B".into(), Some("second".into())),
            ("C".into(), Some("second".into())),
            ("D".into(), None),
            ("E".into(), Some("word ".repeat(24).trim_end().to_owned())),
            ("F".into(), None),
            ("G".into(), None),
            ("H".into(), None),
            ("I".into(), None),
            ("J".into(), Some("ab".into())),
        ];
        assert_eq!(got, want);
    }
}
