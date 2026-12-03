//! Line search over a tree of files: what a script's `grep_tree` and a
//! page's `grep:` loader both run. Each line of each file is matched on its
//! own; a hit carries the line trimmed and cut, and the pattern's named
//! captures whole.

use regex::Regex;

/// Characters of a hit's line kept in [`Hit::text`].
pub const LINE_CHARS: usize = 300;

/// The most hits one search returns.
pub const MAX_HITS: usize = 1000;

/// One matching line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    /// 1-indexed.
    pub line: usize,
    /// The line trimmed, cut at [`LINE_CHARS`] characters.
    pub text: String,
    /// The pattern's named groups, in the pattern's order, each the
    /// group's text on that line (`None` when the group took no part).
    pub captures: Vec<(String, Option<String>)>,
}

/// What a search found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hits {
    pub hits: Vec<Hit>,
    /// More lines matched than were returned.
    pub truncated: bool,
}

/// A search fed one file at a time, in path order: it says when it has all
/// it will return, so a caller reading the files stops reading.
pub struct Searcher<'r> {
    re: &'r Regex,
    names: Vec<&'r str>,
    max: usize,
    found: Hits,
}

impl<'r> Searcher<'r> {
    /// A search for `re` keeping at most `max` hits (clamped to
    /// 1..=[`MAX_HITS`]).
    pub fn new(re: &'r Regex, max: usize) -> Self {
        Self {
            re,
            names: re.capture_names().flatten().collect(),
            max: max.clamp(1, MAX_HITS),
            found: Hits::default(),
        }
    }

    /// Search one file. `true` once a further hit proved there are more than
    /// `max`: the rest of the files need not be read.
    pub fn file(&mut self, path: &str, text: &str) -> bool {
        for (i, line) in text.lines().enumerate() {
            // Most lines don't match: test before paying for the groups.
            if !self.re.is_match(line) {
                continue;
            }
            if self.found.hits.len() == self.max {
                self.found.truncated = true;
                return true;
            }
            let Some(caps) = self.re.captures(line) else {
                continue;
            };
            self.found.hits.push(Hit {
                path: path.to_string(),
                line: i + 1,
                text: line.trim().chars().take(LINE_CHARS).collect(),
                captures: self
                    .names
                    .iter()
                    .map(|n| (n.to_string(), caps.name(n).map(|m| m.as_str().to_string())))
                    .collect(),
            });
        }
        false
    }

    pub fn finish(self) -> Hits {
        self.found
    }
}

/// Search `files` (path, text) for `re`, in path then line order, keeping at
/// most `max` hits (clamped to 1..=[`MAX_HITS`]).
pub fn grep_lines<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
    re: &Regex,
    max: usize,
) -> Hits {
    let mut files: Vec<(&str, &str)> = files.into_iter().collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    let mut search = Searcher::new(re, max);
    for (path, text) in files {
        if search.file(path, text) {
            break;
        }
    }
    search.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<(&'static str, &'static str)> {
        vec![
            ("src/b.rs", "fn beta() {}\n  pub fn gamma(x: u8) {}\n"),
            ("src/a.rs", "// none\npub fn alpha() {}\n"),
        ]
    }

    #[test]
    fn hits_come_in_path_then_line_order_with_their_captures() {
        let re = Regex::new(r"fn (?<name>\w+)\((?<arg>\w+)?").unwrap();
        let found = grep_lines(files(), &re, 100);
        assert!(!found.truncated);
        let lines: Vec<(&str, usize, &str)> = found
            .hits
            .iter()
            .map(|h| (h.path.as_str(), h.line, h.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            vec![
                ("src/a.rs", 2, "pub fn alpha() {}"),
                ("src/b.rs", 1, "fn beta() {}"),
                ("src/b.rs", 2, "pub fn gamma(x: u8) {}"),
            ]
        );
        assert_eq!(
            found.hits[2].captures,
            vec![
                ("name".to_string(), Some("gamma".to_string())),
                ("arg".to_string(), Some("x".to_string())),
            ]
        );
        assert_eq!(found.hits[0].captures[1], ("arg".to_string(), None));
    }

    /// Fed file by file, the search says when to stop reading.
    #[test]
    fn a_searcher_says_when_the_rest_of_the_files_need_not_be_read() {
        let re = Regex::new(r"fn \w+").unwrap();
        let mut search = Searcher::new(&re, 1);
        assert!(!search.file("a.rs", "fn one() {}\n"));
        assert!(
            search.file("b.rs", "fn two() {}\n"),
            "a second hit: more than max"
        );
        let found = search.finish();
        assert!(found.truncated);
        assert_eq!(found.hits.len(), 1);
        // A file with no more than max hits is not "done".
        let mut search = Searcher::new(&re, 2);
        assert!(!search.file("a.rs", "fn one() {}\nfn two() {}\n"));
        assert!(!search.finish().truncated);
    }

    #[test]
    fn past_max_the_search_stops_and_says_so() {
        let re = Regex::new(r"fn").unwrap();
        let found = grep_lines(files(), &re, 2);
        assert_eq!(found.hits.len(), 2);
        assert!(found.truncated);
        let exact = grep_lines(files(), &re, 3);
        assert_eq!(exact.hits.len(), 3);
        assert!(!exact.truncated, "exactly max hits is not truncated");
    }

    #[test]
    fn max_is_clamped_and_a_long_line_is_cut_but_its_capture_is_not() {
        let long = format!("key = \"{}\"", "x".repeat(400));
        let re = Regex::new(r#"key = "(?<v>x+)""#).unwrap();
        let found = grep_lines([("c.toml", long.as_str())], &re, 0);
        assert_eq!(found.hits.len(), 1, "max 0 is at least one");
        assert_eq!(found.hits[0].text.chars().count(), LINE_CHARS);
        assert_eq!(
            found.hits[0].captures[0].1.as_deref().map(str::len),
            Some(400)
        );
    }
}
