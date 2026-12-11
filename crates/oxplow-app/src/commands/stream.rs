//! Stream commands (P8.A4, `.context/commands.md`): a stream's lifecycle
//! — a new worktree (one of a branch, a new branch, or one already on
//! disk), archiving — and its
//! title and custom prompt. Creating, adopting and archiving reach the
//! VCS and the stream's capture service, so they are `External` and a
//! person's; archiving is destructive (it can remove the working copy).
//! Renaming and the prompt are `Tx` over the stream row. A stream is
//! named by ref (`oxplow:oxplow/stream?id=str1`).

use crate::commands::ops::Op;
use std::sync::Arc;

use oxplow_db::stream_store::{get_tx, upsert_tx};
use oxplow_domain::uri::build::stream_uri;
use oxplow_domain::{CommandCall, CommandError, Confirm, Stream, StreamId, StreamKind, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::thread::agent_scope;
use super::util::{bare_id, invalid, name_of, parse, schema, sql};
use super::{Handler, HandlerOutput, Invocation, TxCtx};

pub const CREATE: &str = "oxplow.stream.create";
pub const ARCHIVE: &str = "oxplow.stream.archive";
pub const RENAME: &str = "oxplow.stream.rename";
pub const SET_PROMPT: &str = "oxplow.stream.set_prompt";

// No docs on the variants: a documented variant is a `oneOf` of
// constants in the schema, and a plain `enum` is what a form draws as a
// select.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StreamSource {
    Existing,
    New,
    Worktree,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInput {
    /// The stream's name; its worktree's folder is made from it. Left out,
    /// it is named for what it starts from: its branch (a remote one without
    /// its remote), its new branch, or its worktree's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Where its worktree comes from: `existing` (a branch that exists),
    /// `new` (a new branch forked from a start point) or `worktree` (one
    /// already on disk, adopted as it is: a person's).
    pub source: StreamSource,
    /// `source: existing`: the branch to put the stream on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_branch: Option<String>,
    /// `source: new`: the branch to create for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_branch: Option<String>,
    /// `source: new`: the branch or revision it forks from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_point: Option<String>,
    /// `source: worktree`: the path of an existing worktree of this
    /// repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchiveInput {
    /// The stream (`str2`).
    pub stream: String,
    /// Also remove its working copy from disk.
    #[serde(default)]
    pub delete_worktree: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenameInput {
    /// The stream (`str1`).
    pub stream: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetPromptInput {
    /// The stream (`str1`).
    pub stream: String,
    /// Appended to every agent prompt in this stream; empty (or only
    /// whitespace) or absent clears it.
    #[schemars(extend("contentMediaType" = "text/markdown"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

/// What the `External` stream commands reach: the stream service (the VCS
/// and the rows), the capture registry, and what an archive cleans up.
#[derive(Clone)]
pub struct StreamDeps {
    pub streams: oxplow_session::StreamService,
    pub snapshot_captures: crate::snapshot_capture_registry::SnapshotCaptureRegistry,
    /// Each stream's one watch, which starts and stops with it.
    pub stream_watches: crate::stream_watch::StreamWatchRegistry,
    pub ref_moves: crate::ref_moves::RefMoves,
    pub threads: Arc<oxplow_db::SqliteThreadStore>,
    pub sessions: Arc<oxplow_db::SqliteAgentSessionStore>,
    pub processes: crate::agent_sessions::SessionProcesses,
    pub log: Arc<oxplow_db::SqliteEventLogStore>,
    /// What each session's terminal last wrote: an agent that writes runs.
    pub output: crate::output_activity::OutputActivity,
    pub search: Arc<oxplow_db::SqliteSearchStore>,
    pub worktrees: Arc<crate::worktrees::WorktreeRouter>,
    pub db: oxplow_db::Database,
    /// A stream's terminals close with it: their shells end, their rows go.
    pub terminals: Arc<oxplow_db::SqliteTerminalStore>,
    pub terminal_sessions: crate::terminal_sessions::TerminalSessionRegistry,
}

fn session(e: oxplow_session::SessionError) -> CommandError {
    use oxplow_session::SessionError as E;
    match e {
        E::DuplicateWorktreeSlug(_) => invalid("/title", e.to_string()),
        E::AlreadyArchived(_) | E::UncommittedWork(_) => invalid("/stream", e.to_string()),
        E::NoSuchBranch(_) | E::BranchInUse { .. } => invalid("/existing_branch", e.to_string()),
        E::BranchExists(_) | E::BadBranchName(_) => invalid("/new_branch", e.to_string()),
        E::UnknownRevision(_) => invalid("/start_point", e.to_string()),
        E::Storage(oxplow_domain::DomainError::NotFound) => invalid("/stream", "no such stream"),
        other => CommandError::Failed {
            message: other.to_string(),
        },
    }
}

fn load(ctx: &TxCtx<'_>, id: StreamId) -> Result<Stream, CommandError> {
    get_tx(ctx.conn, id)
        .map_err(sql)?
        .filter(|s| s.archived_at.is_none())
        .ok_or_else(|| invalid("/stream", format!("no stream `{}`", stream_uri(id))))
}

fn result(stream: &Stream) -> HandlerOutput {
    HandlerOutput {
        result: serde_json::to_value(stream).expect("a stream serializes"),
        ..HandlerOutput::default()
    }
}

/// A new stream's watch starts, and its capture with it, so its edits land in
/// snapshots and reach the UI.
fn start_capture(deps: &StreamDeps, stream: &Stream) {
    deps.stream_watches.register(stream);
}

/// A folder name for a stream titled `title`: lowercase words joined by
/// hyphens, accents dropped; a title with no words gets a stamp. The
/// slug is fixed when the worktree is made, so it stays conservative.
fn slug_of(title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars().flat_map(char::to_lowercase) {
        // Latin letters with a mark (é, ü) fold to their base letter.
        let c = match c {
            'à'..='å' => 'a',
            'ç' => 'c',
            'è'..='ë' => 'e',
            'ì'..='ï' => 'i',
            'ñ' => 'n',
            'ò'..='ö' => 'o',
            'ù'..='ü' => 'u',
            'ý' | 'ÿ' => 'y',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-').to_string();
    if slug.is_empty() {
        format!("stream-{}", Timestamp::now().unix_ms())
    } else {
        slug
    }
}

/// `stream.create { title, source, … }` — a stream on a worktree: of an
/// existing branch (local, or remote-tracking as `origin/foo`; one already
/// in a working copy no stream uses adopts that copy), of a new one forked
/// from any revision, or adopted from disk. Each source names the fields it needs. The worktree's folder
/// comes from the title. Anyone's: agents set up parallel work too.
/// It reaches the VCS and starts the stream's capture service.
pub fn create_op(deps: StreamDeps) -> Op {
    Op::new(
        "worktrees.write",
        "create",
        schema::<CreateInput>(),
        false,
        Handler::External(Arc::new(move |_: Invocation, input| {
            let deps = deps.clone();
            Box::pin(async move {
                let input: CreateInput = parse(input)?;
                let need = |value: &Option<String>, field: &str| -> Result<String, CommandError> {
                    value
                        .as_deref()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| {
                            invalid(
                                &format!("/{field}"),
                                format!("`source: {}` needs `{field}`", source_name(input.source)),
                            )
                        })
                };
                let given = input
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .map(str::to_string);
                let stream = match input.source {
                    StreamSource::Existing => {
                        let branch = need(&input.existing_branch, "existing_branch")?;
                        let title = match given {
                            Some(t) => t,
                            None => {
                                deps.streams
                                    .branch_to_check_out(&branch)
                                    .await
                                    .map_err(session)?
                                    .0
                            }
                        };
                        deps.streams
                            .create_on_branch(&slug_of(&title), title, &branch)
                            .await
                    }
                    StreamSource::New => {
                        let branch = need(&input.new_branch, "new_branch")?;
                        let from = need(&input.start_point, "start_point")?;
                        let title = given.unwrap_or_else(|| branch.clone());
                        deps.streams
                            .create_on_new_branch(&slug_of(&title), title, &branch, &from)
                            .await
                    }
                    StreamSource::Worktree => {
                        let path = std::path::PathBuf::from(need(&input.worktree, "worktree")?);
                        let title = given.unwrap_or_else(|| {
                            path.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.to_string_lossy().into_owned())
                        });
                        deps.streams.adopt_worktree(path, title).await
                    }
                }
                .map_err(session)?;
                start_capture(&deps, &stream);
                // No ref moved, but a branch now has a stream: the branch
                // list (`v_branch.stream_id`) is read again.
                deps.ref_moves.moved(stream.id);
                Ok(result(&stream))
            })
        })),
    )
}

fn source_name(source: StreamSource) -> &'static str {
    match source {
        StreamSource::Existing => "existing",
        StreamSource::New => "new",
        StreamSource::Worktree => "worktree",
    }
}

/// Archive `stream`, whose `threads` these are, whoever decided it: its
/// sessions, their processes and its terminals end, and its rows are
/// archived, its working copy gone with `delete_worktree`. What to log of it
/// (`stream.archived`, from `source`).
async fn archive(
    deps: &StreamDeps,
    stream: &Stream,
    threads: &[oxplow_domain::Thread],
    delete_worktree: bool,
    source: String,
) -> Result<oxplow_domain::Envelope, CommandError> {
    let id = stream.id;
    // Its threads' agent sessions close, and their processes stop
    // before the working copy goes.
    for t in threads {
        let closed = deps
            .sessions
            .close_for_thread(
                t.id,
                oxplow_domain::agent_session::SessionCloseReason::StreamArchived,
            )
            .await?;
        for session in closed {
            deps.processes.kill(session);
        }
    }
    // Its terminals' shells end with their rows, before the
    // working copy they run in goes.
    for terminal in deps.terminals.for_stream(id).await? {
        deps.terminal_sessions
            .close_key(&crate::terminal_sessions::terminal_key(terminal.id))
            .await;
    }
    deps.db
        .transaction(move |tx| {
            for terminal in oxplow_db::terminal_store::for_stream_tx(tx, id)? {
                oxplow_db::terminal_store::delete_tx(tx, terminal.id)?;
            }
            Ok(())
        })
        .await?;
    // Its threads' tasks go back to nobody: bundled reacts to the
    // `stream.archived` event below.
    let thread_uris: Vec<String> = threads
        .iter()
        .map(|t| oxplow_domain::uri::build::thread_uri(t.id))
        .collect();
    let archived =
        oxplow_domain::events::Envelope::typed::<oxplow_domain::events::schema::StreamArchived>(
            source,
            &oxplow_domain::events::schema::StreamArchivedV1 {
                stream: id.to_string(),
                threads: threads.iter().map(|t| t.id.to_string()).collect(),
            },
        )
        .with_subject(
            std::iter::once(oxplow_domain::uri::build::stream_uri(id))
                .chain(thread_uris.iter().cloned())
                .collect::<Vec<String>>(),
        );
    // Before the worktree goes: its deletion is no one's surprise.
    deps.stream_watches.unregister(&id);
    deps.streams
        .archive_stream(&id, delete_worktree)
        .await
        .map_err(session)?;
    // Its branch has no stream now: the branch list, the
    // repository's, is read again. Said of the primary: what
    // follows a stream's moves must never look for this one.
    let streams = deps.streams.list_streams().await.unwrap_or_default();
    if let Some(primary) = streams.iter().find(|s| s.kind == StreamKind::Primary) {
        deps.ref_moves.moved(primary.id);
    }
    // Its files leave the search index; nothing routes to it.
    if let Err(e) = deps.search.purge_stream_files(&id.to_string()).await {
        tracing::warn!(error = %e, stream = %id, "purging an archived stream's search rows failed");
    }
    deps.worktrees.forget(&id).await;
    deps.snapshot_captures.unregister(&id);
    Ok(archived)
}

/// Archive a stream whose folder was deleted, unasked: there is nothing left
/// to keep or to run in.
pub(crate) async fn archive_gone(svc: &crate::Services, id: StreamId) -> Result<(), CommandError> {
    use oxplow_domain::stores::ThreadStore as _;
    let deps = &svc.stream_deps;
    let stream = deps.streams.archivable(&id).await.map_err(session)?;
    let threads = deps.threads.list_for_stream(&id).await?;
    let source = oxplow_domain::Actor::System.source();
    let archived = archive(deps, &stream, &threads, true, source).await?;
    svc.event_log_store.append(archived).await?;
    svc.event_pump.wake();
    Ok(())
}

/// `stream.archive { stream, delete_worktree? }`: refused while an agent
/// runs in one of its threads; its threads go with it — their agent
/// sessions close
/// (`stream_archived`) and their processes stop — and its working copy
/// when asked.
/// Destructive: a person confirms it.
pub fn archive_op(deps: StreamDeps) -> Op {
    Op::new(
        "worktrees.write",
        "archive",
        schema::<ArchiveInput>(),
        false,
        Handler::External(Arc::new(move |invocation: Invocation, input| {
            let deps = deps.clone();
            Box::pin(async move {
                use crate::agent_status_derive::session_status;
                use oxplow_domain::stores::{AgentSessionStore as _, ThreadStore as _};
                let input: ArchiveInput = parse(input)?;
                let id = bare_id(
                    &input.stream,
                    oxplow_domain::uri::resources::STREAM,
                    "/stream",
                )?;
                // Refused before anything changes: nothing below runs for a
                // stream that can't be archived.
                let stream = deps.streams.archivable(&id).await.map_err(session)?;
                if input.delete_worktree {
                    deps.streams.removable(&stream).await.map_err(session)?;
                }
                // Running as the rail shows it: derived from what it logged
                // and wrote, so an agent that died mid-turn doesn't pin it.
                // One whose folder is gone has nothing left to run in.
                let gone = !std::path::Path::new(&stream.worktree_path).exists();
                let threads = deps.threads.list_for_stream(&id).await?;
                let now = Timestamp::now();
                for t in threads.iter().filter(|_| !gone) {
                    // Each open session, and what no session claims.
                    let sessions = deps.sessions.list_open_for_thread(&t.id).await?;
                    let slots = sessions.iter().map(|s| Some(s.id)).chain([None]);
                    for slot in slots {
                        if session_status(&deps.log, &deps.output, t.id, slot, now).await?
                            == oxplow_domain::AgentStatusState::Running
                        {
                            return Err(invalid(
                                "/stream",
                                "an agent is still running in one of this stream's threads",
                            ));
                        }
                    }
                }
                let source = invocation.actor().source();
                let archived =
                    archive(&deps, &stream, &threads, input.delete_worktree, source).await?;
                let events = vec![archived];
                Ok(HandlerOutput {
                    result: json!({ "stream": input.stream, "archived": true }),
                    events,
                    ..HandlerOutput::default()
                })
            })
        })),
    )
    .confirm_at_least(Confirm::Destructive)
}

/// `stream.rename { stream, title }`; an agent renames only its own
/// stream. Undone by renaming it back.
pub fn rename_op() -> Op {
    Op::new(
        "streams.write",
        "rename",
        schema::<RenameInput>(),
        true,
        Handler::Tx(Arc::new(|ctx: &TxCtx<'_>, input| {
            let input: RenameInput = parse(input)?;
            let id = bare_id(
                &input.stream,
                oxplow_domain::uri::resources::STREAM,
                "/stream",
            )?;
            if let Some((_, own)) = agent_scope(ctx)? {
                if own != id {
                    return Err(CommandError::Denied {
                        reason: format!(
                            "an agent renames only its own stream (`{}`)",
                            stream_uri(own)
                        ),
                    });
                }
            }
            let mut stream = load(ctx, id)?;
            let title = name_of(&input.title, "a stream")?;
            let before = std::mem::replace(&mut stream.title, title);
            stream.updated_at = Timestamp::now();
            upsert_tx(ctx.conn, &stream).map_err(sql)?;
            Ok(HandlerOutput {
                inverse: Some(CommandCall {
                    name: RENAME.into(),
                    input: json!({ "stream": input.stream, "title": before }),
                }),
                ..result(&stream)
            })
        })),
    )
}

/// `stream.set_prompt { stream, prompt? }` — a person's: it steers every
/// agent in the stream. Undone by setting it back.
pub fn set_prompt_op() -> Op {
    Op::new(
        "streams.write",
        "set_prompt",
        schema::<SetPromptInput>(),
        true,
        Handler::Tx(Arc::new(|ctx: &TxCtx<'_>, input| {
            let input: SetPromptInput = parse(input)?;
            let mut stream = load(
                ctx,
                bare_id(
                    &input.stream,
                    oxplow_domain::uri::resources::STREAM,
                    "/stream",
                )?,
            )?;
            let before = std::mem::replace(
                &mut stream.custom_prompt,
                input.prompt.filter(|p| !p.trim().is_empty()),
            );
            stream.updated_at = Timestamp::now();
            upsert_tx(ctx.conn, &stream).map_err(sql)?;
            Ok(HandlerOutput {
                inverse: Some(CommandCall {
                    name: SET_PROMPT.into(),
                    input: json!({ "stream": input.stream, "prompt": before }),
                }),
                ..result(&stream)
            })
        })),
    )
}

/// The stream commands, for the bus.
pub fn ops(deps: StreamDeps) -> Vec<Op> {
    vec![
        create_op(deps.clone()),
        archive_op(deps),
        rename_op(),
        set_prompt_op(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::{services_with_thread, ThreadFixture};
    use oxplow_domain::stores::StreamStore as _;
    use oxplow_domain::Actor;

    async fn primary(fx: &ThreadFixture) -> Stream {
        fx.svc.stream_store.primary().await.unwrap().unwrap()
    }

    fn agent(fx: &ThreadFixture) -> Actor {
        Actor::Agent {
            session_id: None,
            thread_id: Some(fx.thread),
            stream_id: None,
        }
    }

    #[tokio::test]
    async fn a_blank_title_is_refused() {
        let fx = services_with_thread().await;
        let stream = primary(&fx).await;
        let input = json!({ "stream": stream.id.to_string(), "title": " " });
        let run = fx.svc.commands.run(&Actor::Human, RENAME, input, false);
        let err = run.await.unwrap_err();
        assert!(err.to_string().contains("blank"), "{err}");
        assert_eq!(primary(&fx).await.title, stream.title);
    }

    /// Renaming undoes to the old title; an agent renames and sets the
    /// prompt too.
    #[tokio::test]
    async fn rename_undoes_and_the_prompt_is_set() {
        let fx = services_with_thread().await;
        let s = primary(&fx).await;
        let r = s.id.to_string();
        let out = fx
            .svc
            .commands
            .run(
                &agent(&fx),
                RENAME,
                json!({ "stream": r, "title": "Renamed" }),
                false,
            )
            .await
            .unwrap();
        assert_eq!(primary(&fx).await.title, "Renamed");
        fx.svc
            .commands
            .undo(&Actor::Human, out.command_run_id.unwrap(), false)
            .await
            .unwrap();
        assert_eq!(primary(&fx).await.title, s.title);

        fx.svc
            .commands
            .run(
                &agent(&fx),
                SET_PROMPT,
                json!({ "stream": r, "prompt": "x" }),
                false,
            )
            .await
            .unwrap();
        assert_eq!(primary(&fx).await.custom_prompt.as_deref(), Some("x"));
        fx.svc
            .commands
            .run(
                &Actor::Human,
                SET_PROMPT,
                json!({ "stream": r, "prompt": "be brief" }),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            primary(&fx).await.custom_prompt.as_deref(),
            Some("be brief")
        );
        // A prompt that is only whitespace clears it, from any caller.
        fx.svc
            .commands
            .run(
                &Actor::Human,
                SET_PROMPT,
                json!({ "stream": r, "prompt": "  \n\t " }),
                false,
            )
            .await
            .unwrap();
        assert_eq!(primary(&fx).await.custom_prompt, None);
    }

    /// Archiving is destructive: a person is asked first; an agent is not
    /// asked. The primary stream can't be archived by either.
    #[tokio::test]
    async fn archiving_asks_a_person_first() {
        let fx = crate::test_fixtures::services_with_thread().await;
        let r = primary(&fx).await.id.to_string();
        let err = fx
            .svc
            .commands
            .run(&Actor::Human, ARCHIVE, json!({ "stream": r }), false)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, CommandError::NeedsConfirmation { preview } if preview.destructive),
            "{err:?}"
        );
        let err = fx
            .svc
            .commands
            .run(&agent(&fx), ARCHIVE, json!({ "stream": r }), false)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("primary"), "{err}");
        let err = fx
            .svc
            .commands
            .run(&Actor::Human, ARCHIVE, json!({ "stream": r }), true)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("primary"), "{err}");
        assert!(primary(&fx).await.archived_at.is_none());
    }

    async fn main_branch(fx: &ThreadFixture) -> String {
        let root = fx.svc.layout.project_dir.clone();
        fx.svc.vcs.head(&root).await.unwrap().branch.unwrap()
    }

    /// A stream is created from a branch: a new one forked from a start
    /// point, or one that exists. Its worktree folder is the title's slug,
    /// worked out here and not by the caller.
    #[tokio::test]
    async fn a_stream_is_created_from_a_new_or_an_existing_branch() {
        let fx = services_with_thread().await;
        let main = main_branch(&fx).await;
        let out = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                CREATE,
                json!({ "title": "Side Work!", "source": "new", "new_branch": "side-work", "start_point": main }),
                false,
            )
            .await
            .unwrap();
        let made = serde_json::from_value::<Stream>(out.result).unwrap();
        assert_eq!(
            (made.title.as_str(), made.branch.as_str()),
            ("Side Work!", "side-work")
        );
        assert!(
            made.worktree_path.ends_with("-side-work"),
            "{}",
            made.worktree_path
        );

        let root = fx.svc.layout.project_dir.clone();
        let git = std::process::Command::new("git")
            .args(["branch", "feature"])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(git.success());
        let out = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                CREATE,
                json!({ "title": "Feature", "source": "existing", "existing_branch": "feature" }),
                false,
            )
            .await
            .unwrap();
        let made = serde_json::from_value::<Stream>(out.result).unwrap();
        assert_eq!(made.branch, "feature");
        assert_eq!(made.branch_source, "feature");
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    async fn create(fx: &ThreadFixture, input: serde_json::Value) -> Result<Stream, CommandError> {
        fx.svc
            .commands
            .run(&Actor::Human, CREATE, input, false)
            .await
            .map(|out| serde_json::from_value::<Stream>(out.result).unwrap())
    }

    fn refused_at(result: Result<Stream, CommandError>, field: &str) -> String {
        match result {
            Err(CommandError::Invalid {
                field: Some(f),
                message,
            }) if f == field => message,
            other => panic!("expected a refusal at {field}: {other:?}"),
        }
    }

    /// A remote-tracking branch with no local copy starts a stream on a
    /// local branch of its name that tracks it, never on a local branch
    /// named `origin/…`.
    #[tokio::test]
    async fn a_remote_branch_starts_a_stream_on_a_local_branch_that_tracks_it() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let origin = tempfile::tempdir().unwrap();
        git(origin.path(), &["init", "-q", "--bare"]);
        git(
            &root,
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git(
            &root,
            &["push", "-q", "origin", "HEAD:refs/heads/remote-only"],
        );
        git(&root, &["fetch", "-q", "origin"]);
        let made = create(
            &fx,
            json!({ "title": "Remote only", "source": "existing", "existing_branch": "origin/remote-only" }),
        )
        .await
        .unwrap();
        assert_eq!(made.branch, "remote-only");
        assert_eq!(
            git(
                &root,
                &["rev-parse", "--abbrev-ref", "remote-only@{upstream}"]
            ),
            "origin/remote-only"
        );
        // A new branch started from a remote branch is new work: it tracks
        // nothing, whatever git's autoSetupMerge would do.
        create(
            &fx,
            json!({ "title": "Side", "source": "new", "new_branch": "side", "start_point": "origin/remote-only" }),
        )
        .await
        .unwrap();
        let upstream = std::process::Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "side@{upstream}"])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(!upstream.status.success(), "{upstream:?}");

        // A remote whose name has a `/`: its branch `forked` is checked out
        // as `forked`, not `fork/forked`.
        git(
            &root,
            &[
                "remote",
                "add",
                "team/fork",
                origin.path().to_str().unwrap(),
            ],
        );
        git(
            &root,
            &["push", "-q", "team/fork", "HEAD:refs/heads/forked"],
        );
        git(&root, &["fetch", "-q", "team/fork"]);
        let made = create(
            &fx,
            json!({ "title": "Forked", "source": "existing", "existing_branch": "team/fork/forked" }),
        )
        .await
        .unwrap();
        assert_eq!(made.branch, "forked");
        assert_eq!(
            git(&root, &["rev-parse", "--abbrev-ref", "forked@{upstream}"]),
            "team/fork/forked"
        );

        // A remote's HEAD points at a branch and is none: refused at the
        // field, before git runs.
        git(
            &root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/remote-only",
            ],
        );
        let message = refused_at(
            create(
                &fx,
                json!({ "title": "Head", "source": "existing", "existing_branch": "origin/HEAD" }),
            )
            .await,
            "/existing_branch",
        );
        assert!(message.contains("origin/HEAD"), "{message}");
    }

    /// A branch git still lists in a working copy whose folder is gone: the
    /// stale record is pruned and the stream gets a new working copy, never
    /// one on a folder that isn't there.
    #[tokio::test]
    async fn a_branch_in_a_deleted_worktree_gets_a_new_one() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let gone = root.join(format!(
            "../{}-gone",
            root.file_name().unwrap().to_string_lossy()
        ));
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "gone",
                gone.to_str().unwrap(),
            ],
        );
        std::fs::remove_dir_all(&gone).unwrap();
        let made = create(
            &fx,
            json!({ "title": "Back again", "source": "existing", "existing_branch": "gone" }),
        )
        .await
        .unwrap();
        assert_eq!(made.branch, "gone");
        assert!(
            std::path::Path::new(&made.worktree_path).exists(),
            "{}",
            made.worktree_path
        );
        assert!(
            made.worktree_path.ends_with("-back-again"),
            "{}",
            made.worktree_path
        );
    }

    /// A name whose folder another stream already has is refused at the
    /// name, never answered with that other stream.
    #[tokio::test]
    async fn a_name_whose_folder_a_stream_has_is_refused() {
        let fx = services_with_thread().await;
        let main = main_branch(&fx).await;
        create(
            &fx,
            json!({ "title": "Fix", "source": "new", "new_branch": "fix-login", "start_point": main }),
        )
        .await
        .unwrap();
        let message = refused_at(
            create(&fx, json!({ "title": "Fix", "source": "new", "new_branch": "fix", "start_point": main })).await,
            "/title",
        );
        assert!(message.contains("fix"), "{message}");
    }

    /// A branch already checked out in a working copy no stream uses: the
    /// stream is that working copy, adopted (git keeps a branch in one).
    #[tokio::test]
    async fn a_branch_in_a_worktree_no_stream_uses_adopts_that_worktree() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let loose = root.join(format!(
            "../{}-loose",
            root.file_name().unwrap().to_string_lossy()
        ));
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "loose",
                loose.to_str().unwrap(),
            ],
        );
        let made = create(
            &fx,
            json!({ "title": "Loose", "source": "existing", "existing_branch": "loose" }),
        )
        .await
        .unwrap();
        let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap();
        assert_eq!(
            canon(std::path::Path::new(&made.worktree_path)),
            canon(&loose)
        );
        assert_eq!(made.branch, "loose");
        // Named another way (through a link, with a slash at its end), it is
        // the same working copy: its stream answers, no second one is made.
        let link = root.join("to-loose");
        std::os::unix::fs::symlink(&loose, &link).unwrap();
        for spelled in [format!("{}/", loose.display()), link.display().to_string()] {
            let again = create(
                &fx,
                json!({ "title": "Again", "source": "worktree", "worktree": spelled }),
            )
            .await
            .unwrap();
            assert_eq!(again.id, made.id, "{spelled}");
        }
    }

    /// A branch git can't put in a new working copy is refused at the
    /// field, saying why: one the main working copy or a stream has out,
    /// and one that doesn't exist.
    #[tokio::test]
    async fn a_branch_in_use_or_unknown_is_refused_at_its_field() {
        let fx = services_with_thread().await;
        let main = main_branch(&fx).await;
        let message = refused_at(
            create(
                &fx,
                json!({ "title": "Main", "source": "existing", "existing_branch": main }),
            )
            .await,
            "/existing_branch",
        );
        assert!(message.contains("checked out"), "{message}");
        create(
            &fx,
            json!({ "title": "Taken", "source": "new", "new_branch": "taken", "start_point": main }),
        )
        .await
        .unwrap();
        let message = refused_at(
            create(
                &fx,
                json!({ "title": "Taken again", "source": "existing", "existing_branch": "taken" }),
            )
            .await,
            "/existing_branch",
        );
        assert!(message.contains("Taken"), "{message}");
        let message = refused_at(
            create(
                &fx,
                json!({ "title": "Nope", "source": "existing", "existing_branch": "nope" }),
            )
            .await,
            "/existing_branch",
        );
        assert!(message.contains("nope"), "{message}");
    }

    /// A new branch starts from any revision git resolves (a tag here); one
    /// it can't is refused at `start_point`, and a name that is already a
    /// branch at `new_branch`, before git runs.
    #[tokio::test]
    async fn a_new_branch_starts_from_any_revision_and_needs_a_new_name() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let main = main_branch(&fx).await;
        git(&root, &["tag", "v1"]);
        let made = create(
            &fx,
            json!({ "title": "From tag", "source": "new", "new_branch": "from-tag", "start_point": "v1" }),
        )
        .await
        .unwrap();
        assert_eq!(made.branch, "from-tag");
        refused_at(
            create(&fx, json!({ "title": "Bad", "source": "new", "new_branch": "bad", "start_point": "no-such-rev" }))
                .await,
            "/start_point",
        );
        refused_at(
            create(&fx, json!({ "title": "Again", "source": "new", "new_branch": "from-tag", "start_point": main }))
                .await,
            "/new_branch",
        );
        refused_at(
            create(&fx, json!({ "title": "Dash", "source": "new", "new_branch": "-x", "start_point": main })).await,
            "/new_branch",
        );
    }

    /// Creating a stream and archiving one move no ref, but they change which
    /// stream has which branch (`v_branch.stream_id`): each says its refs
    /// moved, so the branch list is read again.
    #[tokio::test]
    async fn creating_and_archiving_a_stream_say_its_refs_moved() {
        let fx = services_with_thread().await;
        let main = main_branch(&fx).await;
        let mut moves = fx.svc.ref_moves.subscribe();
        let made = create(
            &fx,
            json!({ "title": "Moved", "source": "new", "new_branch": "moved", "start_point": main }),
        )
        .await
        .unwrap();
        let heard = |m: Option<crate::ref_moves::Moved>| m.is_some_and(|m| m.may_concern(made.id));
        let any = |m: Option<crate::ref_moves::Moved>| m.is_some();
        assert!(heard(
            tokio::time::timeout(std::time::Duration::from_secs(5), moves.recv())
                .await
                .ok()
                .flatten()
        ));
        fx.svc
            .commands
            .run(
                &Actor::Human,
                ARCHIVE,
                json!({ "stream": made.id.to_string(), "delete_worktree": true }),
                true,
            )
            .await
            .unwrap();
        assert!(any(tokio::time::timeout(
            std::time::Duration::from_secs(5),
            moves.recv()
        )
        .await
        .ok()
        .flatten()));
    }

    async fn made_stream(fx: &ThreadFixture, name: &str) -> oxplow_domain::Stream {
        let main = main_branch(fx).await;
        create(
            fx,
            json!({ "title": name, "source": "new", "new_branch": name, "start_point": main }),
        )
        .await
        .unwrap()
    }

    async fn archive(
        fx: &ThreadFixture,
        stream: &oxplow_domain::Stream,
        delete_worktree: bool,
    ) -> Result<oxplow_domain::CommandOutcome, CommandError> {
        fx.svc
            .commands
            .run(
                &Actor::Human,
                ARCHIVE,
                json!({ "stream": stream.id.to_string(), "delete_worktree": delete_worktree }),
                true,
            )
            .await
    }

    /// A stream archived once is archived: asking again is refused, and
    /// logs no second `stream.archived`.
    #[tokio::test]
    async fn a_stream_is_archived_once() {
        let fx = services_with_thread().await;
        let made = made_stream(&fx, "twice").await;
        archive(&fx, &made, false).await.unwrap();
        let err = archive(&fx, &made, false).await.unwrap_err();
        assert!(err.to_string().contains("already archived"), "{err}");
    }

    /// An archived stream's language servers end with it.
    #[tokio::test]
    async fn archiving_a_stream_ends_its_language_servers() {
        let fx = services_with_thread().await;
        let made = made_stream(&fx, "served").await;
        let id = made.id.to_string();
        fx.svc
            .lsp_sessions
            .install_for_tests(crate::lsp_fake::config("fake", &[]));
        fx.svc
            .lsp_sessions
            .ensure(&id, "fake", std::env::temp_dir())
            .await
            .unwrap();
        assert!(fx.svc.lsp_sessions.is_running(&id, "fake").await);
        archive(&fx, &made, false).await.unwrap();
        assert!(!fx.svc.lsp_sessions.is_running(&id, "fake").await);
    }

    /// Two archives of one stream at once: one wins.
    #[tokio::test(flavor = "multi_thread")]
    async fn two_archives_at_once_run_one() {
        let fx = services_with_thread().await;
        let made = made_stream(&fx, "race").await;
        let (a, b) = tokio::join!(archive(&fx, &made, true), archive(&fx, &made, true));
        assert_eq!(
            [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
            1,
            "{a:?} {b:?}"
        );
    }

    /// Removing a working copy that holds uncommitted work is refused; its
    /// files stay, and so does the stream.
    #[tokio::test]
    async fn a_working_copy_with_uncommitted_work_is_not_removed() {
        let fx = services_with_thread().await;
        let made = made_stream(&fx, "dirty").await;
        let file = std::path::Path::new(&made.worktree_path).join("work.txt");
        std::fs::write(&file, "mine").unwrap();
        let id = made.id.to_string();
        let servers = &fx.svc.lsp_sessions;
        servers.install_for_tests(crate::lsp_fake::config("fake", &[]));
        servers
            .ensure(&id, "fake", std::env::temp_dir())
            .await
            .unwrap();
        let err = archive(&fx, &made, true).await.unwrap_err();
        assert!(err.to_string().contains("uncommitted"), "{err}");
        assert!(file.exists());
        assert!(
            servers.is_running(&id, "fake").await,
            "a refused archive changes nothing"
        );
        // Archiving without removing it is fine.
        archive(&fx, &made, false).await.unwrap();
        assert!(file.exists());
    }

    /// Archiving never deletes the stream's branch, with its working copy
    /// removed or not.
    #[tokio::test]
    async fn archiving_keeps_the_streams_branch() {
        let fx = services_with_thread().await;
        let made = made_stream(&fx, "keeps").await;
        archive(&fx, &made, true).await.unwrap();
        let repo = git2::Repository::open(&fx.svc.layout.project_dir).unwrap();
        assert!(repo.find_branch("keeps", git2::BranchType::Local).is_ok());
        assert!(!std::path::Path::new(&made.worktree_path).exists());
    }

    /// A stream given no name is named for what it starts from: its branch
    /// (a remote one without its remote), its new branch, or its worktree's
    /// folder.
    #[tokio::test]
    async fn a_stream_with_no_name_is_named_for_what_it_starts_from() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let main = main_branch(&fx).await;
        let origin = tempfile::tempdir().unwrap();
        git(origin.path(), &["init", "-q", "--bare"]);
        git(
            &root,
            &["remote", "add", "origin", origin.path().to_str().unwrap()],
        );
        git(&root, &["push", "-q", "origin", "HEAD:refs/heads/theirs"]);
        git(&root, &["fetch", "-q", "origin"]);
        let made = create(
            &fx,
            json!({ "source": "existing", "existing_branch": "origin/theirs" }),
        )
        .await
        .unwrap();
        assert_eq!(
            (made.title.as_str(), made.branch.as_str()),
            ("theirs", "theirs")
        );
        let made = create(
            &fx,
            json!({ "source": "new", "new_branch": "fresh", "start_point": main }),
        )
        .await
        .unwrap();
        assert_eq!(made.title, "fresh");
        let loose = root.join(format!(
            "../{}-loose-one",
            root.file_name().unwrap().to_string_lossy()
        ));
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "loose-one",
                loose.to_str().unwrap(),
            ],
        );
        let made = create(
            &fx,
            json!({ "source": "worktree", "worktree": loose.to_str().unwrap(), "title": "  " }),
        )
        .await
        .unwrap();
        assert_eq!(made.title, loose.file_name().unwrap().to_string_lossy());
    }

    /// Each source needs its own fields, named when they are missing.
    #[tokio::test]
    async fn a_source_without_its_fields_is_refused() {
        let fx = services_with_thread().await;
        for (input, field) in [
            (
                json!({ "title": "T", "source": "existing" }),
                "/existing_branch",
            ),
            (
                json!({ "title": "T", "source": "new", "new_branch": "b" }),
                "/start_point",
            ),
            (
                json!({ "title": "T", "source": "new", "start_point": "main" }),
                "/new_branch",
            ),
            (json!({ "title": "T", "source": "worktree" }), "/worktree"),
        ] {
            let err = fx
                .svc
                .commands
                .run(&Actor::Human, CREATE, input, false)
                .await
                .unwrap_err();
            assert!(
                matches!(&err, CommandError::Invalid { field: Some(f), .. } if f == field),
                "{field}: {err:?}"
            );
        }
    }

    /// An agent sets up parallel work on a branch, and may adopt a worktree
    /// on disk as a person may (one that isn't a worktree fails as theirs
    /// would, not as a refusal).
    #[tokio::test]
    async fn an_agent_creates_from_a_branch_and_may_adopt() {
        let fx = services_with_thread().await;
        let main = main_branch(&fx).await;
        fx.svc
            .commands
            .run(
                &agent(&fx),
                CREATE,
                json!({ "title": "Agent work", "source": "new", "new_branch": "agent-work", "start_point": main }),
                false,
            )
            .await
            .unwrap();
        let err = fx
            .svc
            .commands
            .run(
                &agent(&fx),
                CREATE,
                json!({ "title": "Adopted", "source": "worktree", "worktree": "/tmp/somewhere" }),
                false,
            )
            .await
            .unwrap_err();
        assert!(!matches!(err, CommandError::Denied { .. }), "{err:?}");
    }

    /// An agent running in any of a thread's sessions — not only its first
    /// — keeps the stream from being archived.
    #[tokio::test]
    async fn a_running_second_session_keeps_the_stream() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        let main = fx.svc.vcs.head(&root).await.unwrap().branch.unwrap();
        let out = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                CREATE,
                json!({ "title": "Busy", "source": "new", "new_branch": "busy", "start_point": main }),
                false,
            )
            .await
            .unwrap();
        let side = serde_json::from_value::<oxplow_domain::Stream>(out.result)
            .unwrap()
            .id;
        let thread = crate::test_fixtures::new_thread(&fx.svc, side, "t").await;
        use oxplow_domain::stores::AgentSessionStore as _;
        let second = fx
            .svc
            .agent_session_store
            .open(&oxplow_domain::agent_session::NewAgentSession::terminal(
                thread.id, "claude",
            ))
            .await
            .unwrap()
            .id;
        fx.svc
            .hook_ingest
            .ingest(crate::hook_ingest::HookEnvelope {
                session_title: None,
                turn_run: None,
                reading: Default::default(),
                kind: oxplow_domain::HookKind::UserPromptSubmit,
                thread_id: Some(thread.id),
                stream_id: Some(side),
                agent_session_id: Some(second),
                session_id: Some("h2".into()),
                payload_json: "{}".into(),
                prompt: Some("go".into()),
                decision: None,
                tool: None,
                subagent: None,
                harness_turn: None,
            })
            .await
            .unwrap();
        let err = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                ARCHIVE,
                json!({ "stream": side.to_string() }),
                true,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("still running"), "{err}");

        // Its folder deleted, there is nothing to run in: the watch archives
        // it as a person does, so its sessions close and what reacts to a
        // stream's end (bundled gives its tasks back) hears of it.
        let made = fx.svc.stream_store.get(&side).await.unwrap().unwrap();
        std::fs::remove_dir_all(&made.worktree_path).unwrap();
        crate::stream_watch::archive_orphans(&fx.svc);
        fx.svc.stream_watches.register_all().await;
        let left = fx.svc.streams.list_streams().await.unwrap();
        assert!(left.iter().all(|s| s.id != side));
        let session = fx.svc.agent_session_store.get(&second).await.unwrap();
        assert_eq!(
            session.unwrap().closed_reason,
            Some(oxplow_domain::agent_session::SessionCloseReason::StreamArchived)
        );
        let logged = fx.svc.event_log_store.read_after(0, 10_000).await.unwrap();
        assert!(logged
            .iter()
            .any(|e| e.envelope.event_type == "stream.archived"));
    }

    /// Archiving a stream closes its terminals: their shells end and their
    /// rows go with it.
    #[tokio::test]
    async fn archiving_closes_its_terminals() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        std::fs::write(root.join("base.txt"), "b\n").unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        let main = fx.svc.vcs.head(&root).await.unwrap().branch.unwrap();
        let out = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                CREATE,
                json!({ "title": "Term", "source": "new", "new_branch": "term", "start_point": main }),
                false,
            )
            .await
            .unwrap();
        let side = serde_json::from_value::<oxplow_domain::Stream>(out.result)
            .unwrap()
            .id;
        let opened = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                crate::commands::terminal::OPEN,
                json!({ "stream": side.to_string() }),
                false,
            )
            .await
            .unwrap();
        let id: oxplow_domain::TerminalId = opened.result["id"].as_str().unwrap().parse().unwrap();
        let key = crate::terminal_sessions::terminal_key(id);
        fx.svc
            .terminal_sessions
            .attach_or_create(key.clone(), None, 80, 24, |c, r| {
                crate::terminal_sessions::SpawnRequest {
                    command: "sh".into(),
                    args: vec!["-c".into(), "sleep 30".into()],
                    cwd: std::env::temp_dir(),
                    env: Vec::new(),
                    env_remove: Vec::new(),
                    cols: c,
                    rows: r,
                }
            })
            .await
            .unwrap();
        assert!(fx
            .svc
            .terminal_sessions
            .session_id_for_key(&key)
            .await
            .is_some());
        fx.svc
            .commands
            .run(
                &Actor::Human,
                ARCHIVE,
                json!({ "stream": side.to_string(), "delete_worktree": true }),
                true,
            )
            .await
            .unwrap();
        assert!(fx
            .svc
            .terminal_sessions
            .session_id_for_key(&key)
            .await
            .is_none());
        assert!(fx.svc.terminal_store.get(id).await.unwrap().is_none());
    }

    /// Archiving a stream logs `stream.archived`, naming it and its threads,
    /// for whatever reacts to their work ending (bundled releases tasks).
    #[tokio::test]
    async fn archiving_logs_stream_archived_with_its_threads() {
        let fx = services_with_thread().await;
        let root = fx.svc.layout.project_dir.clone();
        std::fs::write(root.join("base.txt"), "b\n").unwrap();
        crate::test_fixtures::commit_all(&root, "base");
        let main = fx.svc.vcs.head(&root).await.unwrap().branch.unwrap();
        let out = fx
            .svc
            .commands
            .run(
                &Actor::Human,
                CREATE,
                json!({ "title": "Side", "source": "new", "new_branch": "side", "start_point": main }),
                false,
            )
            .await
            .unwrap();
        let side = serde_json::from_value::<oxplow_domain::Stream>(out.result)
            .unwrap()
            .id;
        fx.svc
            .commands
            .run(
                &Actor::Human,
                ARCHIVE,
                json!({ "stream": side.to_string(), "delete_worktree": true }),
                true,
            )
            .await
            .unwrap();
        let logged: Vec<serde_json::Value> = fx
            .svc
            .event_log_store
            .read_after(0, 10_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.envelope.event_type == "stream.archived")
            .map(|e| e.envelope.payload)
            .collect();
        assert_eq!(logged.len(), 1, "{logged:?}");
        assert_eq!(logged[0]["stream"], side.to_string());
        assert!(logged[0]["threads"].is_array(), "{logged:?}");
    }
}
