//! Search over a tree of files: what a script's `grep_tree` and a page's
//! `grep:` loader both run. Each line of each file is matched on its own,
//! or, in a multiline search, the whole file at once; a hit carries the
//! lines it spans, trimmed and cut, and the pattern's named captures whole.

use regex::Regex;

/// Characters of a hit's line kept in [`Hit::text`].
pub const LINE_CHARS: usize = 300;

/// The most hits one search returns.
pub const MAX_HITS: usize = 1000;

/// One match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    /// The line the match starts on, 1-indexed.
    pub line: usize,
    /// The line the match ends on: `line` but in a multiline search.
    pub end_line: usize,
    /// The lines the match spans, trimmed, each run of white space between
    /// them one space, cut at [`LINE_CHARS`] characters.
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
    multiline: bool,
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
            multiline: false,
            found: Hits::default(),
        }
    }

    /// A search that matches `re` over each whole file, so a match may span
    /// lines.
    pub fn multiline(re: &'r Regex, max: usize) -> Self {
        Self {
            multiline: true,
            ..Self::new(re, max)
        }
    }

    fn captures(&self, caps: &regex::Captures<'_>) -> Vec<(String, Option<String>)> {
        self.names
            .iter()
            .map(|n| (n.to_string(), caps.name(n).map(|m| m.as_str().to_string())))
            .collect()
    }

    /// Search one file. `true` once a further hit proved there are more than
    /// `max`: the rest of the files need not be read.
    pub fn file(&mut self, path: &str, text: &str) -> bool {
        if self.multiline {
            return self.whole_file(path, text);
        }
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
            let captures = self.captures(&caps);
            self.found.hits.push(Hit {
                path: path.to_string(),
                line: i + 1,
                end_line: i + 1,
                text: line.trim().chars().take(LINE_CHARS).collect(),
                captures,
            });
        }
        false
    }

    fn whole_file(&mut self, path: &str, text: &str) -> bool {
        // The byte offset each line starts at.
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let line_of = |offset: usize| starts.partition_point(|&s| s <= offset);
        for caps in self.re.captures_iter(text) {
            if self.found.hits.len() == self.max {
                self.found.truncated = true;
                return true;
            }
            let m = caps.get(0).expect("group 0 is the match");
            let line = line_of(m.start());
            // An empty match, or one ending on a line break, ends on the
            // line its last character is on.
            let end_line = line_of(m.end().saturating_sub(1).max(m.start()));
            let from = starts[line - 1];
            let to = starts.get(end_line).copied().unwrap_or(text.len());
            let spanned = text[from..to]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let captures = self.captures(&caps);
            self.found.hits.push(Hit {
                path: path.to_string(),
                line,
                end_line,
                text: spanned.chars().take(LINE_CHARS).collect(),
                captures,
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

    /// A multiline search matches across lines: each hit says the lines it
    /// spans and their text on one line.
    #[test]
    fn a_multiline_search_spans_lines() {
        let re = Regex::new(r"(?m)^fn (?<name>\w+)\(\s*(?<arg>\w+)").unwrap();
        let text = "fn one(\n    a: u8,\n) {}\nfn two(b: u8) {}\n";
        let mut search = Searcher::multiline(&re, 10);
        assert!(!search.file("a.rs", text));
        let found = search.finish();
        let spans: Vec<(usize, usize, &str)> = found
            .hits
            .iter()
            .map(|h| (h.line, h.end_line, h.text.as_str()))
            .collect();
        assert_eq!(
            spans,
            vec![(1, 2, "fn one( a: u8,"), (4, 4, "fn two(b: u8) {}")]
        );
        assert_eq!(found.hits[0].captures[1].1.as_deref(), Some("a"));
        // Past max it stops and says so, as a line search does.
        let mut search = Searcher::multiline(&re, 1);
        assert!(search.file("a.rs", text));
        assert!(search.finish().truncated);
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
