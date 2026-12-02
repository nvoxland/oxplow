//! `enabled_when:` in `extension.yaml`: when an extension turns itself on
//! (`.context/extensions-activation.md` "Turning on by itself").
//!
//! ```yaml
//! enabled_when: always                 # oxplow's own, and the common file packs
//! enabled_when:
//!   platform: [macos]                  # the machine's OS: macos | linux | windows
//!   files: ['**/*.rs']                 # the project has a file matching one
//! ```
//!
//! The keys combine with AND, a list's items with OR. An extension no
//! settings level switches, whose condition holds, is turned on by writing
//! its switch (`extension::auto_enable`); a switch set either way is the
//! person's, never overridden.

use serde::Deserialize;
use serde_yaml::Value;

/// The operating systems a condition names, as `std::env::consts::OS` says.
pub const PLATFORMS: &[&str] = &["macos", "linux", "windows"];

/// When an extension turns itself on.
#[derive(Debug, Clone)]
pub enum EnabledWhen {
    /// Whenever no level switches it.
    Always,
    /// When the machine is one of `platform` (any, when empty) and the
    /// project has a file `files` matches (no file is needed, when empty).
    When {
        platform: Vec<String>,
        files: Vec<String>,
        set: globset::GlobSet,
    },
}

/// `enabled_when:` as the manifest holds it.
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub(crate) enum EnabledWhenFile {
    /// `always`: on whenever no settings level switches it.
    Always(AlwaysWord),
    /// Conditions, all of which hold.
    When(ConditionsFile),
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AlwaysWord {
    Always,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConditionsFile {
    /// The machine's operating system is one of these: `macos`, `linux`,
    /// `windows`.
    #[serde(default)]
    platform: Vec<String>,
    /// The project has a file one of these repo-relative globs matches
    /// (`*` stays in a folder, `**` crosses folders): `**/*.rs`.
    #[serde(default)]
    files: Vec<String>,
}

/// Parse `enabled_when:`, or what is wrong with it.
pub(crate) fn parse(value: &Value) -> Result<EnabledWhen, String> {
    let file: EnabledWhenFile = serde_yaml::from_value(value.clone()).map_err(|_| {
        "`enabled_when` is `always`, or `{ platform?: [..], files?: [..] }`".to_string()
    })?;
    let ConditionsFile { platform, files } = match file {
        EnabledWhenFile::Always(_) => return Ok(EnabledWhen::Always),
        EnabledWhenFile::When(c) => c,
    };
    if platform.is_empty() && files.is_empty() {
        return Err("`enabled_when` names `platform` or `files` (or is `always`)".into());
    }
    if let Some(unknown) = platform.iter().find(|p| !PLATFORMS.contains(&p.as_str())) {
        return Err(format!(
            "`{unknown}` isn't a platform: `macos`, `linux` or `windows`"
        ));
    }
    let mut set = globset::GlobSetBuilder::new();
    for glob in &files {
        let g = globset::GlobBuilder::new(glob)
            .literal_separator(true)
            // `MAIN.PY` is a Python file too.
            .case_insensitive(true)
            .build()
            .map_err(|e| format!("`{glob}` isn't a valid glob: {e}"))?;
        set.add(g);
    }
    let set = set.build().map_err(|e| e.to_string())?;
    Ok(EnabledWhen::When {
        platform,
        files,
        set,
    })
}

/// The machine's operating system, as a condition names it.
pub fn host_platform() -> &'static str {
    std::env::consts::OS
}

impl EnabledWhen {
    /// Whether the condition holds on `platform` for the project's files,
    /// which `has_file` is asked about only when it needs them.
    pub fn holds(&self, platform: &str, has_file: impl FnOnce(&globset::GlobSet) -> bool) -> bool {
        match self {
            EnabledWhen::Always => true,
            EnabledWhen::When {
                platform: platforms,
                files,
                set,
            } => {
                (platforms.is_empty() || platforms.iter().any(|p| p == platform))
                    && (files.is_empty() || has_file(set))
            }
        }
    }

    /// Whether the machine could ever satisfy it (its platform matches):
    /// what a later look at new files is worth doing for.
    pub fn platform_matches(&self, platform: &str) -> bool {
        match self {
            EnabledWhen::Always => true,
            EnabledWhen::When {
                platform: platforms,
                ..
            } => platforms.is_empty() || platforms.iter().any(|p| p == platform),
        }
    }

    /// Whether it asks about the project's files.
    pub fn needs_files(&self) -> bool {
        matches!(self, EnabledWhen::When { files, .. } if !files.is_empty())
    }

    /// Why it holds, as a person reads it (`this project has `**/*.rs`
    /// files`), for the notice that turned it on.
    pub fn reason(&self) -> String {
        match self {
            EnabledWhen::Always => "it is on unless turned off".into(),
            EnabledWhen::When {
                platform, files, ..
            } => {
                let mut why = Vec::new();
                if !platform.is_empty() {
                    why.push(format!("this machine runs {}", platform.join(" or ")));
                }
                if !files.is_empty() {
                    why.push(format!(
                        "this project has files matching {}",
                        files
                            .iter()
                            .map(|f| format!("`{f}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                why.join(" and ")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn when(text: &str) -> Result<EnabledWhen, String> {
        parse(&serde_yaml::from_str(text).unwrap())
    }

    /// `always`, a platform, files, or both; what isn't one of those is
    /// refused with what it should be.
    #[test]
    fn enabled_when_parses_and_refuses() {
        assert!(when("always").unwrap().holds("linux", |_| false));
        let mac = when("{ platform: [macos] }").unwrap();
        assert!(mac.holds("macos", |_| unreachable!("no files asked")));
        assert!(!mac.holds("linux", |_| true));
        let rust = when("{ files: ['**/*.rs'] }").unwrap();
        assert!(rust.needs_files());
        assert!(rust.holds("linux", |set| set.is_match("crates/a/src/lib.rs")));
        assert!(!rust.holds("linux", |set| set.is_match("README.md")));
        let both = when("{ platform: [linux], files: ['*.nix'] }").unwrap();
        assert!(!both.holds("macos", |_| true), "AND");
        assert!(both.holds("linux", |set| set.is_match("flake.nix")));

        assert!(when("sometimes").unwrap_err().contains("`always`"));
        assert!(when("{ platform: [beos] }").unwrap_err().contains("`beos`"));
        assert!(when("{ files: ['a{b'] }").unwrap_err().contains("glob"));
        assert!(when("{}").unwrap_err().contains("names"));
        assert!(when("{ os: [macos] }").unwrap_err().contains("`always`"));
    }
}
