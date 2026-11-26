//! The source test of P6 Task 2: no CLI-owned print site is left outside the one writer.
//!
//! The move put every `println!`, `print!`, `eprintln!`, `eprint!`, `io::stdout()` and
//! `io::stderr()` of the crate into `src/cli/output.rs`'s fallible writer, so a closed pipe can
//! no longer panic. This test scans `src/**/*.rs` with a small Rust lexer — comments, strings,
//! raw strings and char literals are not code — and skips every item that carries `#[cfg(test)]`
//! (libtest captures the print macros; test code does not move). A new site fails here until it
//! goes through the writer or joins the allow-list below with its reason.

use std::path::{Path, PathBuf};

/// The writer itself: the one file where the print macros and `io::std{out,err}` belong.
const WRITER: &str = "src/cli/output.rs";

/// A site that may stay outside the writer, and why (the plan's "what does not move").
///
/// The entry is the **whole probe expression**, not a token: anywhere else in the file the same
/// token stays a finding (a write added to `tty.rs` does not slip through).
struct Allowed {
    path: &'static str,
    expression: &'static str,
    reason: &'static str,
}

/// The allow-list.
///
/// The plan's other three exemptions need no entry, because they hold no print site at all:
///
/// - the masking pumps of `hostler run` (`cli/secret_run.rs`, `cli/spawn/**`) pass a command's
///   bytes through their own `StdStream` writer, which tolerates a failed write
///   (`failed_write_ends_the_pump_at_once` records it); they never use a print macro;
/// - the prompts of `cli/tty.rs` write to the terminal device (`/dev/tty`, the Windows console),
///   never to a pipe — its one remaining `io::stderr()` call is the `is_terminal()` probe below;
/// - `#[cfg(test)]` code is skipped by the scan (libtest captures those lines).
const ALLOWED: &[Allowed] = &[Allowed {
    path: "src/cli/tty.rs",
    expression: "std::io::stderr().is_terminal()",
    reason: "`std::io::stderr().is_terminal()` decides whether a person prompt may use a \
             terminal; it writes nothing, so a closed pipe cannot matter",
}];

/// The tokens the writer owns: each is matched with Rust's own token rules, so `println !(…)`
/// is the same site as `println!(…)`, and `println!` inside `myeprintln!` is not one.
const SITES: &[&str] = &[
    "eprintln!",
    "println!",
    "eprint!",
    "print!",
    "io::stdout()",
    "io::stderr()",
];

#[test]
fn no_print_site_is_left_outside_the_writer() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect(&root, &mut files);
    files.sort();
    assert!(
        files.len() > 40,
        "only {} files scanned under {}",
        files.len(),
        root.display()
    );

    let mut findings = Vec::new();
    let mut allowed_hits = vec![0usize; ALLOWED.len()];
    for path in &files {
        let rel = relative(path);
        let source = std::fs::read_to_string(path).expect("a source file is UTF-8");
        let found = scan(&rel, &source, &mut allowed_hits);
        findings.extend(
            found
                .into_iter()
                .map(|f| format!("{}: {}: {}", rel, f.line, f.site)),
        );
    }

    // A stale entry (its expression is gone) would silently broaden the exemption; say so.
    for (entry, hits) in ALLOWED.iter().zip(&allowed_hits) {
        assert!(
            !entry.reason.trim().is_empty(),
            "{} has no reason",
            entry.expression
        );
        assert!(
            *hits > 0,
            "the allow-list entry {} `{}` ({}) matched nothing any more; remove it",
            entry.path,
            entry.expression,
            entry.reason
        );
    }

    assert!(
        findings.is_empty(),
        "print sites outside {} (move them to outln!/out!/errln!/err! or out_json):\n{}",
        WRITER,
        findings.join("\n")
    );
}

/// The self-test of the scan: a `println!` added to a CLI file is seen, test code is not, and
/// the allow-list exempts the `is_terminal()` probe alone (T2-3).
#[test]
fn the_scan_sees_a_new_println_and_skips_test_code() {
    let cli = "pub fn run() {\n    println!(\"hello\");\n}\n";
    assert_eq!(
        sites("src/cli/example.rs", cli),
        vec![Finding {
            line: 2,
            site: "println!",
        }]
    );

    // Rust's token rules: a space before `!` is the same macro, a wider gap too.
    for spaced in [
        "fn f() { println !(\"x\"); }",
        "fn f() { println\n        !(\"x\"); }",
        "fn f() { eprintln ! (\"x\"); }",
    ] {
        assert_eq!(sites("src/cli/example.rs", spaced).len(), 1, "{spaced}");
    }
    // `io::stdout()` is spelled as code, so spaces around its punctuation do not hide it.
    assert_eq!(
        sites("src/cli/example.rs", "fn f() { std::io :: stdout () }"),
        vec![Finding {
            line: 1,
            site: "io::stdout()",
        }]
    );

    let in_tests = "pub fn run() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        \
                    println!(\"captured\");\n    }\n}\n";
    assert!(sites("src/cli/example.rs", in_tests).is_empty());

    let in_a_test_fn = "#[cfg(test)]\n#[test]\nfn t() {\n    eprintln!(\"x\");\n}\n";
    assert!(sites("src/cli/example.rs", in_a_test_fn).is_empty());

    // A comment, a string, a raw string and a char literal are not sites.
    let quiet = "// println!(\"no\")\n/* eprintln!(\"no\") */\nfn f() {\n    let a = \"println!\";\n    \
                 let b = r#\"print!(\"no\")\"#;\n    let c = '}';\n    let _ = (a, b, c);\n}\n";
    assert!(sites("src/cli/example.rs", quiet).is_empty());

    // The writer itself is exempt.
    assert!(sites(WRITER, "fn f() { println!(\"the writer\"); }").is_empty());

    // The allow-list exempts the exact `is_terminal()` probe in `tty.rs` ...
    assert!(
        sites(
            "src/cli/tty.rs",
            "fn f() { std::io::stderr().is_terminal() }"
        )
        .is_empty()
    );
    // ... and nothing else in that file: another `io::stderr()` there is a finding, whether it
    // writes, asks something else, or is only spelled with spaces.
    for other in [
        "fn f() { std::io::stderr().write_all(b\"x\").unwrap(); }",
        "fn f() { std::io::stderr().flush().unwrap(); }",
        "fn f() { let e = std::io::stderr(); e.is_terminal() }",
        "fn f() { std :: io :: stderr () }",
    ] {
        assert_eq!(
            sites("src/cli/tty.rs", other),
            vec![Finding {
                line: 1,
                site: "io::stderr()",
            }],
            "{other}"
        );
    }
    // ... and the same probe in another CLI file is a finding too.
    assert_eq!(
        sites(
            "src/cli/other.rs",
            "fn f() { std::io::stderr().is_terminal() }"
        ),
        vec![Finding {
            line: 1,
            site: "io::stderr()",
        }]
    );
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Finding {
    line: usize,
    site: &'static str,
}

/// Every print site of `source` outside `#[cfg(test)]` items, `WRITER` and the allow-list.
fn sites(path: &str, source: &str) -> Vec<Finding> {
    scan(path, source, &mut vec![0; ALLOWED.len()])
}

/// The scan's findings, and the allow-list entries it met (counted into `allowed_hits`, so a
/// stale entry cannot go unnoticed).
///
/// A site is a token matched with Rust's own rules: `spells` compares token by token, skipping
/// the whitespace Rust allows, so `println !(…)` is the same site as `println!(…)`. An
/// allow-list entry is the whole expression it exempts, so the exemption covers exactly those
/// bytes of that file and nothing else.
fn scan(path: &str, source: &str, allowed_hits: &mut [usize]) -> Vec<Finding> {
    let masked = mask(source);
    let tests = test_regions(&masked);
    let mut found = Vec::new();

    // The exempt byte ranges of this file: each occurrence of an allowed expression.
    let mut exempt: Vec<(usize, usize, usize)> = Vec::new();
    for (index, entry) in ALLOWED.iter().enumerate() {
        if entry.path != path {
            continue;
        }
        for (start, end) in occurrences(&masked, entry.expression) {
            exempt.push((start, end, index));
        }
    }

    for site in SITES {
        for (start, end) in occurrences(&masked, site) {
            if tests.iter().any(|(a, b)| *a <= start && start < *b) {
                continue;
            }
            if not_a_site(&masked, start, end, site) {
                continue;
            }
            if let Some((_, _, index)) = exempt.iter().find(|(a, b, _)| *a <= start && start < *b) {
                allowed_hits[*index] += 1;
                continue;
            }
            if path == WRITER {
                continue;
            }
            found.push(Finding {
                line: 1 + masked[..start].iter().filter(|b| **b == b'\n').count(),
                site,
            });
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Whether a match is not a site at all: the tail of a longer identifier, or a macro's `!` that
/// no invocation (`(`, `[` or `{`) follows. `end` is the match's end (past a spaced `!`).
fn not_a_site(masked: &[u8], start: usize, end: usize, site: &str) -> bool {
    let ident = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    if start > 0 && ident(&masked[start - 1]) {
        return true;
    }
    if !site.ends_with('!') {
        return false;
    }
    let mut i = end;
    while i < masked.len() && masked[i].is_ascii_whitespace() {
        i += 1;
    }
    !matches!(masked.get(i), Some(b'(') | Some(b'[') | Some(b'{'))
}

/// Whether `masked[at..]` spells `text` when the whitespace Rust allows between its characters
/// is skipped. `None` when it does not; the end offset when it does.
fn spells(masked: &[u8], at: usize, text: &str) -> Option<usize> {
    let mut i = at;
    for want in text.bytes() {
        while i < masked.len() && masked[i].is_ascii_whitespace() {
            i += 1;
        }
        if masked.get(i) != Some(&want) {
            return None;
        }
        i += 1;
    }
    Some(i)
}

/// Every occurrence of `text` (token-aware, see `spells`) in `masked`.
fn occurrences(masked: &[u8], text: &str) -> Vec<(usize, usize)> {
    let first = text.as_bytes().first().copied().unwrap_or(0);
    let mut hits = Vec::new();
    for (start, byte) in masked.iter().enumerate() {
        if *byte != first {
            continue;
        }
        if let Some(end) = spells(masked, start, text) {
            hits.push((start, end));
        }
    }
    hits
}

/// The source with every comment, string, raw string and char literal blanked to spaces (byte
/// for byte, so offsets and line numbers stay). Lifetimes (`'a`) are code and stay.
fn mask(source: &str) -> Vec<u8> {
    let s = source.as_bytes();
    let n = s.len();
    let mut out = s.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in out.iter_mut().take(to).skip(from) {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut i = 0;
    while i < n {
        match s[i] {
            b'/' if i + 1 < n && s[i + 1] == b'/' => {
                let end = s[i..].iter().position(|b| *b == b'\n').map_or(n, |p| i + p);
                blank(&mut out, i, end);
                i = end;
            }
            b'/' if i + 1 < n && s[i + 1] == b'*' => {
                let mut depth = 1;
                let mut j = i + 2;
                while j < n && depth > 0 {
                    if s[j..].starts_with(b"/*") {
                        depth += 1;
                        j += 2;
                    } else if s[j..].starts_with(b"*/") {
                        depth -= 1;
                        j += 2;
                    } else {
                        j += 1;
                    }
                }
                blank(&mut out, i, j);
                i = j;
            }
            b'"' => {
                let mut j = i + 1;
                while j < n {
                    if s[j] == b'\\' {
                        j += 2;
                    } else if s[j] == b'"' {
                        j += 1;
                        break;
                    } else {
                        j += 1;
                    }
                }
                blank(&mut out, i, j.min(n));
                i = j.min(n);
            }
            // A raw string: `r"…"`, `r#"…"#`, `r##"…"##`.
            b'r' if i + 1 < n && (s[i + 1] == b'"' || s[i + 1] == b'#') => {
                let mut j = i + 1;
                let mut hashes = 0;
                while j < n && s[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < n && s[j] == b'"' {
                    let mut close = vec![b'"'];
                    close.extend(std::iter::repeat_n(b'#', hashes));
                    let end = find(&s[j + 1..], &close)
                        .map(|p| j + 1 + p + close.len())
                        .unwrap_or(n);
                    blank(&mut out, i, end);
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'\'' => {
                // A char literal closes within a few bytes; anything else is a lifetime.
                if i + 1 < n && s[i + 1] == b'\\' {
                    let end = s[i + 2..]
                        .iter()
                        .position(|b| *b == b'\'')
                        .map_or(n, |p| i + 2 + p + 1);
                    blank(&mut out, i, end);
                    i = end;
                } else if i + 2 < n && s[i + 2] == b'\'' {
                    blank(&mut out, i, i + 3);
                    i += 3;
                } else if i + 3 < n && s[i + 1].is_ascii_alphanumeric() && s[i + 3] == b'\'' {
                    // A multi-byte char literal, e.g. 'é': the closing quote is further right.
                    let end = s[i + 1..]
                        .iter()
                        .position(|b| *b == b'\'')
                        .map_or(n, |p| i + 1 + p + 1);
                    blank(&mut out, i, end);
                    i = end;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    out
}

/// The byte ranges of items carrying `#[cfg(test)]`.
fn test_regions(masked: &[u8]) -> Vec<(usize, usize)> {
    let mut regions = Vec::new();
    let mut from = 0;
    while let Some(at) = find(&masked[from..], b"#[") {
        let start = from + at;
        let Some(close) = masked[start..].iter().position(|b| *b == b']') else {
            break;
        };
        let attribute = &masked[start + 2..start + close];
        let compact: Vec<u8> = attribute
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        from = start + close + 1;
        if compact != b"cfg(test)" {
            continue;
        }
        // The item: the first `{` opens its block, a `;` or `,` ends it (a field, a `use`).
        let mut j = from;
        while j < masked.len() {
            match masked[j] {
                b'{' => {
                    let mut depth = 0usize;
                    let mut k = j;
                    while k < masked.len() {
                        match masked[k] {
                            b'{' => depth += 1,
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    regions.push((start, k + 1));
                                    k = masked.len();
                                }
                            }
                            _ => {}
                        }
                        k += 1;
                    }
                    break;
                }
                b';' | b',' => {
                    regions.push((start, j + 1));
                    break;
                }
                _ => j += 1,
            }
        }
        from = from.max(j + 1);
    }
    regions
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).expect("a readable source directory");
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn relative(path: &Path) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
