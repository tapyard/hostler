//! Bounded diagnostics (HR-9): a refusal names its problems, but never more than a budget of
//! bytes, and every label that quotes caller input is cut short. The sizes are checked before
//! any diagnostic is built, so an oversized request costs no more than its own bytes.

/// The default budget of one refusal's problems, far below a reply (8 MiB).
pub const DIAGNOSTIC_BUDGET: usize = 64 * 1024;

/// The longest caller text a label quotes, in characters.
pub const LABEL_CHARS: usize = 80;

/// `text`, cut to `LABEL_CHARS` characters with a trailing `…` when longer.
pub fn short(text: &str) -> String {
    match text.char_indices().nth(LABEL_CHARS) {
        None => text.to_string(),
        Some((at, _)) => format!("{}…", &text[..at]),
    }
}

/// Problems kept up to a byte budget; the rest are counted and reported as one line.
#[derive(Debug)]
pub struct Problems {
    kept: Vec<String>,
    bytes: usize,
    budget: usize,
    omitted: usize,
}

impl Problems {
    pub fn new(budget: usize) -> Problems {
        Problems {
            kept: Vec::new(),
            bytes: 0,
            budget,
            omitted: 0,
        }
    }

    pub fn push(&mut self, problem: String) {
        if self.omitted == 0 && self.bytes + problem.len() <= self.budget {
            self.bytes += problem.len();
            self.kept.push(problem);
        } else {
            self.omitted += 1;
        }
    }

    /// How many problems were found, kept or not.
    pub fn len(&self) -> usize {
        self.kept.len() + self.omitted
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The kept problems, then `N more problems omitted` when any were.
    pub fn into_vec(self) -> Vec<String> {
        let mut out = self.kept;
        if self.omitted > 0 {
            out.push(format!("{} more problems omitted", self.omitted));
        }
        out
    }
}

impl Extend<String> for Problems {
    fn extend<I: IntoIterator<Item = String>>(&mut self, items: I) {
        for item in items {
            self.push(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_keeps_whole_problems_and_counts_the_rest() {
        let mut problems = Problems::new(10);
        problems.extend(["12345".to_string(), "6789".into(), "abc".into(), "d".into()]);
        assert_eq!(problems.len(), 4);
        // Once one is omitted, the rest are too: the kept list stays in order.
        assert_eq!(
            problems.into_vec(),
            ["12345", "6789", "2 more problems omitted"]
        );
        assert!(Problems::new(0).is_empty());
    }

    #[test]
    fn labels_are_cut_on_a_character_boundary() {
        assert_eq!(short("abc"), "abc");
        let long = "é".repeat(200);
        let cut = short(&long);
        assert_eq!(cut.chars().count(), LABEL_CHARS + 1);
        assert!(cut.ends_with('…'));
    }
}
