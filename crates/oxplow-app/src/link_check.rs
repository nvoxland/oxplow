//! Wikilink validity checker.
//!
//! Given a body (knowledge page, task summary/description),
//! flags every `[[…]]` wikilink whose target is invalid — either an
//! **unrecognized ref shape** (e.g. `[[#13]]`, the GitHub form) or a
//! **recognized ref whose object doesn't exist** (`[[]]`,
//! `[[missing-slug]]`, `[[src/gone.rs]]`). MCP write tools surface the
//! result so the authoring agent can self-correct in the same turn.
//!
//! Classification (recognized-or-not) lives in
//! [`oxplow_domain::uri::classify_wikilinks`]; this module adds only the
//! existence probes — the database, the project's files and the VCS's
//! revision graph — synchronously, so a store's write command refuses a dangling link
//! (`links.check`, and core's own commands inside their transaction).

use serde::{Deserialize, Serialize};

use oxplow_domain::uri::{classify_wikilinks, Reference};
use oxplow_domain::vcs::RevisionGraph;

/// One invalid wikilink found in a body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkWarning {
    /// The raw `[[…]]` interior as authored (the target, e.g. `#13`,
    /// `tsk42`, `missing-slug`).
    pub target: String,
    /// Why it's invalid — human/LLM-readable, actionable.
    pub reason: String,
}

/// What a link check looks things up in: the database, the project's
/// files and its revision graph. `this_page` is the knowledge page being
/// written (its URI), which may link to itself before its row exists.
pub struct LinkWorld<'a> {
    pub conn: &'a rusqlite::Connection,
    /// The resources links may name (the running vocabulary's).
    pub resources: &'a oxplow_domain::uri::resources::ResourceRegistry,
    pub project_dir: &'a std::path::Path,
    pub graph: &'a dyn RevisionGraph,
    pub this_page: Option<&'a str>,
}

/// Check every `[[…]]` wikilink in `body`, returning one [`LinkWarning`]
/// per invalid link (empty when every link is valid). Links inside code
/// spans / fenced blocks are ignored (they're illustrative, not refs).
/// Synchronous, so a command validates inside its transaction.
pub fn check_links_in(world: &LinkWorld<'_>, body: &str) -> Vec<LinkWarning> {
    let mut out = Vec::new();
    for link in classify_wikilinks(world.resources, body) {
        match (&link.reference, &link.canonical) {
            // A resource the vocabulary knows with no typed probe here: one a
            // dataset holds (its `resolve:`)
            // is checked against it, any other is a link as it stands.
            (None, Some(canonical)) => {
                if let Some(reason) = unresolved_ref(world, canonical) {
                    out.push(LinkWarning {
                        target: link.raw.clone(),
                        reason,
                    });
                }
            }
            (None, None) => out.push(LinkWarning {
                target: link.raw.clone(),
                reason: format!(
                    "`[[{}]]` is not a recognized reference — use a task's own id \
                     as its list writes it (never the GitHub `#42` form), `[[some-id]]` for a \
                     knowledge store's page, `[[<store>:<id>]]` for another's, \
                     `[[path/to/file.rs]]` for a file, or `[[git:<sha>]]` for a commit",
                    link.raw
                ),
            }),
            (Some(reference), _) => {
                if let Some(reason) = missing_reason(world, reference) {
                    out.push(LinkWarning {
                        target: link.raw.clone(),
                        reason,
                    });
                }
            }
        }
    }
    out
}

/// What a command checks a body's links against: the project and its
/// VCS, and the database and vocabulary for a check outside a command's
/// transaction (a task's, any list's). Notes and the task
/// commands carry one.
#[derive(Clone)]
pub struct LinkDeps {
    pub project_dir: std::path::PathBuf,
    pub vcs: std::sync::Arc<dyn oxplow_domain::vcs::Vcs>,
    pub db: oxplow_db::Database,
    pub vocabulary: oxplow_domain::vocabulary::VocabularyHandle,
}

impl LinkDeps {
    /// The links in `body` that don't resolve, checked in the command's
    /// transaction — files in `thread`'s worktree, the primary checkout
    /// when it has none.
    pub fn warnings(
        &self,
        ctx: &crate::commands::TxCtx<'_>,
        body: &str,
        thread: Option<oxplow_domain::ThreadId>,
    ) -> Vec<LinkWarning> {
        self.warnings_tx(ctx.conn, &ctx.events.vocabulary.resources, body, thread)
    }

    fn warnings_tx(
        &self,
        conn: &rusqlite::Connection,
        resources: &oxplow_domain::uri::resources::ResourceRegistry,
        body: &str,
        thread: Option<oxplow_domain::ThreadId>,
    ) -> Vec<LinkWarning> {
        let root = thread
            .and_then(|t| worktree_of_tx(conn, t))
            .unwrap_or_else(|| self.project_dir.clone());
        let graph = self.vcs.revision_graph(&root);
        check_links_in(
            &LinkWorld {
                conn,
                resources,
                project_dir: &root,
                graph: &*graph,
                this_page: None,
            },
            body,
        )
    }
}

/// `thread`'s stream's worktree, when it has one on disk.
pub(crate) fn worktree_of_tx(
    conn: &rusqlite::Connection,
    thread: oxplow_domain::ThreadId,
) -> Option<std::path::PathBuf> {
    use rusqlite::OptionalExtension;
    conn.query_row(
        "SELECT s.worktree_path FROM threads t JOIN streams s ON s.id = t.stream_id
          WHERE t.id = ?1",
        [thread.value()],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .map(std::path::PathBuf::from)
    .filter(|p| p.is_dir())
}

/// The worktree of the thread, else the stream, a run is anchored to, when
/// it has one on disk.
pub(crate) fn worktree_of_anchors_tx(
    conn: &rusqlite::Connection,
    anchors: &oxplow_domain::events::Anchors,
) -> Option<std::path::PathBuf> {
    use rusqlite::OptionalExtension;
    if let Some(thread) = anchors.thread_id {
        if let Some(root) = worktree_of_tx(conn, thread) {
            return Some(root);
        }
    }
    let stream = anchors.stream_id?;
    conn.query_row(
        "SELECT worktree_path FROM streams WHERE id = ?1",
        [stream.value()],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .map(std::path::PathBuf::from)
    .filter(|p| p.is_dir())
}

/// [`check_links_in`] against a project's database and VCS, for a command
/// run outside the bus's transaction. Files are looked for under `root`
/// (the checkout the caller works in); `this_page` is a page that may link
/// to itself. A database error is an error, never a pass.
pub async fn check_links_at(
    db: &oxplow_db::Database,
    vocabulary: &oxplow_domain::vocabulary::VocabularyHandle,
    root: &std::path::Path,
    vcs: &dyn oxplow_domain::vcs::Vcs,
    body: &str,
    this_page: Option<&str>,
) -> Result<Vec<LinkWarning>, oxplow_domain::DomainError> {
    let root = root.to_path_buf();
    let graph = vcs.revision_graph(&root);
    let body = body.to_string();
    let this_page = this_page.map(str::to_string);
    let vocabulary = vocabulary.current();
    db.read(move |conn| {
        Ok(check_links_in(
            &LinkWorld {
                conn,
                resources: &vocabulary.resources,
                project_dir: &root,
                graph: &*graph,
                this_page: this_page.as_deref(),
            },
            &body,
        ))
    })
    .await
}

fn exists(conn: &rusqlite::Connection, sql: &str, param: &dyn rusqlite::ToSql) -> bool {
    conn.query_row(sql, [param], |_| Ok(()))
        .map(|()| true)
        .unwrap_or(false)
}

/// `Some(reason)` when `canonical` is of a resource whose `resolve`
/// dataset has no row for it (by its `ref` column). A resource with no
/// `resolve` dataset, or one that can't be read, isn't probed.
fn unresolved_ref(
    world: &LinkWorld<'_>,
    canonical: &oxplow_domain::uri::OxplowUri,
) -> Option<String> {
    use rusqlite::OptionalExtension;
    let resolve = world.resources.get(canonical.resource())?.resolve.clone()?;
    let at = canonical.identity();
    let found = world
        .conn
        .query_row(
            &format!(
                "SELECT 1 FROM \"{}\" WHERE uri = ?1",
                resolve.replace('"', "")
            ),
            [&at],
            |_| Ok(()),
        )
        .optional();
    match found {
        Ok(None) => Some(format!("`{at}` does not exist (no row in `{resolve}`)")),
        Ok(Some(())) => None,
        // A dataset that can't be read says so; the link isn't passed.
        Err(e) => Some(format!("`{at}` could not be checked in `{resolve}`: {e}")),
    }
}

/// A project-relative path that stays in the project: not absolute, no `..`
/// (a link's path is joined onto the project's folder, and `join` of an
/// absolute path replaces it).
fn inside_project(path: &str) -> bool {
    let p = std::path::Path::new(path);
    !path.starts_with('/')
        && p.components().all(|c| {
            matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

/// `Some(reason)` when a recognized reference's object doesn't exist,
/// `None` when it resolves.
fn missing_reason(world: &LinkWorld<'_>, reference: &Reference) -> Option<String> {
    match reference {
        // A record of a shared model: through its resource's `resolve:`
        // dataset, whichever it is; a page may link to itself before its row
        // exists.
        Reference::Record {
            resource,
            store,
            id,
        } => {
            let record = oxplow_domain::uri::resources::RecordRef {
                resource: resource.clone(),
                store: store.clone(),
                id: id.clone(),
            };
            let Some(canonical) = world
                .resources
                .uri_of_record(&record)
                .and_then(|uri| oxplow_domain::uri::OxplowUri::parse(&uri).ok())
            else {
                return Some(format!("`{id}` of `{store}` is no record of `{resource}`"));
            };
            if world.this_page == Some(canonical.identity().as_str()) {
                return None;
            }
            unresolved_ref(world, &canonical)
        }
        Reference::Commit(sha) => world
            .graph
            .resolve(sha)
            .is_none()
            .then(|| format!("commit `{sha}` was not found")),
        // A file at a revision is looked for there; one on disk in
        // the worktree.
        Reference::File(detail) => match &detail.version {
            oxplow_domain::uri::RefVersion::Ref(rev) => {
                match world.graph.has_file(rev, &detail.path) {
                    Some(true) => None,
                    Some(false) => {
                        Some(format!("file `{}` does not exist at `{rev}`", detail.path))
                    }
                    None => Some(format!("revision `{rev}` was not found")),
                }
            }
            oxplow_domain::uri::RefVersion::Disk => (!inside_project(&detail.path)
                || !world.project_dir.join(&detail.path).is_file())
            .then(|| format!("file `{}` does not exist", detail.path)),
        },
        Reference::Dir(dir) => (!inside_project(dir) || !world.project_dir.join(dir).is_dir())
            .then(|| format!("directory `{dir}` does not exist")),
        Reference::Finding(id) => match id.parse::<i64>() {
            Err(_) => Some(format!("finding `{id}` is not a valid finding id")),
            Ok(fid) => (!exists(
                world.conn,
                "SELECT 1 FROM code_quality_finding WHERE id = ?1",
                &fid,
            ))
            .then(|| format!("finding `{id}` does not exist")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;

    fn git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        dir
    }

    async fn check_links(services: &Services, body: &str) -> Vec<LinkWarning> {
        check_links_at(
            &services.db,
            &services.vocabulary,
            &services.layout.project_dir,
            &*services.vcs,
            body,
            None,
        )
        .await
        .unwrap()
    }

    /// A page may link to itself before its row exists: the `this_page` it
    /// is written under passes, another page that isn't there doesn't.
    #[tokio::test]
    async fn a_page_may_link_to_itself() {
        let dir = git_repo();
        let services = Services::in_memory(dir.path()).await.unwrap();
        let me = "oxplow:oxplow/knowledge?id=me&store=oxwiki".to_string();
        let warnings = check_links_at(
            &services.db,
            &services.vocabulary,
            &services.layout.project_dir,
            &*services.vcs,
            "Me [[me]], not [[you]].",
            Some(&me),
        )
        .await
        .unwrap();
        assert_eq!(
            warnings
                .iter()
                .map(|w| w.target.as_str())
                .collect::<Vec<_>>(),
            vec!["you"],
            "{warnings:?}"
        );
    }

    /// A link to a file or folder is looked for inside the project: one that
    /// climbs out of it, or names an absolute path, is no link that resolves.
    #[tokio::test]
    async fn a_link_that_leaves_the_project_does_not_resolve() {
        let outer = tempfile::tempdir().unwrap();
        std::fs::write(outer.path().join("secret.txt"), "x").unwrap();
        std::fs::create_dir_all(outer.path().join("elsewhere")).unwrap();
        let project = outer.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let repo = git2::Repository::init(&project).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "test").unwrap();
        config.set_str("user.email", "test@example.com").unwrap();
        let services = Services::in_memory(&project).await.unwrap();
        let absolute = outer.path().join("secret.txt");
        for link in [
            "[[../secret.txt]]".to_string(),
            "[[../elsewhere/]]".to_string(),
            format!("[[{}]]", absolute.display()),
        ] {
            let warnings = check_links(&services, &link).await;
            assert_eq!(warnings.len(), 1, "{link}: {warnings:?}");
        }
    }

    #[tokio::test]
    async fn flags_unrecognized_github_style_ref() {
        let dir = git_repo();
        let services = Services::in_memory(dir.path()).await.unwrap();
        let warnings = check_links(&services, "See [[#13]] for the follow-up.").await;
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].target, "#13");
        assert!(warnings[0].reason.contains("not a recognized reference"));
    }

    /// a ref of any kind the vocabulary knows is a link. One of a
    /// kind no dataset holds (a shell page) is a link as it stands; one a
    /// dataset holds — a request, core's or an extension's — is checked
    /// against that dataset's rows.
    #[tokio::test]
    async fn accepts_refs_of_kinds_with_no_probe() {
        let dir = git_repo();
        let services = Services::in_memory(dir.path()).await.unwrap();
        let warnings = check_links(&services, "See [[page:settings]].").await;
        assert!(warnings.is_empty(), "got {warnings:?}");
        let warnings = check_links(&services, "See [[request:req1]].").await;
        assert_eq!(warnings.len(), 1, "got {warnings:?}");
        assert!(warnings[0].reason.contains("no row in `v_request`"));
        // A task is checked against the active list's items: another
        // list's isn't one.
        let warnings = check_links(&services, "See [[task:issues:ENG-12]].").await;
        assert_eq!(warnings.len(), 1, "got {warnings:?}");
    }

    #[tokio::test]
    async fn flags_missing_knowledge_page_but_not_code_fenced() {
        let dir = git_repo();
        let services = Services::in_memory(dir.path()).await.unwrap();
        // The fenced example must be ignored; only the prose link counts.
        let body = "Prose [[ghost-page]].\n\n```\n[[also-ghost]]\n```\n";
        let warnings = check_links(&services, body).await;
        assert_eq!(warnings.len(), 1, "got {warnings:?}");
        assert_eq!(warnings[0].target, "ghost-page");
        assert!(warnings[0].reason.contains("does not exist"));
    }

    #[tokio::test]
    async fn flags_missing_file() {
        let dir = git_repo();
        let services = Services::in_memory(dir.path()).await.unwrap();
        let warnings = check_links(&services, "Edited [[src/gone.rs]].").await;
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].target, "src/gone.rs");
        assert!(warnings[0].reason.contains("does not exist"));
    }

    /// a file pinned to a revision is looked for at that revision,
    /// not on disk — one since deleted is still a good link.
    #[tokio::test]
    async fn a_pinned_file_is_checked_at_its_revision() {
        let dir = git_repo();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "fn a() {}\n").unwrap();
        let repo = git2::Repository::open(dir.path()).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(std::path::Path::new("src/a.rs")).unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = repo.signature().unwrap();
        repo.commit(Some("HEAD"), &sig, &sig, "a", &tree, &[])
            .unwrap();
        std::fs::remove_file(dir.path().join("src/a.rs")).unwrap();
        let services = Services::in_memory(dir.path()).await.unwrap();
        let warnings =
            check_links(&services, "Was [[src/a.rs@HEAD]], never [[src/b.rs@HEAD]].").await;
        assert_eq!(
            warnings
                .iter()
                .map(|w| w.target.as_str())
                .collect::<Vec<_>>(),
            vec!["src/b.rs@HEAD"],
            "{warnings:?}"
        );
        assert!(warnings[0].reason.contains("at `HEAD`"), "{warnings:?}");
    }
}
