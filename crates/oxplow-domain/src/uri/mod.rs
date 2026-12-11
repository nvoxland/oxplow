//! Pure cross-kind reference extractor.
//!
//! Given a free-text body (knowledge page, task description, commit
//! message, task-note, …) extracts the references it makes to other
//! pages: file paths, directory paths, the records of shared models (a
//! knowledge page, a task: `.context/models.md`), finding ids (`oxplow:oxplow/finding?id=…`), and git commit shas.
//!
//! Lives in `oxplow-domain` because it has zero IO and no async — it
//! takes a `&str` and returns plain data. Every writer that mirrors
//! a body's outbound refs into the `page_ref` table calls this.
//!
//! Two ref shapes are recognised:
//!
//! 1. **`[[wikilinks]]`** — preferred form. The interior matches:
//!    - `oxplow:oxplow/dir?path=<path>` → directory ref
//!    - `git:<sha>` → commit ref (also `[[<sha>]]` if 7-40 hex)
//!    - `oxplow:oxplow/finding?id=<id>` → finding ref
//!    - a loose record id a store's fill declares (`tsk42`) → that record
//!    - `path/with/slash.ext[@version][:line]` → file ref
//!    - `<store>:<id>` for a store of a shared model → that store's record
//!    - a bare id a store's fill says is its own → that store's record
//!
//!    Custom display text after `|` is stripped (`[[a/b.ts|label]]`).
//!
//! 2. **Inline mentions** — fallback for free-text:
//!    - loose record ids (`tsk42`), for the stores whose fill says `loose`
//!    - bare `oxplow:oxplow/finding?id=<id>` (with the prefix to disambiguate from words)
//!    - bare file-shaped paths (slash + 1–6 char extension)
//!
//! URLs are stripped before the inline scan so
//! `https://example.com/path.json` doesn't masquerade as a file ref.

pub mod build;
pub mod oxplow_uri;
pub mod prompt_refs;
pub mod resources;

pub use oxplow_uri::{AnyUri, OxplowUri, ResourceName, UriParseError};

use std::collections::{BTreeMap, BTreeSet};

use resources::ResourceRegistry;

/// Tree version a file ref is pinned to. `Disk` = working tree (the
/// default, also `@disk` / `@local` literal). `Ref(s)` = a git ref
/// (sha / branch / tag / `HEAD`) authored as `@<spec>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefVersion {
    Disk,
    Ref(String),
}

/// A file reference with optional version pin and line anchor, as
/// authored in the source body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRefDetail {
    pub path: String,
    pub version: RefVersion,
    pub line: Option<u32>,
}

/// All cross-kind references found in a body. Each list is
/// deduplicated; file refs preserve insertion order in
/// `files_detail` so the renderer can show them in author order
/// while `files` is the version-stripped path-only set used for
/// backlinks lookup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractedRefs {
    pub files: Vec<String>,
    pub files_detail: Vec<FileRefDetail>,
    pub dirs: Vec<String>,
    /// The records of shared models it names (a task, a knowledge page), as
    /// their URIs: `[[…]]` or loose, as each store's fill declares its ids.
    pub records: Vec<String>,
    pub findings: Vec<String>,
    pub commits: Vec<String>,
}

/// A single classified reference — the recognized resource + payload of
/// one `[[…]]` wikilink interior. The typed counterpart of the buckets in
/// [`ExtractedRefs`]; used by the link checker to existence-check each
/// recognized target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    File(FileRefDetail),
    Dir(String),
    /// A record of a shared model: its resource, its store and its id in the
    /// store.
    Record {
        resource: String,
        store: String,
        id: String,
    },
    Finding(String),
    Commit(String),
}

/// One `[[…]]` wikilink found in a body: its raw interior (the target,
/// before any `|label`) and the resource it names — or `None` when the
/// interior matches no known shape (e.g. `#13`, the GitHub form). The link
/// checker turns `reference: None` into an "unrecognized reference"
/// warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedWikilink {
    pub raw: String,
    /// The URI the interior names, or `None` when it matches no known
    /// shape.
    pub canonical: Option<OxplowUri>,
    /// The typed view of `canonical` for the resources the link checker and
    /// graph writers understand today; `None` for others.
    pub reference: Option<Reference>,
}

/// `text` is a URI of a resource `resources` declares, with the params it
/// takes. The resources are the running vocabulary's
/// (`vocabulary::Vocabulary`): every enabled extension's, oxplow-foundation's
/// included.
pub fn validate_uri(
    resources: &ResourceRegistry,
    text: &str,
) -> Result<OxplowUri, crate::DomainError> {
    let parsed = OxplowUri::parse(text)
        .map_err(|e| crate::DomainError::Invalid(format!("`{text}` is not a URI: {e}")))?;
    resources
        .validate(&parsed)
        .map_err(|e| crate::DomainError::Invalid(format!("`{text}`: {e}")))?;
    Ok(parsed)
}

fn named(resource: &str, params: &[(&str, &str)], view: &[(&str, &str)]) -> Option<OxplowUri> {
    let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    Some(OxplowUri::new(
        resource.parse().ok()?,
        map(params),
        map(view),
    ))
}

/// Translate one `[[…]]` interior (already `|`-split and trimmed) into
/// the URI it names, or `None` when it matches no known shape. Accepts a
/// URI itself and the authoring sugar:
/// - a declared `<prefix>:<value>` (`git:<sha>`, `oxplow:oxplow/dir?path=<path>`,
///   `oxplow:oxplow/finding?id=<id>`, an extension's `pr:12`)
/// - one of a store's loose ids (`tsk42`), as its fill declares them
/// - `path/file.ext[@version][:line[-line]]` → a file (`@disk` / `@local` mean
///   the working tree and add no revision)
/// - `<store>:<id>` for a store of a shared model → that store's record
/// - a bare 7–40 hex sha → a commit; a bare id a store's fill says is its
///   own (and not loose) → that store's record
pub fn canonical_wikilink(resources: &ResourceRegistry, interior: &str) -> Option<OxplowUri> {
    let interior = interior.trim();
    if interior.is_empty() {
        return None;
    }
    // A URI itself, of a declared resource.
    if interior.starts_with("oxplow:") {
        let u = OxplowUri::parse(interior).ok()?;
        return resources.validate(&u).is_ok().then_some(u);
    }
    // dir:<path> keeps its own cleaning (trailing slash, no leading slash).
    if let Some(rest) = strip_prefix_ci(interior, "dir:") {
        return named(resources::DIR, &[("path", &clean_dir(rest)?)], &[]);
    }
    if let Some(rest) = strip_prefix_ci(interior, "finding:") {
        return named(resources::FINDING, &[("id", &clean_finding(rest)?)], &[]);
    }
    // Declared `[[prefix:…]]` sugar, else `[[<name>:<key>]]`: one of
    // oxplow's resources by its name, its one key param set. A prefix that
    // is neither falls through (`src/a.rs@HEAD:42` is a file).
    if let Some((prefix, rest)) = interior.split_once(':') {
        let store = prefix;
        let prefix = prefix.to_ascii_lowercase();
        let declared = resources
            .for_wikilink(&prefix)
            .and_then(|decl| Some((decl.name.clone(), decl.wikilink.as_ref()?.param.clone())));
        let u = match declared {
            Some((name, param)) => Some(OxplowUri::new(
                name,
                [(param, rest.trim().to_string())].into(),
                BTreeMap::new(),
            )),
            None => build::expand_short(&format!("{prefix}:{}", rest.trim()))
                .and_then(|u| OxplowUri::parse(&u).ok()),
        };
        if let Some(u) = u.filter(|u| resources.validate(u).is_ok()) {
            return Some(u);
        }
        // `<store>:<id>`: a store's record — after core's and the declared
        // prefixes and the resource names, which a store id never shadows
        // (`[[dir:…]]` stays a directory whatever a store is called).
        let id = rest.trim();
        if !id.is_empty() {
            if let Some(uri) = resources.record_uri(store, id) {
                return OxplowUri::parse(&uri).ok();
            }
        }
        if resources.for_wikilink(&prefix).is_some()
            || build::expand_short(&format!("{prefix}:{}", rest.trim())).is_some()
        {
            return None;
        }
    }
    // One of a store's loose ids (`tsk42`, `ENG-12`), as its fill declares
    // them; anything else falls through (a slug or path).
    if let Some(uri) = resources.record_uri_of(interior, true) {
        return OxplowUri::parse(&uri).ok();
    }
    if looks_like_commit_sha(interior) {
        return named(resources::COMMIT, &[("sha", interior)], &[]);
    }
    // One of a store's bracket-only ids, as its fill declares them (its
    // file's name too).
    let id = interior.strip_suffix(".md").unwrap_or(interior);
    if let Some(uri) = resources.record_uri_of(id, false) {
        return OxplowUri::parse(&uri).ok();
    }
    // path/file.ext[@version][:line[-line]]
    let (detail, lines) = parse_file_ref(interior)?;
    let rev = match &detail.version {
        RefVersion::Disk => None,
        RefVersion::Ref(v) => Some(format!("git:{v}")),
    };
    let lines = lines.map(|(from, to)| format!("{from}-{to}"));
    let mut params = vec![("path", detail.path.as_str())];
    params.extend(rev.as_deref().map(|r| ("rev", r)));
    let view: Vec<(&str, &str)> = lines.as_deref().map(|l| ("lines", l)).into_iter().collect();
    named(resources::FILE, &params, &view)
}

/// The first line of a `lines` view (`10` or `10-20`).
fn first_line(lines: &str) -> Option<u32> {
    lines.split('-').next()?.parse().ok()
}

impl Reference {
    /// The typed view of `u` for the resources the link checker and graph
    /// writers handle (a record of a shared model among them, as `resources`
    /// knows its stores); others (`request`, `dataset`, …) have none yet.
    pub fn of(resources: &ResourceRegistry, u: &OxplowUri) -> Option<Self> {
        let param = |name: &str| u.param(name).map(str::to_string);
        if let Some(record) = resources.record_of(u) {
            return Some(Reference::Record {
                resource: record.resource,
                store: record.store,
                id: record.id,
            });
        }
        match u.resource().to_string().as_str() {
            resources::DIR => Some(Reference::Dir(param("path")?)),
            resources::FINDING => Some(Reference::Finding(param("id")?)),
            resources::COMMIT => Some(Reference::Commit(param("sha")?)),
            resources::FILE => {
                let version = match u.param("rev").map(|v| v.strip_prefix("git:")) {
                    Some(Some(v)) => RefVersion::Ref(v.to_string()),
                    Some(None) => return None,
                    None => RefVersion::Disk,
                };
                let line = match u.view().get("lines") {
                    Some(l) => Some(first_line(l)?),
                    None => None,
                };
                Some(Reference::File(FileRefDetail {
                    path: param("path")?,
                    version,
                    line,
                }))
            }
            _ => None,
        }
    }
}

/// Classify every `[[…]]` wikilink in `body`. Code spans / fenced
/// blocks are masked first (via [`mask_code_regions`]) so illustrative
/// links inside them are skipped, mirroring [`extract`]. Interiors that
/// match no known shape come back with `reference: None`.
pub fn classify_wikilinks(resources: &ResourceRegistry, body: &str) -> Vec<ClassifiedWikilink> {
    if body.is_empty() {
        return Vec::new();
    }
    let masked = mask_code_regions(body);
    let mut out = Vec::new();
    for cap in find_wikilinks(masked.as_str()) {
        let interior = link_target(cap);
        if interior.is_empty() {
            continue;
        }
        let canonical = canonical_wikilink(resources, interior);
        let reference = canonical.as_ref().and_then(|c| Reference::of(resources, c));
        out.push(ClassifiedWikilink {
            raw: interior.to_string(),
            canonical,
            reference,
        });
    }
    out
}

/// Parse `body` into [`ExtractedRefs`]. Pure; never errors.
pub fn extract(resources: &ResourceRegistry, body: &str) -> ExtractedRefs {
    if body.is_empty() {
        return ExtractedRefs::default();
    }
    // Neutralize code spans / fenced blocks first so illustrative
    // `[[...]]` or path tokens inside them never become refs.
    let masked = mask_code_regions(body);
    let body = masked.as_str();
    let mut files: BTreeSet<String> = BTreeSet::new();
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    let mut records: BTreeSet<String> = BTreeSet::new();
    let mut findings: BTreeSet<String> = BTreeSet::new();
    let mut commits: BTreeSet<String> = BTreeSet::new();
    let mut files_detail: Vec<FileRefDetail> = Vec::new();
    let mut files_seen: BTreeSet<(String, String, Option<u32>)> = BTreeSet::new();

    for cap in find_wikilinks(body) {
        let interior = link_target(cap);
        let canonical = canonical_wikilink(resources, interior);
        let reference = canonical.as_ref().and_then(|c| Reference::of(resources, c));
        match reference {
            Some(Reference::Dir(d)) => {
                dirs.insert(d);
            }
            Some(Reference::Commit(sha)) => {
                commits.insert(sha);
            }
            Some(Reference::Finding(id)) => {
                findings.insert(id);
            }
            Some(Reference::File(detail)) => {
                if files.insert(detail.path.clone()) {
                    let key = (
                        detail.path.clone(),
                        version_key(&detail.version),
                        detail.line,
                    );
                    if files_seen.insert(key) {
                        files_detail.push(detail);
                    }
                }
            }
            Some(Reference::Record { .. }) => {
                if let Some(c) = &canonical {
                    records.insert(c.identity());
                }
            }
            None => {}
        }
    }

    // Inline mentions outside [[…]]. Strip URLs first so
    // path-shaped URL tails don't masquerade as file refs.
    let stripped = strip_urls(body);
    for path in find_inline_paths(&stripped) {
        if files.insert(path.clone()) {
            let key = (path.clone(), "disk".to_string(), None);
            if files_seen.insert(key) {
                files_detail.push(FileRefDetail {
                    path,
                    version: RefVersion::Disk,
                    line: None,
                });
            }
        }
    }
    records.extend(resources.find_record_uris(&stripped));
    for f in find_inline_findings(&stripped) {
        findings.insert(f);
    }

    ExtractedRefs {
        files: files.into_iter().collect(),
        files_detail,
        dirs: dirs.into_iter().collect(),
        records: records.into_iter().collect(),
        findings: findings.into_iter().collect(),
        commits: commits.into_iter().collect(),
    }
}

fn version_key(v: &RefVersion) -> String {
    match v {
        RefVersion::Disk => "disk".to_string(),
        RefVersion::Ref(r) => format!("ref:{r}"),
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    if s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// A `path[@version][:line[-line]]` interior in its parts, with the lines
/// it names, or `None` when it names no file: a path has a `/`, or a name
/// with an extension, and no `:`. An `@` that starts a folder's name is the
/// path's (`packages/@acme/x`). `fileTarget` in the desktop's
/// `markdownLinks.ts` is the same rule.
fn parse_file_ref(interior: &str) -> Option<(FileRefDetail, Option<(u32, u32)>)> {
    let interior = interior.trim();
    let (named, lines) = match interior.rsplit_once(':') {
        Some((named, tail)) => match line_range(tail) {
            Some(lines) => (named, Some(lines)),
            None => (interior, None),
        },
        None => (interior, None),
    };
    let at = named
        .match_indices('@')
        .map(|(i, _)| i)
        .find(|&i| i > 0 && named.as_bytes()[i - 1] != b'/');
    let (path, version) = match at {
        Some(i) => (&named[..i], named[i + 1..].trim()),
        None => (named, ""),
    };
    if path.contains([':', '\n']) || !(path.contains('/') || has_extension(path)) {
        return None;
    }
    let disk = version.is_empty()
        || version.eq_ignore_ascii_case("disk")
        || version.eq_ignore_ascii_case("local");
    let detail = FileRefDetail {
        path: path.to_string(),
        version: if disk {
            RefVersion::Disk
        } else {
            RefVersion::Ref(version.to_string())
        },
        line: lines.map(|(from, _)| from),
    };
    Some((detail, lines))
}

/// `42` or `42-50`.
fn line_range(text: &str) -> Option<(u32, u32)> {
    let number = |s: &str| {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| s.parse().ok()).flatten()
    };
    match text.split_once('-') {
        Some((from, to)) => Some((number(from)?, number(to)?)),
        None => number(text).map(|line| (line, line)),
    }
}

/// A file's name with an extension that has a letter (`Cargo.toml`, not
/// `v1.5`).
fn has_extension(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            && ext.bytes().any(|b| b.is_ascii_alphabetic())
    })
}

fn clean_dir(raw: &str) -> Option<String> {
    let bare = raw.trim().trim_end_matches('/');
    if bare.is_empty() || bare.starts_with('/') || bare.contains("//") || bare.contains('\n') {
        return None;
    }
    Some(bare.to_string())
}

fn clean_finding(raw: &str) -> Option<String> {
    let bare = raw.trim();
    if bare.is_empty() || bare.contains(' ') || bare.contains('\n') {
        return None;
    }
    Some(bare.to_string())
}

/// A path written in prose, outside `[[…]]`: a `/` and a short extension.
fn looks_like_file(s: &str) -> bool {
    if !s.contains('/') {
        return false;
    }
    if let Some(dot) = s.rfind('.') {
        let ext = &s[dot + 1..];
        if (1..=6).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
            return true;
        }
    }
    false
}

fn looks_like_commit_sha(s: &str) -> bool {
    matches!(s.len(), 7..=40) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// The target of a `[[target|label]]` interior. In a table's cell the `|`
/// is `\|`.
fn link_target(interior: &str) -> &str {
    match interior.split_once('|') {
        Some((target, _)) => target.strip_suffix('\\').unwrap_or(target).trim(),
        None => interior.trim(),
    }
}

/// The interior of every `[[…]]` on one line. A target may hold brackets
/// of its own (`[[src/[id]]]`).
fn find_wikilinks(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(open) = rest.find("[[") {
        let inner = &rest[open + 2..];
        let line = &inner[..inner.find('\n').unwrap_or(inner.len())];
        let Some(mut end) = line.find("]]") else {
            rest = inner;
            continue;
        };
        let brackets = |c: char| line[..end].matches(c).count();
        if brackets('[') > brackets(']') && line[end + 2..].starts_with(']') {
            end += 1;
        }
        out.push(&line[..end]);
        rest = &inner[end + 2..];
    }
    out
}

fn strip_urls(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 3 < bytes.len() && &bytes[i..i + 3] == b"://" {
            // Walk back to start of scheme word.
            let mut start = i;
            while start > 0 {
                let c = bytes[start - 1];
                if c.is_ascii_alphanumeric() || c == b'+' || c == b'-' || c == b'.' {
                    start -= 1;
                } else {
                    break;
                }
            }
            // Truncate already-pushed scheme chars.
            let pushed_scheme = i - start;
            for _ in 0..pushed_scheme {
                out.pop();
            }
            // Walk forward to whitespace or terminator.
            let mut end = i + 3;
            while end < bytes.len() {
                let c = bytes[end];
                if c.is_ascii_whitespace() || c == b')' || c == b']' || c == b'"' || c == b'<' {
                    break;
                }
                end += 1;
            }
            out.push(' ');
            i = end;
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn find_inline_paths(body: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        // Treat a leading `~/` as the start of a candidate (home-
        // relative path). The renderer / IPC layer is responsible for
        // expanding the tilde when opening; the ref graph just stores
        // it verbatim so the link is round-trippable.
        let tilde_start = c == b'~'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'/'
            && !is_path_join_prev(bytes, i);
        let path_char =
            c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.' || c == b'/';
        if !path_char && !tilde_start {
            i += 1;
            continue;
        }
        if !tilde_start && is_path_join_prev(bytes, i) {
            i += 1;
            continue;
        }
        let start = i;
        if tilde_start {
            // Consume the `~` then fall through to the standard
            // path-char loop for the rest of the run.
            i += 1;
        }
        while i < bytes.len() {
            let c = bytes[i];
            if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c == b'.' || c == b'/' {
                i += 1;
            } else {
                break;
            }
        }
        let candidate = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
        let trimmed = candidate.trim_end_matches('.');
        if looks_like_file(trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// True if `bytes[i-1]` is a char that would extend a path token —
/// alnum or `/`. Used to reject extraction in the middle of a URL
/// tail or a join. Returns false at BOF.
fn is_path_join_prev(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return false;
    }
    let p = bytes[i - 1];
    p.is_ascii_alphanumeric() || p == b'/'
}

fn find_inline_findings(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let prefix = b"finding:";
    let bytes = body.as_bytes();
    let mut i = 0;
    while i + prefix.len() < bytes.len() {
        if (i == 0 || !is_id_boundary_char(bytes[i - 1]))
            && bytes[i..i + prefix.len()].eq_ignore_ascii_case(prefix)
        {
            let start = i + prefix.len();
            let mut end = start;
            while end < bytes.len() {
                let c = bytes[end];
                if c.is_ascii_alphanumeric() || c == b'-' || c == b'_' {
                    end += 1;
                } else {
                    break;
                }
            }
            if end > start {
                if let Ok(s) = std::str::from_utf8(&bytes[start..end]) {
                    out.push(s.to_string());
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn is_id_boundary_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// Replace code — fenced blocks (``` and ~~~, closed by a run at least as
/// long as the one that opened them), indented blocks and inline spans —
/// with spaces, so ref extraction never treats illustrative code, e.g.
/// `` `[[path]]` `` written in prose, as a real link or file path. Every
/// replaced byte becomes one space and line breaks stay, so offsets hold.
/// `mapProse` in the desktop's `markdownCode.ts` is the same rule.
pub fn mask_code_regions(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    // A paragraph's worth of lines: a span doesn't cross a blank one.
    let mut prose = String::new();
    let mut in_fence: Option<(u8, usize)> = None;
    let (mut in_list, mut after_blank, mut indented_code) = (false, true, false);
    for line in body.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        let fence = leading_fence(text);
        if let Some((opened, len)) = in_fence {
            blank(&mut out, line);
            if fence.is_some_and(|(c, n, info)| c == opened && n >= len && info.trim().is_empty()) {
                in_fence = None;
            }
            after_blank = false;
            continue;
        }
        if let Some((c, n, info)) = fence {
            if c == b'~' || !info.contains('`') {
                mask_spans(&mut out, &std::mem::take(&mut prose));
                blank(&mut out, line);
                in_fence = Some((c, n));
                continue;
            }
        }
        if text.trim().is_empty() {
            mask_spans(&mut out, &std::mem::take(&mut prose));
            out.push_str(line);
            after_blank = true;
            continue;
        }
        let indent = text.len() - text.trim_start_matches(' ').len();
        if indent < 4 && list_marker(&text[indent..]).is_some() {
            in_list = true;
        } else if after_blank && !text.starts_with([' ', '\t']) {
            in_list = false;
        }
        let deep = indent >= 4 || text[indent..].starts_with('\t');
        indented_code = !in_list && deep && (after_blank || indented_code);
        after_blank = false;
        if indented_code {
            mask_spans(&mut out, &std::mem::take(&mut prose));
            blank(&mut out, line);
        } else {
            prose.push_str(line);
        }
    }
    mask_spans(&mut out, &prose);
    out
}

/// The length of a list item's marker (`-`, `12.`) at the start of `text`,
/// with a blank or the line's end after it.
fn list_marker(text: &str) -> Option<usize> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let len = match text.as_bytes().get(digits)? {
        b'-' | b'*' | b'+' if digits == 0 => 1,
        b'.' | b')' if (1..=9).contains(&digits) => digits + 1,
        _ => return None,
    };
    let rest = &text[len..];
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(len)
}

/// A line's code fence: 3 or more backticks or tildes after its quote and
/// list markers, as `(byte, length, what is after it)`.
fn leading_fence(line: &str) -> Option<(u8, usize, &str)> {
    let mut text = line.trim_start();
    loop {
        let skipped = match text.strip_prefix('>') {
            Some(rest) => rest,
            None => match list_marker(text) {
                Some(len) if len < text.len() => &text[len..],
                _ => break,
            },
        };
        text = skipped.trim_start();
    }
    let c = *text
        .as_bytes()
        .first()
        .filter(|c| matches!(c, b'`' | b'~'))?;
    let run = text.bytes().take_while(|&b| b == c).count();
    (run >= 3).then(|| (c, run, &text[run..]))
}

/// Push `text` with every byte but its line breaks replaced by a space.
fn blank(out: &mut String, text: &str) {
    out.extend(text.bytes().map(|b| match b {
        b'\n' | b'\r' => b as char,
        _ => ' ',
    }));
}

/// Push `text`, a paragraph's worth of lines, with its inline code blanked.
/// A run of N backticks opens a span only when a run of exactly N closes
/// it; an escaped one doesn't.
fn mask_spans(out: &mut String, text: &str) {
    let bytes = text.as_bytes();
    let run_at = |at: usize| bytes[at..].iter().take_while(|&&b| b == b'`').count();
    let (mut from, mut at) = (0, 0);
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'`' => {
                let n = run_at(at);
                let mut close = at + n;
                let end = loop {
                    let Some(next) = text[close..].find('`') else {
                        break None;
                    };
                    let run = run_at(close + next);
                    close += next + run;
                    if run == n {
                        break Some(close);
                    }
                };
                let Some(end) = end else {
                    at += n;
                    continue;
                };
                out.push_str(&text[from..at]);
                blank(out, &text[at..end]);
                (from, at) = (end, end);
            }
            _ => at += 1,
        }
    }
    out.push_str(&text[from..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store of the task model: `provider` names the store in its URIs.
    fn tasks(store: &str, pattern: &str) -> resources::RecordIds {
        resources::RecordIds {
            resource: "oxplow/task".into(),
            store: store.into(),
            store_param: "provider".into(),
            key: "id".into(),
            pattern: Some(pattern.into()),
            loose: true,
        }
    }

    /// A store of the knowledge model: `store` names the store in its URIs,
    /// and its ids count only inside `[[…]]`.
    fn pages(store: &str, pattern: Option<&str>) -> resources::RecordIds {
        resources::RecordIds {
            resource: "oxplow/knowledge".into(),
            store: store.into(),
            store_param: "store".into(),
            key: "id".into(),
            pattern: pattern.map(str::to_string),
            loose: false,
        }
    }

    fn task_uri(provider: &str, id: &str) -> String {
        build::of("oxplow/task", &[("id", id), ("provider", provider)])
    }

    fn page_uri(store: &str, id: &str) -> String {
        build::of("oxplow/knowledge", &[("id", id), ("store", store)])
    }

    /// Foundation's resources with oxtask's tasks (`tsk<n>`, loose) and
    /// oxwiki's pages (kebab-case slugs, in `[[…]]`) recognized.
    fn tasks_kinds() -> ResourceRegistry {
        resources::foundation()
            .clone()
            .with_record_ids(tasks("oxtask", r"tsk\d+"))
            .unwrap()
            .with_record_ids(pages("oxwiki", Some("[a-z0-9]+(-[a-z0-9]+)*")))
            .unwrap()
    }

    /// The registry recognizes the task store's own ids it's told of, as
    /// whole tokens and in `[[…]]`; told of none, it recognizes none.
    #[test]
    fn a_task_stores_ids_are_recognized_as_it_declares_them() {
        let issues = resources::foundation()
            .clone()
            .with_record_ids(tasks("issues", r"[A-Z]+-\d+"))
            .unwrap();
        assert_eq!(
            issues.record_uri_of("ENG-12", true).as_deref(),
            Some("oxplow:oxplow/task?id=ENG-12&provider=issues")
        );
        assert_eq!(issues.record_uri_of("ENG-12x", true), None);
        let r = extract(
            &issues,
            "Fixes ENG-12 (see [[ENG-7]]); not XENG-7a or tsk42.",
        );
        assert_eq!(
            r.records,
            vec![
                "oxplow:oxplow/task?id=ENG-12&provider=issues".to_string(),
                "oxplow:oxplow/task?id=ENG-7&provider=issues".to_string()
            ]
        );
        let none = extract(resources::foundation(), "tsk42 [[tsk7]] ENG-12");
        assert!(none.records.is_empty(), "{none:?}");
    }

    /// Several stores' ids are recognized at once, each as its own store's
    /// item; the first told of wins an id both would match.
    #[test]
    fn several_stores_ids_are_recognized_at_once() {
        let both = resources::foundation()
            .clone()
            .with_record_ids(tasks("oxtask", r"tsk\d+"))
            .unwrap()
            .with_record_ids(tasks("issues", r"[A-Z]+-\d+"))
            .unwrap()
            .with_record_ids(tasks("shadow", r"tsk\d+"))
            .unwrap();
        assert_eq!(
            extract(&both, "tsk4 and ENG-2").records,
            vec![
                "oxplow:oxplow/task?id=ENG-2&provider=issues".to_string(),
                "oxplow:oxplow/task?id=tsk4&provider=oxtask".to_string()
            ]
        );
        assert!(both
            .clone()
            .without_record_ids()
            .record_uri_of("tsk4", true)
            .is_none());
    }

    #[test]
    fn empty_body() {
        assert_eq!(extract(&tasks_kinds(), ""), ExtractedRefs::default());
    }

    #[test]
    fn wikilink_file_with_version_and_line() {
        let r = extract(&tasks_kinds(), "see [[src/app.rs@HEAD:42]] for context");
        assert_eq!(r.files, vec!["src/app.rs"]);
        assert_eq!(r.files_detail.len(), 1);
        assert_eq!(r.files_detail[0].path, "src/app.rs");
        assert_eq!(r.files_detail[0].version, RefVersion::Ref("HEAD".into()));
        assert_eq!(r.files_detail[0].line, Some(42));
    }

    #[test]
    fn wikilink_dir_and_slug_and_task_and_finding_and_commit() {
        let body = "[[dir:src/components]] and [[architecture]] and [[tsk42]] and [[finding:fnd-1]] and [[git:abcdef0]]";
        let r = extract(&tasks_kinds(), body);
        assert_eq!(r.dirs, vec!["src/components"]);
        assert_eq!(
            r.records,
            vec![
                page_uri("oxwiki", "architecture"),
                task_uri("oxtask", "tsk42")
            ]
        );
        assert_eq!(r.findings, vec!["fnd-1"]);
        assert_eq!(r.commits, vec!["abcdef0"]);
    }

    #[test]
    fn bare_hex_in_wikilink_is_commit() {
        let r = extract(&tasks_kinds(), "[[abc1234567]]");
        assert_eq!(r.commits, vec!["abc1234567"]);
        assert!(r.records.is_empty());
    }

    #[test]
    fn inline_path_picked_up() {
        let r = extract(&tasks_kinds(), "touched src/lib.rs in this commit");
        assert_eq!(r.files, vec!["src/lib.rs"]);
    }

    #[test]
    fn url_is_not_a_file_ref() {
        let r = extract(&tasks_kinds(), "see https://example.com/foo.json");
        assert!(r.files.is_empty(), "got {:?}", r.files);
    }

    #[test]
    fn inline_task_and_finding_mention() {
        let r = extract(&tasks_kinds(), "blocked by tsk42 see finding:fnd-2");
        assert_eq!(
            r.records,
            vec!["oxplow:oxplow/task?id=tsk42&provider=oxtask".to_string()]
        );
        assert_eq!(r.findings, vec!["fnd-2"]);
    }

    #[test]
    fn inline_task_rejects_non_digits() {
        let r = extract(&tasks_kinds(), "tskfoo and tsk42abc");
        assert!(r.records.is_empty());
    }

    #[test]
    fn inline_task_with_trailing_punctuation() {
        let r = extract(&tasks_kinds(), "tsk42 fixes issue. also tsk7, see");
        assert_eq!(
            r.records,
            vec![
                "oxplow:oxplow/task?id=tsk42&provider=oxtask".to_string(),
                "oxplow:oxplow/task?id=tsk7&provider=oxtask".to_string()
            ]
        );
    }

    #[test]
    fn wikilink_task_rejects_non_digits() {
        // Not a task's id; a slug the page store's pattern matches is a page.
        let r = extract(&tasks_kinds(), "[[tsknotanumber]] [[tsk42abc]]");
        assert_eq!(
            r.records,
            vec![
                page_uri("oxwiki", "tsk42abc"),
                page_uri("oxwiki", "tsknotanumber")
            ]
        );
    }

    #[test]
    fn dedup_across_wikilink_and_inline() {
        let r = extract(&tasks_kinds(), "see [[src/lib.rs]] and src/lib.rs again");
        assert_eq!(r.files, vec!["src/lib.rs"]);
        assert_eq!(r.files_detail.len(), 1);
    }

    #[test]
    fn pipe_alias_stripped() {
        let r = extract(&tasks_kinds(), "[[src/app.rs|application entry]]");
        assert_eq!(r.files, vec!["src/app.rs"]);
    }

    /// `[[<store>:<id>]]` names an enabled knowledge store's page; a store
    /// that isn't enabled names nothing, and a bare id is the store whose pattern matches it.
    #[test]
    fn a_store_qualified_wikilink_names_that_stores_page() {
        let kinds = tasks_kinds().with_record_ids(pages("vault", None)).unwrap();
        let r = extract(
            &kinds,
            "see [[vault:Notes/Design Doc]], [[gone:x]] and [[intro]]",
        );
        assert_eq!(
            r.records,
            vec![
                page_uri("vault", "Notes/Design Doc"),
                page_uri("oxwiki", "intro"),
            ]
        );
        let links = classify_wikilinks(&kinds, "[[gone:x]]");
        assert_eq!(links[0].reference, None);
        assert!(
            canonical_wikilink(&kinds, "vault:").is_none(),
            "an empty id is no page"
        );
    }

    /// A store whose id is a prefix or a resource name shadows nothing: the
    /// prefix's meaning wins.
    #[test]
    fn a_store_id_never_shadows_a_prefix() {
        let kinds = tasks_kinds()
            .with_record_ids(pages("dir", None))
            .unwrap()
            .with_record_ids(pages("git", None))
            .unwrap()
            .with_record_ids(pages("commit", None))
            .unwrap();
        let r = extract(&kinds, "[[dir:src]] [[git:abc1234]] [[commit:abc1234]]");
        assert_eq!(r.dirs, vec!["src"]);
        assert_eq!(r.commits, vec!["abc1234"]);
        assert!(r.records.is_empty(), "{:?}", r.records);
    }

    #[test]
    fn wikilink_task_form_does_not_become_slug() {
        let r = extract(&tasks_kinds(), "[[tsk7]]");
        assert_eq!(
            r.records,
            vec!["oxplow:oxplow/task?id=tsk7&provider=oxtask".to_string()]
        );
    }

    #[test]
    fn classify_recognizes_each_kind() {
        let links = classify_wikilinks(
            &tasks_kinds(),
            "[[tsk7]] [[architecture]] [[src/lib.rs]] [[dir:src]] \
             [[git:abc1234]] [[finding:fnd-1]]",
        );
        let refs: Vec<Option<Reference>> = links.into_iter().map(|l| l.reference).collect();
        assert_eq!(
            refs[0],
            Some(Reference::Record {
                resource: "oxplow/task".into(),
                store: "oxtask".into(),
                id: "tsk7".into()
            })
        );
        assert_eq!(
            refs[1],
            Some(Reference::Record {
                resource: "oxplow/knowledge".into(),
                store: "oxwiki".into(),
                id: "architecture".into()
            })
        );
        assert!(matches!(refs[2], Some(Reference::File(_))));
        assert_eq!(refs[3], Some(Reference::Dir("src".into())));
        assert_eq!(refs[4], Some(Reference::Commit("abc1234".into())));
        assert_eq!(refs[5], Some(Reference::Finding("fnd-1".into())));
    }

    #[test]
    fn classify_flags_github_style_ref_as_unrecognized() {
        // `#13` is the exact bug: a `[[…]]` interior that matches no known
        // ref shape → `reference: None`, so the link checker flags it.
        let links = classify_wikilinks(&tasks_kinds(), "Follow-ups: [[#13]] and [[#14]].");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].raw, "#13");
        assert!(links[0].reference.is_none());
        assert!(links[1].reference.is_none());
    }

    #[test]
    fn classify_strips_label_and_ignores_code() {
        let links = classify_wikilinks(&tasks_kinds(), "[[tsk7|the task]] but not `[[tsk8]]`.");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].raw, "tsk7");
        assert_eq!(
            links[0].reference,
            Some(Reference::Record {
                resource: "oxplow/task".into(),
                store: "oxtask".into(),
                id: "tsk7".into()
            })
        );
    }

    #[test]
    fn wikilink_task_zero_extracts() {
        // `0` is a valid integer; the renderer is free to treat it as a
        // dead link (since SQLite never assigns 0), but the extractor
        // itself does not gatekeep — that's the renderer's job.
        let r = extract(&tasks_kinds(), "[[tsk0]] inline tsk0");
        assert_eq!(
            r.records,
            vec!["oxplow:oxplow/task?id=tsk0&provider=oxtask".to_string()]
        );
    }

    #[test]
    fn wikilink_task_negative_rejected() {
        // The wikilink grammar accepts only ASCII digits — the leading
        // `-` makes the body fail the digit check.
        let r = extract(&tasks_kinds(), "[[tsk-1]] inline tsk-1");
        assert_eq!(r.records, vec![page_uri("oxwiki", "tsk-1")]);
    }

    /// An id is the list's declared shape, not a number: a long one is
    /// its id like any other (whether it exists is the link check's).
    #[test]
    fn a_long_task_id_is_an_id() {
        let r = extract(&tasks_kinds(), "see tsk99999999999999999999 in passing");
        assert_eq!(
            r.records,
            vec!["oxplow:oxplow/task?id=tsk99999999999999999999&provider=oxtask".to_string()]
        );
        let r = extract(&tasks_kinds(), "[[tsk99999999999999999999]]");
        assert_eq!(
            r.records,
            vec!["oxplow:oxplow/task?id=tsk99999999999999999999&provider=oxtask".to_string()]
        );
    }

    #[test]
    fn inline_tilde_path_captured_with_leading_tilde() {
        let r = extract(
            &tasks_kinds(),
            "see ~/.claude/plans/yes-plan-a-good-harmonic-floyd.md for details",
        );
        assert_eq!(
            r.files,
            vec!["~/.claude/plans/yes-plan-a-good-harmonic-floyd.md"]
        );
    }

    #[test]
    fn inline_tilde_path_in_parens() {
        let r = extract(&tasks_kinds(), "docs (~/notes/things.md) cover that");
        assert_eq!(r.files, vec!["~/notes/things.md"]);
    }

    #[test]
    fn bare_tilde_without_slash_is_not_a_path() {
        let r = extract(&tasks_kinds(), "approximately ~5 items");
        assert!(r.files.is_empty(), "got {:?}", r.files);
    }

    #[test]
    fn wikilink_inside_inline_code_is_ignored() {
        // Regression: `` `[[path]]` `` in prose is illustrative, not a
        // link. Neither the oxwiki slug nor a file path should extract.
        let r = extract(
            &tasks_kinds(),
            "normalized to the `[[some-slug]]` form, see `[[src/foo.rs]]`",
        );
        assert!(r.records.is_empty(), "got {:?}", r.records);
        assert!(r.files.is_empty(), "got files {:?}", r.files);
    }

    #[test]
    fn wikilink_inside_fenced_block_is_ignored() {
        let body = "before\n```\n[[src/foo.rs]] and [[in-fence-slug]]\n```\nafter [[real-slug]]";
        let r = extract(&tasks_kinds(), body);
        assert!(r.files.is_empty(), "got files {:?}", r.files);
        assert_eq!(r.records, vec![page_uri("oxwiki", "real-slug")]);
    }

    #[test]
    fn inline_path_inside_code_span_is_ignored() {
        let r = extract(&tasks_kinds(), "run `cargo test src/lib.rs` to check");
        assert!(r.files.is_empty(), "got {:?}", r.files);
    }

    #[test]
    fn link_outside_code_still_extracted_alongside_code() {
        let r = extract(&tasks_kinds(), "see [[src/foo.rs]] and run `cargo build`");
        assert_eq!(r.files, vec!["src/foo.rs"]);
    }

    #[test]
    fn unterminated_backtick_does_not_swallow_rest() {
        // A lone backtick is not a code span — refs after it still parse.
        let r = extract(&tasks_kinds(), "a stray ` then [[real-slug]]");
        assert_eq!(r.records, vec![page_uri("oxwiki", "real-slug")]);
    }

    #[test]
    fn mask_preserves_byte_length() {
        let body = "x `code` y\n```\nfenced\n```\nz";
        assert_eq!(mask_code_regions(body).len(), body.len());
    }

    #[test]
    fn tilde_after_alnum_is_not_a_path_start() {
        // `foo~/bar.md` shouldn't trigger — the tilde isn't at a word
        // boundary so it's not a home-relative path.
        let r = extract(&tasks_kinds(), "foo~/bar.md");
        assert!(
            !r.files.iter().any(|p| p.starts_with('~')),
            "got {:?}",
            r.files,
        );
    }

    /// Two made-up models, nothing core knows: tickets whose ids count in
    /// running text, notes whose ids count only inside `[[…]]`. Each names
    /// its store in its own param; the first told of wins an id both match.
    fn tickets_and_notes() -> ResourceRegistry {
        let ids =
            |resource: &str, store: &str, param: &str, pattern: &str, loose| resources::RecordIds {
                resource: resource.into(),
                store: store.into(),
                store_param: param.into(),
                key: "id".into(),
                pattern: Some(pattern.into()),
                loose,
            };
        ResourceRegistry::default()
            .with_record_ids(ids("acme/ticket", "desk", "queue", r"TK-\d+", true))
            .unwrap()
            .with_record_ids(ids("acme/note", "jots", "book", "[a-z]+(-[a-z]+)*", false))
            .unwrap()
            .with_record_ids(ids("acme/note", "second", "book", "[a-z]+", false))
            .unwrap()
    }

    #[test]
    fn a_record_is_named_by_its_models_resource_and_store_param() {
        let kinds = tickets_and_notes();
        let r = extract(&kinds, "Fix TK-12 (also [[TK-7]]), see [[some-note]].");
        assert_eq!(
            r.records,
            vec![
                "oxplow:acme/note?book=jots&id=some-note".to_string(),
                "oxplow:acme/ticket?id=TK-12&queue=desk".to_string(),
                "oxplow:acme/ticket?id=TK-7&queue=desk".to_string(),
            ]
        );
        let uri = canonical_wikilink(&kinds, "TK-3").unwrap();
        assert_eq!(
            Reference::of(&kinds, &uri),
            Some(Reference::Record {
                resource: "acme/ticket".into(),
                store: "desk".into(),
                id: "TK-3".into()
            })
        );
    }

    /// A loose id counts in running text; a bracket-only one counts only
    /// inside `[[…]]`. Both count as `[[<store>:<id>]]`.
    #[test]
    fn only_a_loose_pattern_counts_outside_brackets() {
        let kinds = tickets_and_notes();
        assert_eq!(
            extract(&kinds, "TK-1 and some-note and jots:x").records,
            vec!["oxplow:acme/ticket?id=TK-1&queue=desk".to_string()]
        );
        assert_eq!(
            extract(&kinds, "[[jots:x]] [[desk:TK-9]]").records,
            vec![
                "oxplow:acme/note?book=jots&id=x".to_string(),
                "oxplow:acme/ticket?id=TK-9&queue=desk".to_string(),
            ]
        );
    }

    /// An id two stores of different models match belongs to the first told
    /// of; one that matches neither is no record.
    #[test]
    fn the_first_matching_store_wins() {
        let kinds = tickets_and_notes();
        assert_eq!(
            kinds.record_uri_of("word", false).as_deref(),
            Some("oxplow:acme/note?book=jots&id=word")
        );
        assert_eq!(kinds.record_uri_of("Word", false), None);
        assert_eq!(kinds.record_uri_of("TK-1", false), None);
        assert!(kinds.is_record_store("second"));
        assert!(!kinds.is_record_store("nowhere"));
    }

    /// The desktop reads the same links (`markdownLinks.ts`,
    /// `markdownCode.ts`): one list of cases for both.
    #[test]
    fn a_link_names_the_file_the_desktop_says_and_code_is_one_rule() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/wikilinks.json")).unwrap();
        let kinds = tasks_kinds();
        let named = |link: &str| {
            let got = classify_wikilinks(&kinds, link);
            assert_eq!(got.len(), 1, "{link}: {got:?}");
            got[0].canonical.as_ref().map(|u| u.to_string())
        };
        for case in cases["files"].as_array().unwrap() {
            let link = case["link"].as_str().unwrap();
            assert_eq!(named(link).as_deref(), case["uri"].as_str(), "{link}");
        }
        for link in cases["nothing"].as_array().unwrap() {
            assert_eq!(named(link.as_str().unwrap()), None, "{link}");
        }
        for case in cases["prose"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            let masked = mask_code_regions(text);
            assert_eq!(masked.len(), text.len(), "{text:?}");
            let prose: String = masked.split_whitespace().collect();
            assert_eq!(Some(prose.as_str()), case["prose"].as_str(), "{text:?}");
        }
    }
}
