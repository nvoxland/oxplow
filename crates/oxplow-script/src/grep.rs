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

/// Search `files` (path, text) for `re`, in path then line order, keeping at
/// most `max` hits (clamped to 1..=[`MAX_HITS`]).
pub fn grep_lines<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
    re: &Regex,
    max: usize,
) -> Hits {
    let max = max.clamp(1, MAX_HITS);
    let names: Vec<&str> = re.capture_names().flatten().collect();
    let mut files: Vec<(&str, &str)> = files.into_iter().collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    let mut found = Hits::default();
    for (path, text) in files {
        for (i, line) in text.lines().enumerate() {
            // Most lines don't match: test before paying for the groups.
            if !re.is_match(line) {
                continue;
            }
            if found.hits.len() == max {
                found.truncated = true;
                return found;
            }
            let Some(caps) = re.captures(line) else {
                continue;
            };
            found.hits.push(Hit {
                path: path.to_string(),
                line: i + 1,
                text: line.trim().chars().take(LINE_CHARS).collect(),
                captures: names
                    .iter()
                    .map(|n| (n.to_string(), caps.name(n).map(|m| m.as_str().to_string())))
                    .collect(),
            });
        }
    }
    found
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
