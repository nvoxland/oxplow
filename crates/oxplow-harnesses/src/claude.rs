//! The `claude` harness: Claude Code in a terminal. Its runtime is a
//! plugin directory (hooks, skills, commands) and a per-session MCP config;
//! token usage rides its OTEL exporter; a stale resume id is caught before
//! launch by looking for the session's transcript.
//!
//! The plugin (`claude-plugin/` in the project's harness runtime folder) has
//! two surfaces:
//!
//! 1. **HTTP hooks** — `hooks/hooks.json` registers PreToolUse,
//!    UserPromptSubmit, Stop, etc. as HTTP POSTs back to the
//!    in-process control plane. Auth is a per-spawn bearer token
//!    threaded through `$OXPLOW_HOOK_TOKEN`; routing context
//!    (stream/thread/session) rides per-spawn env vars too.
//! 2. **MCP server config** — `mcp-config.<session>.json` points Claude at
//!    the same control-plane port via the streamable-HTTP MCP transport,
//!    passed as `--mcp-config <path>`: oxplow's server rides beside the
//!    person's own (local, project, user and plugin servers, claude.ai
//!    connectors). The `mcpServers` setting `strict` adds
//!    `--strict-mcp-config`, so oxplow's is the only one in scope.
//!
//! Plus the skills, guide and slash commands it exposes as model-invoked
//! context. The dir is rewritten on every launch, so edits to skill content
//! take effect without a cleanup step; identity rides env-var-interpolated
//! headers, not file contents, so one dir serves every session (the MCP
//! config is the exception: its headers can't read env vars).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::json;

use oxplow_domain::agent::harness::{
    AgentHarness, ConversationQuery, Endpoints, HarnessError, HarnessSetting, Launch, LaunchInput,
    LaunchSpec, NativeConversation, RuntimeRoots,
};
use oxplow_domain::agent::observe::{
    HookAnswer, OtlpRecord, Prompt, TokenReading, Turn, TurnsRead,
};
use oxplow_domain::agent::text::AgentText;
use oxplow_domain::agent::tool::{Subagent, ToolUse};
use oxplow_domain::events::schema::TokenKind;
use oxplow_domain::hook::TurnRun;

use super::shared::{
    claude_shaped_tool_use, in_shell, program_and_guard, resume_or_fresh, runtime, setting,
    shell_escape, write_commands, write_json, write_skills, Resume,
};
use super::Named;

pub(super) struct Claude(pub(super) Named);

/// Claude Code's markers for a session and the processes it starts: an
/// agent or terminal oxplow starts must not inherit them from oxplow's own
/// environment, or Claude treats it as a child session (transcripts off,
/// which breaks resume and token counts).
const MARKERS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_BRIDGE_SESSION_ID",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_EXECPATH",
];

#[async_trait::async_trait]
impl AgentHarness for Claude {
    fn id(&self) -> &str {
        &self.0.id
    }

    fn title(&self) -> &str {
        &self.0.title
    }

    async fn launch(&self, input: &LaunchInput) -> Result<Launch, HarnessError> {
        let ep = &input.endpoints;
        let plugin_dir =
            write_plugin(&input.runtime_dir, &ep.hook_base_url, &input.text).map_err(runtime)?;
        // Its MCP config can't read env vars, so the session's bearer is
        // written into a per-session file only its owner can read.
        let mcp_config = write_mcp_config(
            &plugin_dir,
            &ep.mcp_endpoint_url,
            &ep.hook_token,
            &input.session.session.to_string(),
        )
        .map_err(runtime)?;
        let mut env = input.identity_env.to_vec();
        env.extend(otel_env(ep));
        let cwd = input.workspace.to_string_lossy();
        // A saved conversation is always resumed, never replaced by a fresh
        // one. Looking for its transcript only classifies, so a resume that
        // fails can say the transcript wasn't found.
        let (resume, transcript_missing) = match super::shared::saved(input) {
            None => (Resume::Fresh, false),
            Some(saved) => {
                let id = saved.id;
                let missing = input.home.as_deref().is_some_and(|home| {
                    let dir = config_dir(home, std::env::var_os("CLAUDE_CONFIG_DIR"));
                    resume_state(&dir, &cwd, id) == ResumeState::Missing
                });
                (Resume::Saved(resume_args(saved)), missing)
            }
        };
        let strict_mcp = strict_mcp(&input.config)?;
        let model = setting(&input.config, "model");
        let effort = setting(&input.config, "effort");
        let program = input
            .resolve_program("claude")
            .or_else(|| input.home.as_deref().and_then(local_install));
        Ok(Launch {
            spec: LaunchSpec::Pty {
                command: command(Command {
                    cwd: &cwd,
                    resume,
                    program: program.as_deref(),
                    plugin_dir: Some(&plugin_dir.to_string_lossy()),
                    system_prompt: input.system_prompt.as_deref(),
                    mcp_config: Some(&mcp_config.to_string_lossy()),
                    strict_mcp,
                    model,
                    effort,
                }),
                env,
            },
            transcript_missing,
        })
    }

    fn settings(&self) -> Vec<HarnessSetting> {
        vec![
            HarnessSetting {
                key: "mcpServers".into(),
                title: "MCP servers".into(),
                hint: "`all` (the default) runs oxplow's MCP server beside your own (local, project, user and plugin servers, claude.ai connectors); `strict` runs only oxplow's. Applies to sessions started after Save.".into(),
                placeholder: "all".into(),
                schema: serde_json::json!({"type":"string","enum":["all","strict"]}),
            },
            HarnessSetting {
                key: "model".into(),
                title: "Model".into(),
                hint: "The model Claude Code launches with (`--model`: an alias such as `opus`, or a full name). Blank uses your own Claude Code default; applies to sessions started after Save.".into(),
                placeholder: "opus".into(),
                schema: serde_json::json!({"type":"string"}),
            },
            HarnessSetting {
                key: "effort".into(),
                title: "Effort".into(),
                hint: "The effort level Claude Code launches with (`--effort`: `low`, `medium`, `high`, `xhigh` or `max`). Blank uses your own Claude Code default; applies to sessions started after Save.".into(),
                placeholder: "high".into(),
                schema: serde_json::json!({"type":"string","enum":["low","medium","high","xhigh","max"]}),
            },
        ]
    }

    fn env_markers(&self) -> Vec<String> {
        MARKERS.iter().map(|m| m.to_string()).collect()
    }

    async fn refresh_text(
        &self,
        roots: &RuntimeRoots,
        text: &AgentText,
    ) -> Result<(), HarnessError> {
        let plugin_dir = roots.runtime_dir.join(PLUGIN_DIR);
        let skills_dir = plugin_dir.join("skills");
        if skills_dir.is_dir() {
            write_skills(&skills_dir, &text.skills).map_err(runtime)?;
        }
        let commands_dir = plugin_dir.join("commands");
        if commands_dir.is_dir() {
            write_commands(&commands_dir, &text.commands).map_err(runtime)?;
        }
        Ok(())
    }

    /// A call as Claude Code names it; a `SendMessage` also says what it
    /// sends to whom.
    async fn tool_use(&self, body: &serde_json::Value) -> Option<ToolUse> {
        let mut call = claude_shaped_tool_use(body)?;
        // A background shell's PostToolUse names the job it started.
        call.started_job = body
            .pointer("/tool_response/backgroundTaskId")
            .and_then(|id| id.as_str())
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        if call.name == "SendMessage" {
            let input = body.get("tool_input");
            let field = |k: &str| {
                input
                    .and_then(|i| i.get(k))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            let notify = input
                .and_then(|i| i.get("notify_when_idle"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            call.sent = field("to").zip(field("message")).map(|(to, text)| {
                oxplow_domain::agent::tool::SentMessage {
                    to,
                    text,
                    notify_when_idle: notify,
                }
            });
        }
        Some(call)
    }

    async fn turns(&self, transcript: &str, after: Option<&str>) -> TurnsRead {
        let (turns, last_message) = transcript_turns(transcript, after);
        TurnsRead {
            turns: turns.into_iter().filter(Turn::is_recordable).collect(),
            last_message,
        }
    }

    async fn token_readings(&self, records: &[OtlpRecord]) -> Vec<TokenReading> {
        records.iter().flat_map(token_reading).collect()
    }

    /// What a prompt is: a background subagent's report (a prompt starting
    /// `<agent-message from="<agent_id>">`), another session's message
    /// (`<cross-session-message …>`), a background job's notice
    /// (`<task-notification>` naming the call that started it), an idle notice
    /// for a session the agent asked about (`[Cross-session idle notice]`,
    /// a peer's), else a
    /// person's words. The text is kept as delivered.
    async fn prompt(&self, body: &serde_json::Value) -> Option<Prompt> {
        let text = body.get("prompt")?.as_str()?;
        if let Some(peer) = peer_message_from(text) {
            return Some(Prompt::PeerMessage {
                from: peer.from.into(),
                socket: peer.socket.map(str::to_string),
                message: peer.message.map(str::to_string),
                text: text.into(),
                idle_notice: false,
            });
        }
        if let Some(name) = idle_notice_from(text) {
            return Some(Prompt::PeerMessage {
                from: name.into(),
                socket: None,
                message: None,
                text: text.into(),
                idle_notice: true,
            });
        }
        if let Some(id) = handback_from(text) {
            return Some(Prompt::Handback {
                subagent: Subagent {
                    id: id.into(),
                    kind: None,
                },
                text: text.into(),
            });
        }
        if let Some(notice) = task_notification(text) {
            return Some(Prompt::BackgroundJob {
                call: notice.tag("tool-use-id"),
                job: notice.tag("task-id"),
                status: notice.tag("status"),
                summary: notice.tag("summary"),
                text: text.into(),
            });
        }
        Some(Prompt::person(text))
    }

    /// Claude Code's `prompt_id`: one per prompt, carried by every hook of
    /// the turn it opens.
    fn harness_turn_id(&self, body: &serde_json::Value) -> Option<String> {
        body.get("prompt_id")
            .and_then(|v| v.as_str())
            .filter(|id| !id.is_empty())
            .map(str::to_string)
    }

    /// `<config dir>/projects/<project, encoded>`: where it keeps the
    /// project's transcripts and its `memory/` folder. Sessions in a
    /// worktree of the project keep their memories here too, under the
    /// main checkout's name.
    fn project_data_dir(&self, home: &Path, project: &Path) -> Option<PathBuf> {
        Some(
            config_dir(home, std::env::var_os("CLAUDE_CONFIG_DIR"))
                .join("projects")
                .join(encode_cwd(&project.to_string_lossy())),
        )
    }

    /// Its transcripts under the effective config dir, for the worktree
    /// (`transcripts`).
    async fn conversations(
        &self,
        query: &ConversationQuery,
    ) -> Result<Vec<NativeConversation>, HarnessError> {
        let Some(home) = query.home.clone() else {
            return Err(HarnessError::Unavailable(
                "its conversations are on the machine the stream runs on".into(),
            ));
        };
        let dir = config_dir(&home, std::env::var_os("CLAUDE_CONFIG_DIR"))
            .join("projects")
            .join(encode_cwd(&query.cwd.to_string_lossy()));
        let limit = query.limit;
        tokio::task::spawn_blocking(move || transcripts(&dir, limit))
            .await
            .map_err(|e| HarnessError::Unavailable(e.to_string()))?
            .map_err(|e| HarnessError::Unavailable(format!("reading its transcripts: {e}")))
    }

    fn reading(&self, body: &serde_json::Value) -> oxplow_domain::hook::HookReading {
        let mut reading = super::shared::claude_shaped_reading(body);
        // A StopFailure's message is the API error's text, not an answer.
        if stop_failure(body) {
            reading.final_message = None;
        }
        reading
    }

    /// A prompt hook names the session's custom title, once it has one.
    fn session_title(&self, body: &serde_json::Value) -> Option<String> {
        body.get("session_title")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    }

    /// A Stop's `effort.level`, and the model and context fill of the newest
    /// assistant line in the transcript it points to.
    async fn turn_run(&self, body: &serde_json::Value) -> Option<TurnRun> {
        let effort = body
            .pointer("/effort/level")
            .and_then(|l| l.as_str())
            .map(str::to_string);
        let path = body
            .get("transcript_path")
            .and_then(|p| p.as_str())
            .map(PathBuf::from);
        let last = match path {
            Some(path) => tokio::task::spawn_blocking(move || newest_assistant(&path))
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let (model, context_tokens) = last.unzip();
        let left_running = super::shared::left_running(body);
        // An API error ended it: Claude's error type, and its details.
        let error = stop_failure(body).then(|| {
            let text = |k: &str| {
                body.get(k)
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
            };
            match (text("error"), text("error_details")) {
                (Some(kind), Some(details)) => format!("{kind}: {details}"),
                (kind, details) => kind.or(details).unwrap_or("unknown").to_string(),
            }
        });
        (model.is_some() || effort.is_some() || left_running.is_some() || error.is_some())
            .then_some(TurnRun {
                model,
                effort,
                context_tokens,
                context_window: None,
                left_running,
                outcome: error
                    .as_ref()
                    .map(|_| oxplow_domain::hook::TurnOutcome::Errored),
                error,
            })
    }

    /// `SubagentStart` / `SubagentStop` name it by `agent_id` / `agent_type`.
    ///
    /// Every Stop is followed by a SubagentStop with an `agent_id` and an
    /// empty `agent_type` (Claude Code's internal helper agent; no subagent
    /// was asked for): that is no subagent of the session's.
    async fn subagent(&self, body: &serde_json::Value) -> Option<Subagent> {
        super::shared::subagent_of(body).filter(|s| s.kind.as_deref() != Some(""))
    }

    async fn render(&self, answer: &HookAnswer) -> serde_json::Value {
        super::shared::render(answer)
    }
}

/// The subagent id a hand-back prompt names (`<agent-message from="…">`).
fn handback_from(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("<agent-message from=\"")?;
    rest.split_once('"')
        .map(|(id, _)| id)
        .filter(|id| !id.is_empty())
}

/// Who sent a cross-session message.
struct PeerFrom<'a> {
    /// The sender's session name, else its socket.
    from: &'a str,
    /// The address it sent from (`uds:/tmp/cc-socks/<n>.sock`).
    socket: Option<&'a str>,
    /// The message inside the wrapping.
    message: Option<&'a str>,
}

/// Who sent a cross-session message: the prompt is one wrapped in
/// `<cross-session-message from="<socket>" from-name="<session name>" …>`.
fn peer_message_from(text: &str) -> Option<PeerFrom<'_>> {
    let (tag, rest) = text
        .strip_prefix("<cross-session-message")?
        .split_once('>')?;
    let message = rest
        .rsplit_once("</cross-session-message>")
        .map(|(body, _)| body.trim())
        .filter(|body| !body.is_empty());
    let attr = |name: &str| {
        let (_, rest) = tag.split_once(&format!(" {name}=\""))?;
        rest.split_once('"')
            .map(|(value, _)| value)
            .filter(|value| !value.is_empty())
    };
    let socket = attr("from");
    Some(PeerFrom {
        from: attr("from-name").or(socket)?,
        socket,
        message,
    })
}

/// The session an idle notice is about: the prompt is the harness's
/// `[Cross-session idle notice] "<session name>", which you asked to be
/// notified about, is idle now …`.
fn idle_notice_from(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("[Cross-session idle notice] \"")?;
    rest.split_once('"')
        .map(|(name, _)| name)
        .filter(|name| !name.is_empty())
}

/// A background job's notice: the prompt is a `<task-notification>`,
/// whose inner tags name the job (`<task-id>`), the call that started it
/// (`<tool-use-id>`) and how it ended (`<status>`, `<summary>`).
struct TaskNotification<'a>(&'a str);

impl TaskNotification<'_> {
    /// The trimmed text of inner tag `name`, when present and not empty.
    fn tag(&self, name: &str) -> Option<String> {
        let (_, rest) = self.0.split_once(&format!("<{name}>"))?;
        let (value, _) = rest.split_once(&format!("</{name}>"))?;
        Some(value.trim())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    }
}

fn task_notification(text: &str) -> Option<TaskNotification<'_>> {
    text.trim_start()
        .strip_prefix("<task-notification>")
        .map(TaskNotification)
}

/// Its `claude_code.token.usage` counter (delta temporality): the `type`
/// attribute is the kind.
fn token_reading(record: &OtlpRecord) -> Vec<TokenReading> {
    let OtlpRecord::Point {
        metric,
        value,
        attributes,
        time_unix_nano,
        start_time_unix_nano,
        ..
    } = record;
    if metric != TOKEN_METRIC {
        return Vec::new();
    }

    let kind = match attributes.str("type") {
        Some("input") => TokenKind::Input,
        Some("output") => TokenKind::Output,
        Some("cacheRead") => TokenKind::CacheRead,
        Some("cacheCreation") => TokenKind::CacheCreation,
        _ => return Vec::new(),
    };
    // An untrusted body: a negative count is no count.
    if *value <= 0 {
        return Vec::new();
    }
    vec![TokenReading {
        model: record.model(),
        kind,
        value: *value,
        at_unix_nano: *time_unix_nano,
        from_unix_nano: *start_time_unix_nano,
    }]
}

/// Claude Code's per-model token counter.
const TOKEN_METRIC: &str = "claude_code.token.usage";

/// The person's prompt in a `type=="user"` message, or `None` when the line
/// isn't one. Claude reuses `type=="user"` for the prompt typed and for the
/// tool results it injects; a message whose content is only tool_result
/// blocks is the latter. String content is taken whole; array content
/// joins its `text` blocks.
fn user_prompt(msg: &serde_json::Value) -> Option<String> {
    let content = msg.get("content")?;
    if let Some(s) = content.as_str() {
        let s = s.trim();
        return (!s.is_empty()).then(|| s.to_string());
    }
    let parts: Vec<&str> = content
        .as_array()?
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// How the lines of a command Claude Code runs itself start. A command that
/// is a prompt (a skill, a custom one) starts with `<command-message>`.
const LOCAL_COMMAND: [&str; 4] = [
    "<command-name>",
    "<local-command-",
    "<bash-input>",
    "<bash-stdout>",
];

/// A transcript chunk split into turns: each prompt opens one; assistant
/// `usage` blocks accumulate into the current one; tool-result messages
/// fold in. Assistant lines before any prompt form a leading prompt-less
/// turn. Blank and malformed lines are skipped, so a partly written tail
/// line never poisons the sum; so are the lines `/branch` copied. A command
/// Claude Code ran itself (`/model`, `!ls`) opens a turn only when the agent
/// answers it.
///
/// `after` is the id of the message the read before ended on: its lines
/// at the head of this chunk are already counted. Returns the turns and
/// the id of the newest message seen (`after` when none).
fn transcript_turns(content: &str, after: Option<&str>) -> (Vec<Turn>, Option<String>) {
    let mut turns: Vec<Turn> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut last = after.map(str::to_string);
    let mut unanswered: Option<Turn> = None;
    seen.extend(after.map(str::to_string));
    for line in content.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        // A line `/branch` copied was counted in the conversation it left.
        if v.get("forkedFrom").is_some() {
            continue;
        }
        let Some(msg) = v.get("message") else {
            continue;
        };
        let at = v
            .get("timestamp")
            .and_then(|t| serde_json::from_value::<oxplow_domain::Timestamp>(t.clone()).ok());
        match v.get("type").and_then(|t| t.as_str()) {
            Some("user") => {
                // A meta line (a command's echo, a caveat) isn't typed by the
                // person; nor is a compaction's summary, in whose turn the
                // agent goes on, or the marker Claude writes after an escape.
                let is = |key: &str| v.get(key).and_then(|m| m.as_bool()) == Some(true);
                let prompt = user_prompt(msg).filter(|p| {
                    !is("isMeta")
                        && !is("isCompactSummary")
                        && !p.starts_with("[Request interrupted by user")
                });
                if let Some(prompt) = prompt {
                    let local = LOCAL_COMMAND.iter().any(|tag| prompt.starts_with(tag));
                    let turn = Turn {
                        prompt: Some(prompt),
                        first_at: at,
                        last_at: at,
                        ..Turn::default()
                    };
                    if local {
                        // Its output follows as a line of its own.
                        unanswered.get_or_insert(turn);
                    } else {
                        unanswered = None;
                        turns.push(turn);
                    }
                }
            }
            Some("assistant") => {
                let Some(usage) = msg.get("usage") else {
                    continue;
                };
                // Claude writes one line per content block (thinking, text,
                // tool_use), each repeating the message's cumulative usage:
                // a message counts once, by its id (the lines repeat the same
                // usage). A line without one (a synthetic one) counts on its own.
                if let Some(id) = msg.get("id").and_then(|i| i.as_str()) {
                    last = Some(id.to_string());
                    if !seen.insert(id.to_string()) {
                        continue;
                    }
                }
                turns.extend(unanswered.take());
                if turns.is_empty() {
                    turns.push(Turn::default());
                }
                let turn = turns.last_mut().expect("just pushed");
                if at.is_some() {
                    turn.first_at = turn.first_at.or(at);
                    turn.last_at = at;
                }
                let d = &mut turn.usage;
                let get = |k: &str| usage.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
                d.input_tokens += get("input_tokens");
                d.output_tokens += get("output_tokens");
                d.cache_creation_input_tokens += get("cache_creation_input_tokens");
                d.cache_read_input_tokens += get("cache_read_input_tokens");
                d.message_count += 1;
                if let Some(m) = msg.get("model").and_then(|m| m.as_str()) {
                    d.model = Some(m.to_string());
                }
            }
            _ => {}
        }
    }
    (turns, last)
}

const PLUGIN_DIR: &str = "claude-plugin";

/// The plugin's name: Claude Code's prefix for its commands and skills
/// (`/oxplow:configure`).
const PLUGIN_NAME: &str = "oxplow";
const PLUGIN_VERSION: &str = "0.0.0";

/// Whether `body` is Claude's `StopFailure`: the Stop of a turn an API
/// error ended.
fn stop_failure(body: &serde_json::Value) -> bool {
    body.get("hook_event_name").and_then(|e| e.as_str()) == Some("StopFailure")
}

/// The hook events registered. SessionStart is registered even though
/// Claude Code drops HTTP hooks for it ("HTTP hooks are not supported for
/// SessionStart" in its debug log) — the session id comes from whichever
/// hook fires next instead. `PreCompact` resets what the session was told
/// (the next prompt carries its context again); `PostCompact` is logged.
/// Subagents are read; Claude's
/// own task list is acked unread, and its payloads can be dumped
/// (`OXPLOW_HOOK_DEBUG`) to learn their shapes.
const HOOK_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    // Posted instead of PostToolUse when the call failed.
    "PostToolUseFailure",
    "UserPromptSubmit",
    "SessionStart",
    "SessionEnd",
    "Stop",
    // Posted instead of Stop when an API error ends the turn.
    "StopFailure",
    "Notification",
    "PermissionRequest",
    "SubagentStart",
    "SubagentStop",
    "TaskCreated",
    "TaskCompleted",
    "PreCompact",
    "PostCompact",
];

/// Env vars the hooks header-interpolate from. Claude Code requires
/// explicit allowlisting via `allowedEnvVars`. The bearer is the whole of
/// who a hook comes from.
const HOOK_ENV_VARS: &[&str] = &["OXPLOW_HOOK_TOKEN"];

/// Materialize the plugin directory, returning it. `hook_base_url` is the
/// control plane's absolute hook URL (e.g. `http://127.0.0.1:51823/hook`).
/// It holds no bearer: each session's is in its own MCP config and env.
/// Re-running against the same `runtime_dir` overwrites in place.
fn write_plugin(runtime_dir: &Path, hook_base_url: &str, text: &AgentText) -> io::Result<PathBuf> {
    let plugin_dir = runtime_dir.join(PLUGIN_DIR);
    let manifest_dir = plugin_dir.join(".claude-plugin");
    let hooks_dir = plugin_dir.join("hooks");
    let commands_dir = plugin_dir.join("commands");
    fs::create_dir_all(&manifest_dir)?;
    fs::create_dir_all(&hooks_dir)?;
    fs::create_dir_all(&commands_dir)?;
    write_json(
        &manifest_dir.join("plugin.json"),
        &json!({
            "name": PLUGIN_NAME,
            "version": PLUGIN_VERSION,
            "description": "Forwards Claude Code lifecycle hooks into the oxplow runtime.",
        }),
    )?;
    write_json(
        &hooks_dir.join("hooks.json"),
        &build_hooks_json(hook_base_url),
    )?;
    write_skills(&plugin_dir.join("skills"), &text.skills)?;
    write_commands(&commands_dir, &text.commands)?;
    Ok(plugin_dir)
}

fn build_hooks_json(hook_base_url: &str) -> serde_json::Value {
    let mut hooks = serde_json::Map::new();
    for event in HOOK_EVENTS {
        let entry = json!({
            "type": "http",
            "url": format!("{}/{}", hook_base_url.trim_end_matches('/'), event),
            // MUST exceed the control plane's HOOK_HANDLING_TIMEOUT (5s): the
            // server races handling against that budget and always answers by
            // then, so the client never actually waits this long — but a
            // client timeout BELOW it makes Claude Code discard output the
            // server was about to deliver ("hook timed out after 3s", seen on
            // the first prompt after a daemon restart while boot work holds
            // the DB writer).
            "timeout": 8,
            "headers": {
                "Authorization": "Bearer $OXPLOW_HOOK_TOKEN",
            },
            "allowedEnvVars": HOOK_ENV_VARS,
        });
        // The tool hooks have a per-tool matcher; everything else is
        // unconditional.
        let outer = if matches!(*event, "PreToolUse" | "PostToolUse" | "PostToolUseFailure") {
            json!([{ "matcher": "*", "hooks": [entry] }])
        } else {
            json!([{ "hooks": [entry] }])
        };
        hooks.insert(event.to_string(), outer);
    }
    json!({ "hooks": serde_json::Value::Object(hooks) })
}

fn build_mcp_config(mcp_endpoint_url: &str, hook_token: &str) -> serde_json::Value {
    // Bake the session's literal bearer into the file. Claude Code's MCP
    // config schema does not env-var-interpolate `headers` (unlike hooks,
    // which opt in via `allowedEnvVars`), so `"Bearer $VAR"` would be sent
    // verbatim and the control plane would 401. The file lives under
    // `claude-plugin/` in the harness runtime folder (outside the checkout,
    // owner-only) and is
    // rewritten per launch, so it holds the session's current bearer.
    json!({
        "mcpServers": {
            "oxplow": {
                "type": "http",
                "url": mcp_endpoint_url,
                "headers": { "Authorization": format!("Bearer {hook_token}") },
            },
        },
    })
}

/// A session's MCP config (`mcp-config.<session>.json`) carrying its
/// bearer, which is who its MCP calls come from. Returns the path to pass
/// as `--mcp-config`.
fn write_mcp_config(
    plugin_dir: &Path,
    mcp_endpoint_url: &str,
    hook_token: &str,
    session: &str,
) -> io::Result<PathBuf> {
    let path = plugin_dir.join(format!("mcp-config.{session}.json"));
    write_json(&path, &build_mcp_config(mcp_endpoint_url, hook_token))?;
    Ok(path)
}

/// Claude Code's older self-contained install (`~/.claude/local/claude`),
/// which no PATH names: where it looks when the resolver finds nothing.
fn local_install(home: &Path) -> Option<String> {
    let bin = home.join(".claude").join("local").join("claude");
    bin.is_file().then(|| bin.to_string_lossy().into_owned())
}

/// What the `claude` command line is built from.
struct Command<'a> {
    cwd: &'a str,
    resume: Resume,
    program: Option<&'a str>,
    plugin_dir: Option<&'a str>,
    system_prompt: Option<&'a str>,
    mcp_config: Option<&'a str>,
    /// Only `mcp_config`'s servers (`--strict-mcp-config`).
    strict_mcp: bool,
    /// `--model`, when the project sets one.
    model: Option<&'a str>,
    /// `--effort`, when the project sets one.
    effort: Option<&'a str>,
}

/// The `mcpServers` setting: `all` (also blank or unset) or `strict`.
fn strict_mcp(config: &serde_json::Value) -> Result<bool, HarnessError> {
    match config
        .get("mcpServers")
        .and_then(|v| v.as_str())
        .map(str::trim)
    {
        None | Some("") | Some("all") => Ok(false),
        Some("strict") => Ok(true),
        Some(other) => Err(HarnessError::Config(format!(
            "agentConfig.claude.mcpServers is `{other}`; use `all` or `strict`"
        ))),
    }
}

/// `claude --resume <id>`'s arguments.
fn resume_args(saved: super::shared::Saved<'_>) -> String {
    let fork = if saved.fork { " --fork-session" } else { "" };
    format!("--resume {}{fork}", shell_escape(saved.id))
}

/// `claude` with its plugin, prompt and MCP config, resumed as `resume`
/// says (`shared::resume_or_fresh`).
fn command(c: Command<'_>) -> String {
    let plugin_arg = c
        .plugin_dir
        .map(|p| format!(" --plugin-dir {}", shell_escape(p)))
        .unwrap_or_default();
    let prompt_arg = c
        .system_prompt
        .filter(|p| !p.is_empty())
        .map(|p| format!(" --append-system-prompt {}", shell_escape(p)))
        .unwrap_or_default();
    let mcp_arg = c
        .mcp_config
        .map(|p| {
            let strict = if c.strict_mcp {
                " --strict-mcp-config"
            } else {
                ""
            };
            format!(" --mcp-config {}{strict}", shell_escape(p))
        })
        .unwrap_or_default();
    let flag = |name: &str, value: Option<&str>| {
        value
            .map(|v| format!(" --{name} {}", shell_escape(v)))
            .unwrap_or_default()
    };
    let (prog, guard) = program_and_guard(c.program, "claude");
    let base = format!(
        "{prog}{plugin_arg}{prompt_arg}{mcp_arg}{}{}",
        flag("model", c.model),
        flag("effort", c.effort)
    );
    in_shell(c.cwd, &guard, &resume_or_fresh(&base, c.resume))
}

/// OTEL env that points Claude Code's OTLP metrics exporter at oxplow's
/// receiver. Only metrics are exported. The session's bearer rides the
/// OTLP headers, so the receiver attributes token facts to the session's
/// turn. Temporality is delta, said outright so a preference in the
/// person's environment can't make it cumulative: each export is the
/// per-interval increment, additive as `oxplow.tokens` facts.
fn otel_env(ep: &Endpoints) -> Vec<(String, String)> {
    vec![
        ("CLAUDE_CODE_ENABLE_TELEMETRY".into(), "1".into()),
        ("OTEL_METRICS_EXPORTER".into(), "otlp".into()),
        ("OTEL_EXPORTER_OTLP_PROTOCOL".into(), "http/protobuf".into()),
        // Base URL; the SDK appends the `/v1/metrics` signal path.
        (
            "OTEL_EXPORTER_OTLP_ENDPOINT".into(),
            ep.otlp_base_url.clone(),
        ),
        (
            "OTEL_EXPORTER_OTLP_HEADERS".into(),
            format!("Authorization=Bearer {}", ep.hook_token),
        ),
        // 10s (default is 60s) — snappier token updates in the UI.
        ("OTEL_METRIC_EXPORT_INTERVAL".into(), "10000".into()),
        (
            "OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE".into(),
            "delta".into(),
        ),
    ]
}

/// Whether a Claude session's transcript still exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumeState {
    /// The session `.jsonl` is on disk — `--resume` will work.
    Present,
    /// The project dir exists but the session `.jsonl` is gone: stale.
    Missing,
    /// Can't tell (no `projects/<cwd>` dir under the config dir, a folder
    /// that can't be read, or the agent runs on another host).
    Unknown,
}

/// Claude encodes a session's cwd into its projects-dir name by replacing
/// every non-alphanumeric byte with `-` (`/Users/x/src/oxplow` →
/// `-Users-x-src-oxplow`).
fn encode_cwd(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Claude's config directory: `CLAUDE_CONFIG_DIR` when set (the child
/// inherits it, so it is where Claude looks), else `<home>/.claude`.
fn config_dir(home: &Path, env: Option<std::ffi::OsString>) -> PathBuf {
    match env.filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home.join(".claude"),
    }
}

/// The most of a transcript's head and of its tail read to name it.
const SUMMARY_WINDOW: u64 = 64 * 1024;
/// The most of a first prompt kept.
const FIRST_PROMPT_CHARS: usize = 200;

/// The saved conversations in `dir` (a project folder under the config
/// dir), newest first, at most `limit`. A folder that isn't there has
/// none. The transcript format is Claude's own and changes between
/// versions, so each is read for what it can tell and nothing is guessed:
/// its title (the last `custom-title`, else the last `ai-title`) from its
/// head and tail, and its first prompt and start from its head.
fn transcripts(dir: &Path, limit: usize) -> io::Result<Vec<NativeConversation>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files: Vec<(std::time::SystemTime, u64, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(id) = path
            .extension()
            .filter(|e| *e == "jsonl")
            .and(path.file_stem())
            .map(|s| s.to_string_lossy().into_owned())
        else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        files.push((
            meta.modified().unwrap_or(std::time::UNIX_EPOCH),
            meta.len(),
            id,
        ));
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    files.truncate(limit);
    Ok(files
        .into_iter()
        .map(|(modified, size, id)| {
            let (head, tail) =
                head_and_tail(&dir.join(format!("{id}.jsonl")), size).unwrap_or_default();
            let summary = summarize(&head, &tail);
            NativeConversation {
                id,
                title: summary.title,
                first_prompt: summary.first_prompt,
                started_at: summary.started_at,
                updated_at: modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|d| i64::try_from(d.as_millis()).ok())
                    .map(oxplow_domain::Timestamp::from_unix_ms),
                size_bytes: Some(size),
                parent: None,
            }
        })
        .collect())
}

/// How much of a transcript's end is read for its newest assistant line.
const MODEL_WINDOW: u64 = 256 * 1024;

/// The model of the newest assistant line among the transcript's last
/// [`MODEL_WINDOW`] bytes (whole lines only), and the tokens its request
/// put in the context: input plus cache reads and writes. Claude's
/// `<synthetic>` placeholder, which it writes for errors and interrupts, is
/// no model.
fn newest_assistant(path: &Path) -> Option<(String, i64)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let start = size.saturating_sub(MODEL_WINDOW);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    let text = String::from_utf8_lossy(&tail);
    // Up to the last newline: a half-written line is left alone, and so is
    // a first line the window cut.
    let (complete, _) = text.rsplit_once('\n')?;
    let mut lines = complete.lines();
    if start > 0 {
        lines.next();
    }
    lines
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("assistant"))
        .filter_map(|v| {
            let model = v.pointer("/message/model")?.as_str()?;
            let count = |k: &str| {
                v.pointer(&format!("/message/usage/{k}"))
                    .and_then(|n| n.as_i64())
                    .unwrap_or(0)
            };
            let context = count("input_tokens")
                + count("cache_read_input_tokens")
                + count("cache_creation_input_tokens");
            Some((model.to_string(), context))
        })
        .find(|(model, _)| model != "<synthetic>")
}

/// The first and last [`SUMMARY_WINDOW`] bytes of a file of `size` bytes
/// (the tail empty when the head holds it all), each cut to whole lines.
fn head_and_tail(path: &Path, size: u64) -> io::Result<(String, String)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path)?;
    let mut head = Vec::new();
    (&mut f).take(SUMMARY_WINDOW).read_to_end(&mut head)?;
    let mut tail = Vec::new();
    if size > SUMMARY_WINDOW {
        f.seek(SeekFrom::Start(
            size.saturating_sub(SUMMARY_WINDOW).max(SUMMARY_WINDOW),
        ))?;
        f.read_to_end(&mut tail)?;
    }
    let whole_lines = |bytes: Vec<u8>, from_start: bool| {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if from_start {
            text.rsplit_once('\n')
                .map(|(lines, _)| lines.to_string())
                .unwrap_or_default()
        } else {
            text.split_once('\n')
                .map(|(_, lines)| lines.to_string())
                .unwrap_or_default()
        }
    };
    let head = if size > SUMMARY_WINDOW {
        whole_lines(head, true)
    } else {
        String::from_utf8_lossy(&head).into_owned()
    };
    Ok((head, whole_lines(tail, false)))
}

#[derive(Default)]
struct TranscriptSummary {
    title: Option<String>,
    first_prompt: Option<String>,
    started_at: Option<oxplow_domain::Timestamp>,
}

fn summarize(head: &str, tail: &str) -> TranscriptSummary {
    let records = |text: &str| -> Vec<serde_json::Value> {
        text.lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    };
    let (head, tail) = (records(head), records(tail));
    let text_of = |r: &serde_json::Value, key: &str| {
        r.get(key)
            .and_then(|v| v.as_str())
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string)
    };
    let titled = |kind: &str, key: &str| {
        head.iter()
            .chain(tail.iter())
            .filter(|r| r.get("type").and_then(|t| t.as_str()) == Some(kind))
            .filter_map(|r| text_of(r, key))
            .next_back()
    };
    let started_at = head
        .iter()
        .find_map(|r| r.get("timestamp").and_then(|t| t.as_str()))
        .and_then(|t| oxplow_domain::Timestamp::parse(t).ok());
    let first_prompt = head
        .iter()
        .filter(|r| r.get("type").and_then(|t| t.as_str()) == Some("user"))
        .filter(|r| r.get("isMeta").and_then(|m| m.as_bool()) != Some(true))
        .find_map(|r| {
            let content = r.get("message")?.get("content")?;
            let text = match content {
                serde_json::Value::String(t) => t.clone(),
                serde_json::Value::Array(parts) => parts
                    .iter()
                    .find(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))?
                    .get("text")?
                    .as_str()?
                    .to_string(),
                _ => return None,
            };
            let text = text.trim();
            // A command's caveat, a slash command, a hand-back: not words
            // the person typed.
            (!text.is_empty() && !text.starts_with('<'))
                .then(|| text.chars().take(FIRST_PROMPT_CHARS).collect())
        });
    TranscriptSummary {
        title: titled("custom-title", "customTitle").or_else(|| titled("ai-title", "aiTitle")),
        first_prompt,
        started_at,
    }
}

/// Whether the transcript of `session_id` (launched in `cwd`) is under
/// `<config_dir>/projects/`.
fn resume_state(config_dir: &Path, cwd: &str, session_id: &str) -> ResumeState {
    if session_id.is_empty() {
        return ResumeState::Unknown;
    }
    let project_dir = config_dir.join("projects").join(encode_cwd(cwd));
    if !project_dir.is_dir() {
        return ResumeState::Unknown;
    }
    // Only a transcript that is not there is missing: one that can't be
    // looked at (an unreadable folder) is unknown.
    match fs::metadata(project_dir.join(format!("{session_id}.jsonl"))) {
        Ok(meta) if meta.is_file() => ResumeState::Present,
        Ok(_) => ResumeState::Missing,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ResumeState::Missing,
        Err(_) => ResumeState::Unknown,
    }
}

#[cfg(test)]
mod tests {

    /// Another Claude Code session's message arrives as a prompt wrapped in
    /// `<cross-session-message from=… from-name=…>` (the recorded
    /// `claude/peer_message.jsonl`): the sender's session name, else its
    /// socket, and not a person's words.
    #[test]
    fn a_peers_message_is_not_a_persons_prompt() {
        use oxplow_domain::agent::observe::Prompt;
        let h = harness("oxplow:claude-code", "claude");
        let named = serde_json::json!({
            "prompt": "<cross-session-message from=\"uds:/tmp/cc-socks/21663.sock\" from-name=\"oxplow-main\" from-mode=\"prompting\">\nhi\n</cross-session-message>"
        });
        assert_eq!(
            crate::test_launch::block(h.prompt(&named)),
            Some(Prompt::PeerMessage {
                from: "oxplow-main".into(),
                socket: Some("uds:/tmp/cc-socks/21663.sock".into()),
                message: Some("hi".into()),
                text: named["prompt"].as_str().unwrap().into(),
                idle_notice: false,
            })
        );
        let unnamed = serde_json::json!({
            "prompt": "<cross-session-message from=\"uds:/tmp/cc-socks/21663.sock\">\nhi\n</cross-session-message>"
        });
        assert_eq!(
            crate::test_launch::block(h.prompt(&unnamed)),
            Some(Prompt::PeerMessage {
                from: "uds:/tmp/cc-socks/21663.sock".into(),
                socket: Some("uds:/tmp/cc-socks/21663.sock".into()),
                message: Some("hi".into()),
                text: unnamed["prompt"].as_str().unwrap().into(),
                idle_notice: false,
            })
        );
        // A person quoting one is still a person.
        let quoted =
            serde_json::json!({ "prompt": "what is a <cross-session-message from=\"x\">?" });
        assert!(matches!(
            crate::test_launch::block(h.prompt(&quoted)),
            Some(Prompt::Person { .. })
        ));
    }

    /// A background Bash call's PostToolUse names the job it started
    /// (`tool_response.backgroundTaskId`, the recorded
    /// `claude/background_shell.jsonl`): the id its Stop and its report
    /// name. Its PreToolUse and an ordinary call name none.
    #[test]
    fn a_background_shell_call_names_the_job_it_started() {
        let h = harness("oxplow:claude-code", "claude");
        let started = crate::test_launch::block(h.tool_use(&serde_json::json!({
            "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_use_id": "toolu_bg",
            "tool_input": {"command": "sleep 45", "run_in_background": true},
            "tool_response": {"stdout": "", "backgroundTaskId": "bkrmmrzrm"}
        })))
        .unwrap();
        assert_eq!(started.started_job.as_deref(), Some("bkrmmrzrm"));
        let before = crate::test_launch::block(h.tool_use(&serde_json::json!({
            "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "toolu_bg",
            "tool_input": {"command": "sleep 45", "run_in_background": true}
        })))
        .unwrap();
        assert_eq!(before.started_job, None);
        let plain = crate::test_launch::block(h.tool_use(&serde_json::json!({
            "hook_event_name": "PostToolUse", "tool_name": "Bash",
            "tool_input": {"command": "ls"}, "tool_response": {"stdout": "x"}
        })))
        .unwrap();
        assert_eq!(plain.started_job, None);
    }

    /// Every Claude Code Stop is followed by a SubagentStop with an
    /// `agent_id` and an empty `agent_type` (an internal helper, recorded:
    /// no subagent was asked for): it is no subagent of the session's.
    #[test]
    fn a_helper_agent_with_no_type_is_no_subagent() {
        let h = harness("oxplow:claude-code", "claude");
        let helper = serde_json::json!({
            "hook_event_name": "SubagentStop", "agent_id": "a72d255bb6f97ae75", "agent_type": ""
        });
        assert_eq!(crate::test_launch::block(h.subagent(&helper)), None);
        let real = serde_json::json!({
            "hook_event_name": "SubagentStop", "agent_id": "afd849d5d475e378d", "agent_type": "general-purpose"
        });
        assert!(crate::test_launch::block(h.subagent(&real)).is_some());
    }

    /// The idle notice a session asked for is an automated notice from
    /// another session's harness (`[Cross-session idle notice] "<name>" …`,
    /// recorded in `claude/cross_session.jsonl`): the named session's, not
    /// a person's words.
    #[test]
    fn an_idle_notice_is_a_peers_and_not_a_persons_prompt() {
        use oxplow_domain::agent::observe::Prompt;
        let h = harness("oxplow:claude-code", "claude");
        let text = "[Cross-session idle notice] \"rec-project-f9\", which you asked to be notified about, is idle now \u{2014} it finished a turn at 20:06. This is an automated notice from that session's harness.";
        let got = crate::test_launch::block(h.prompt(&serde_json::json!({ "prompt": text })));
        assert_eq!(
            got,
            Some(Prompt::PeerMessage {
                from: "rec-project-f9".into(),
                socket: None,
                message: None,
                text: text.into(),
                idle_notice: true,
            })
        );
        // A person quoting the marker mid-sentence is still a person.
        let quoted =
            serde_json::json!({ "prompt": "what is a [Cross-session idle notice] \"x\"?" });
        assert!(matches!(
            crate::test_launch::block(h.prompt(&quoted)),
            Some(Prompt::Person { .. })
        ));
    }

    /// A `SendMessage` call says what it sends to whom, so the turn that
    /// receives it can be matched to this one.
    #[test]
    fn a_send_message_call_says_what_it_sends() {
        let h = harness("oxplow:claude-code", "claude");
        let call = crate::test_launch::block(h.tool_use(&serde_json::json!({
            "tool_name": "SendMessage", "tool_use_id": "t1",
            "tool_input": {"to": "oxplow-bugfixes", "summary": "s", "message": "merge main first", "notify_when_idle": true}
        })))
        .unwrap();
        assert_eq!(
            call.sent,
            Some(oxplow_domain::agent::tool::SentMessage {
                to: "oxplow-bugfixes".into(),
                text: "merge main first".into(),
                notify_when_idle: true,
            })
        );
        let other = crate::test_launch::block(h.tool_use(&serde_json::json!({
            "tool_name": "Bash", "tool_input": {"command": "ls"}
        })))
        .unwrap();
        assert_eq!(other.sent, None);
    }

    /// A Stop names the work it left running (`background_tasks`, the
    /// shape in the recorded `claude/subagent.jsonl`): the running ones,
    /// by the id their report back names; an empty list is none, a body
    /// with no list says nothing.
    #[test]
    fn a_stop_names_the_work_it_left_running() {
        let h = harness("oxplow:claude-code", "claude");
        let body = serde_json::json!({
            "effort": {"level": "high"},
            "background_tasks": [
                {"id": "afd849d5d475e378d", "type": "subagent", "status": "running",
                 "description": "count lines", "agent_type": "general-purpose"},
                {"id": "b2", "type": "shell", "status": "completed"}
            ]
        });
        let run = crate::test_launch::block(h.turn_run(&body)).unwrap();
        assert_eq!(
            run.left_running,
            Some(vec![oxplow_domain::hook::RunningWork {
                id: "afd849d5d475e378d".into(),
                kind: Some("subagent".into()),
                description: Some("count lines".into()),
            }])
        );
        let none =
            crate::test_launch::block(h.turn_run(&serde_json::json!({"background_tasks": []})))
                .unwrap();
        assert_eq!(none.left_running, Some(vec![]));
        let silent =
            crate::test_launch::block(h.turn_run(&serde_json::json!({"effort": {"level": "low"}})))
                .unwrap();
        assert_eq!(silent.left_running, None);
    }

    /// A background job's notice arrives as a `<task-notification>` prompt
    /// (the shape Claude Code 2.1 delivers when a background shell or agent
    /// finishes, taken from a recorded session's prompt): a background job,
    /// naming the call that started it, not a person's words. Every prompt
    /// hook carries the turn's `prompt_id`.
    #[test]
    fn a_background_jobs_notice_names_the_call_that_started_it() {
        use oxplow_domain::agent::observe::Prompt;
        let h = harness("oxplow:claude-code", "claude");
        let text = "<task-notification>\n<task-id>a105c4271bd72a0cb</task-id>\n<tool-use-id>toolu_01NxscFzyLVJtKmaZxvCm57g</tool-use-id>\n<output-file>/tmp/tasks/a105c4271bd72a0cb.output</output-file>\n<status>completed</status>\n<summary>Agent \"Map desktop\" finished</summary>\n</task-notification>";
        let body = serde_json::json!({ "prompt": text, "prompt_id": "7d3b8f1e" });
        assert_eq!(
            crate::test_launch::block(h.prompt(&body)),
            Some(Prompt::BackgroundJob {
                call: Some("toolu_01NxscFzyLVJtKmaZxvCm57g".into()),
                job: Some("a105c4271bd72a0cb".into()),
                status: Some("completed".into()),
                summary: Some("Agent \"Map desktop\" finished".into()),
                text: text.into(),
            })
        );
        assert_eq!(h.harness_turn_id(&body).as_deref(), Some("7d3b8f1e"));
        let bare = serde_json::json!({ "prompt": "<task-notification>\n<status>completed</status>\n</task-notification>" });
        assert!(matches!(
            crate::test_launch::block(h.prompt(&bare)),
            Some(Prompt::BackgroundJob { call: None, .. })
        ));
        assert_eq!(
            h.harness_turn_id(&serde_json::json!({"prompt": "hi"})),
            None
        );
        // A person quoting one is still a person.
        let quoted = serde_json::json!({ "prompt": "what does <task-notification> mean?" });
        assert!(matches!(
            crate::test_launch::block(h.prompt(&quoted)),
            Some(Prompt::Person { .. })
        ));
    }

    /// A background subagent, as Claude Code 2026-10 posts it (the
    /// recorded `claude/subagent.jsonl`): its tool calls carry its
    /// `agent_id` / `agent_type`; `SubagentStart` / `SubagentStop` name it;
    /// its hand-back is a prompt starting `<agent-message from="…">`; a
    /// person's prompt stays a person's.
    #[test]
    fn its_subagents_are_read_from_their_hooks() {
        use oxplow_domain::agent::observe::Prompt;
        use oxplow_domain::agent::tool::Subagent;
        let h = harness("oxplow:claude-code", "claude");
        let sub = Subagent {
            id: "afd849d5d475e378d".into(),
            kind: Some("general-purpose".into()),
        };
        let call = crate::test_launch::block(h.tool_use(&serde_json::json!({
            "session_id": "56cf", "agent_id": "afd849d5d475e378d", "agent_type": "general-purpose",
            "tool_name": "Bash", "tool_input": {"command": "wc -l claude.txt"}, "tool_use_id": "toolu_1"
        })))
        .unwrap();
        assert_eq!(call.subagent, Some(sub.clone()));
        let own = crate::test_launch::block(h.tool_use(&serde_json::json!({
            "tool_name": "Bash", "tool_input": {"command": "ls"}
        })))
        .unwrap();
        assert_eq!(own.subagent, None);
        let start = serde_json::json!({
            "hook_event_name": "SubagentStart", "agent_id": "afd849d5d475e378d", "agent_type": "general-purpose"
        });
        assert_eq!(
            crate::test_launch::block(h.subagent(&start)),
            Some(sub.clone())
        );
        let handback = serde_json::json!({
            "prompt": "<agent-message from=\"afd849d5d475e378d\">\n[Subagent hand-back] The text below is the final report"
        });
        assert_eq!(
            crate::test_launch::block(h.prompt(&handback)),
            Some(Prompt::Handback {
                subagent: Subagent {
                    id: "afd849d5d475e378d".into(),
                    kind: None
                },
                text: handback["prompt"].as_str().unwrap().into(),
            })
        );
        assert_eq!(
            crate::test_launch::block(h.prompt(&serde_json::json!({"prompt": "write claude.txt"}))),
            Some(Prompt::Person {
                text: "write claude.txt".into()
            })
        );
    }

    use super::*;
    use crate::test_launch::{harness, launch_in, owner_only, project_only};
    use oxplow_domain::agent::text::Text;
    use tempfile::TempDir;

    fn pty(launch: &Launch) -> &str {
        crate::test_launch::pty(launch).0
    }

    /// The launch writes its plugin and per-session MCP config; its env
    /// carries the session's bearer and identity and the OTEL exporter, its
    /// command the prompt, the plugin and the MCP config — and no secret.
    #[test]
    fn launch_builds_the_command_and_env() {
        let h = harness("oxplow:claude-code", "claude");
        let l = launch_in(
            h.as_ref(),
            Some("sess-w"),
            Some("be terse"),
            &serde_json::json!({}),
        );
        assert!(!l.launch.transcript_missing);
        let (cmd, env) = crate::test_launch::pty(&l.launch);
        assert_eq!(env["OXPLOW_HOOK_TOKEN"], "secret-bearer");
        assert_eq!(env["OXPLOW_SESSION"], "ses3");
        assert_eq!(env["CLAUDE_CODE_ENABLE_TELEMETRY"], "1");
        assert_eq!(
            env["OTEL_EXPORTER_OTLP_HEADERS"],
            "Authorization=Bearer secret-bearer"
        );
        assert!(!cmd.contains("OXPLOW_"), "{cmd}");
        for want in [
            "--plugin-dir",
            "--append-system-prompt",
            "be terse",
            "--mcp-config",
            "mcp-config.ses3.json",
            "--resume ",
            "sess-w",
            "/opt/agents/claude",
        ] {
            assert!(cmd.contains(want), "{want}: {cmd}");
        }
        let config =
            crate::test_launch::runtime_dir(&l.project).join("claude-plugin/mcp-config.ses3.json");
        assert!(owner_only(&config));
        let body = fs::read_to_string(&config).unwrap();
        assert!(
            body.contains("Bearer secret-bearer") && !body.contains("X-Oxplow"),
            "{body}"
        );
    }

    /// Oxplow's MCP server rides beside the person's own (local, project,
    /// user, plugin servers and connectors) unless they ask for it alone:
    /// `mcpServers` is `all` by default and `strict` adds
    /// `--strict-mcp-config`.
    #[test]
    fn the_persons_mcp_servers_stay_unless_strict_is_asked_for() {
        let h = harness("oxplow:claude-code", "claude");
        let cmd_with = |config: serde_json::Value| {
            pty(&launch_in(h.as_ref(), None, None, &config).launch).to_string()
        };
        for config in [
            serde_json::json!({}),
            serde_json::json!({ "mcpServers": "all" }),
            serde_json::json!({ "mcpServers": "" }),
        ] {
            let cmd = cmd_with(config.clone());
            assert!(cmd.contains("--mcp-config"), "{config}: {cmd}");
            assert!(!cmd.contains("--strict-mcp-config"), "{config}: {cmd}");
        }
        let cmd = cmd_with(serde_json::json!({ "mcpServers": "strict" }));
        assert!(
            cmd.contains("--mcp-config") && cmd.contains("--strict-mcp-config"),
            "{cmd}"
        );
    }

    /// A value that is neither is refused, naming the choices, rather than
    /// guessed at.
    #[test]
    fn an_unknown_mcp_servers_value_is_a_config_error() {
        let h = harness("oxplow:claude-code", "claude");
        let err = crate::test_launch::try_launch_in(
            h.as_ref(),
            &serde_json::json!({ "mcpServers": "some" }),
        )
        .err()
        .expect("refused");
        assert!(
            matches!(&err, HarnessError::Config(m) if m.contains("mcpServers") && m.contains("strict")),
            "{err:?}"
        );
    }

    /// It declares its settings, so Settings shows them with no special case.
    #[test]
    fn it_declares_its_settings() {
        let h = harness("oxplow:claude-code", "claude");
        let keys: Vec<String> = h.settings().into_iter().map(|s| s.key).collect();
        assert_eq!(keys, ["mcpServers", "model", "effort"]);
    }

    /// The `model` and `effort` settings ride `--model` / `--effort`; blank
    /// or unset passes nothing, so the person's own Claude Code choice
    /// stands.
    #[test]
    fn model_and_effort_ride_their_flags_and_blank_passes_nothing() {
        let h = harness("oxplow:claude-code", "claude");
        let cmd_with = |config: serde_json::Value| {
            pty(&launch_in(h.as_ref(), None, None, &config).launch).to_string()
        };
        let cmd = cmd_with(serde_json::json!({ "model": "opus", "effort": " high " }));
        assert!(
            cmd.contains(r" --model '\''opus'\''") && cmd.contains(r" --effort '\''high'\''"),
            "{cmd}"
        );
        for config in [
            serde_json::json!({}),
            serde_json::json!({ "model": "", "effort": "  " }),
        ] {
            let cmd = cmd_with(config);
            assert!(
                !cmd.contains("--model") && !cmd.contains("--effort"),
                "{cmd}"
            );
        }
    }

    /// A fork resumes a copy of the saved conversation under a new id.
    #[test]
    fn a_fork_resumes_a_copy() {
        let h = harness("oxplow:claude-code", "claude");
        let cmd = pty(&crate::test_launch::launch_fork(h.as_ref(), "saved").launch).to_string();
        assert!(
            cmd.contains("--resume '\\''saved'\\'' --fork-session"),
            "{cmd}"
        );
        let plain = pty(&launch_in(h.as_ref(), Some("saved"), None, &serde_json::json!({})).launch)
            .to_string();
        assert!(!plain.contains("--fork-session"), "{plain}");
    }

    /// A resume id whose transcript is gone is still resumed — never
    /// replaced by a fresh conversation — and flagged, so a failed resume
    /// can say why.
    #[test]
    fn a_missing_transcript_is_still_resumed_and_flagged() {
        let h = harness("oxplow:claude-code", "claude");
        let l = launch_in(h.as_ref(), Some("gone"), None, &serde_json::json!({}));
        assert!(!l.launch.transcript_missing, "no projects dir: can't tell");
        assert!(pty(&l.launch).contains("--resume"));
        let l = crate::test_launch::launch_with_home(h.as_ref(), "gone", |home, cwd| {
            fs::create_dir_all(home.join(".claude/projects").join(encode_cwd(cwd))).unwrap();
        });
        assert!(l.launch.transcript_missing);
        let cmd = pty(&l.launch);
        assert!(cmd.contains("--resume") && !cmd.contains("||"), "{cmd}");
    }

    /// The transcript is looked for where Claude keeps it: under
    /// `CLAUDE_CONFIG_DIR` when that is set, so a conversation outside the
    /// default directory isn't classified as missing.
    #[test]
    fn the_transcript_is_looked_for_in_the_effective_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let custom = tmp.path().join("custom");
        let cwd = "/repo/wt";
        let dir = custom.join("projects").join(encode_cwd(cwd));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("here.jsonl"), "{}").unwrap();
        assert_eq!(config_dir(&home, None), home.join(".claude"));
        assert_eq!(config_dir(&home, Some("".into())), home.join(".claude"));
        let effective = config_dir(&home, Some(custom.clone().into_os_string()));
        assert_eq!(effective, custom);
        assert_eq!(resume_state(&effective, cwd, "here"), ResumeState::Present);
        // The default dir doesn't have it, and isn't consulted.
        assert_eq!(
            resume_state(&config_dir(&home, None), cwd, "here"),
            ResumeState::Unknown
        );
    }

    /// Its saved conversations are the transcripts under its config dir's
    /// project folder for the worktree, newest first: each named by its
    /// last custom title, else its generated one, with the first thing the
    /// person typed (not a command's caveat); another worktree's aren't
    /// listed, and a folder that isn't there lists none.
    #[test]
    fn its_conversations_are_the_worktrees_transcripts() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let cwd = "/repo/wt";
        let dir = config_dir(home, None)
            .join("projects")
            .join(encode_cwd(cwd));
        fs::create_dir_all(&dir).unwrap();
        let line = |v: serde_json::Value| format!("{v}\n");
        let named = [
            line(json!({"type":"mode","mode":"normal"})),
            line(json!({"type":"user","timestamp":"2026-10-01T10:00:00.000Z","message":{"role":"user","content":"<local-command-caveat>ignore</local-command-caveat>"}})),
            line(json!({"type":"user","timestamp":"2026-10-01T10:00:01.000Z","message":{"role":"user","content":"Fix the login flow"}})),
            line(json!({"type":"ai-title","aiTitle":"Login flow fix"})),
            line(json!({"type":"custom-title","customTitle":"auth-work"})),
        ]
        .concat();
        fs::write(dir.join("aaa.jsonl"), named).unwrap();
        let generated = [
            line(json!({"type":"user","timestamp":"2026-10-02T09:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"Speed up the build"}]}})),
            line(json!({"type":"ai-title","aiTitle":"Faster build"})),
        ]
        .concat();
        fs::write(dir.join("bbb.jsonl"), generated).unwrap();
        fs::write(dir.join("ccc.jsonl"), "").unwrap();
        fs::write(dir.join("notes.txt"), "not a transcript").unwrap();
        let other = config_dir(home, None)
            .join("projects")
            .join(encode_cwd("/repo/other"));
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("zzz.jsonl"), "").unwrap();
        // Newest first: ccc, bbb, aaa.
        let set_mtime = |name: &str, secs: u64| {
            let f = fs::File::options()
                .write(true)
                .open(dir.join(name))
                .unwrap();
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                .unwrap();
        };
        set_mtime("aaa.jsonl", 1_000);
        set_mtime("bbb.jsonl", 2_000);
        set_mtime("ccc.jsonl", 3_000);

        let found = transcripts(&dir, 10).unwrap();
        let summary: Vec<(&str, Option<&str>, Option<&str>)> = found
            .iter()
            .map(|c| (c.id.as_str(), c.title.as_deref(), c.first_prompt.as_deref()))
            .collect();
        assert_eq!(
            summary,
            [
                ("ccc", None, None),
                ("bbb", Some("Faster build"), Some("Speed up the build")),
                ("aaa", Some("auth-work"), Some("Fix the login flow")),
            ]
        );
        assert_eq!(
            found[2].started_at.map(|t| t.to_string()).as_deref(),
            Some("2026-10-01T10:00:00.000000Z")
        );
        assert!(found[1].size_bytes.unwrap() > 0);
        assert_eq!(transcripts(&dir, 1).unwrap().len(), 1);
        assert!(transcripts(&home.join("absent"), 10).unwrap().is_empty());
    }

    #[test]
    fn the_otel_env_points_the_exporter_at_the_receiver() {
        let ep = Endpoints {
            hook_base_url: "http://127.0.0.1:9/hook".into(),
            mcp_endpoint_url: "http://127.0.0.1:9/mcp".into(),
            otlp_base_url: "http://127.0.0.1:9".into(),
            hook_token: "tok123".into(),
        };
        let env: std::collections::HashMap<String, String> = otel_env(&ep).into_iter().collect();
        assert_eq!(env["OTEL_METRICS_EXPORTER"], "otlp");
        assert_eq!(env["OTEL_EXPORTER_OTLP_PROTOCOL"], "http/protobuf");
        assert_eq!(env["OTEL_EXPORTER_OTLP_ENDPOINT"], "http://127.0.0.1:9");
        assert_eq!(
            env["OTEL_EXPORTER_OTLP_HEADERS"],
            "Authorization=Bearer tok123"
        );
        assert_eq!(env["OTEL_METRIC_EXPORT_INTERVAL"], "10000");
        assert_eq!(
            env["OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE"],
            "delta"
        );
    }

    fn run(resume: Resume) -> String {
        command(Command {
            cwd: "/repo",
            resume,
            // Not found on PATH, so it carries a preflight of its own.
            program: None,
            plugin_dir: None,
            system_prompt: None,
            mcp_config: None,
            strict_mcp: false,
            model: None,
            effort: None,
        })
    }

    #[test]
    fn a_fresh_session_has_no_resume() {
        let cmd = run(Resume::Fresh);
        assert!(cmd.starts_with("sh -lc ") && cmd.contains("exec claude"));
        assert!(!cmd.contains("--resume"));
        assert!(cmd.contains("command -v claude"));
    }

    /// A saved session is resumed by exec, with no fallback: a failure
    /// ends the PTY and is reported, never answered with a fresh session.
    #[test]
    fn a_saved_resume_is_execd_with_no_fallback() {
        let saved = run(Resume::Saved(resume_args(crate::shared::Saved {
            id: "sess-1",
            fork: false,
        })));
        let (_, resumed) = saved.split_once("exit 127; }; ").unwrap();
        assert!(resumed.starts_with("exec claude --resume"), "{saved}");
        assert!(!saved.contains("||") || !resumed.contains("||"), "{saved}");
        assert!(!saved.contains("starting a fresh one"), "{saved}");
    }

    /// The launch resumes by exec when Claude's transcript is there.
    #[test]
    fn a_present_transcript_is_resumed_by_exec() {
        let h = harness("oxplow:claude-code", "claude");
        let l = crate::test_launch::launch_with_home(h.as_ref(), "here", |home, cwd| {
            let dir = home.join(".claude/projects").join(encode_cwd(cwd));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("here.jsonl"), "{}").unwrap();
        });
        assert!(!l.launch.transcript_missing);
        let cmd = pty(&l.launch);
        assert!(cmd.contains("exec '") && cmd.contains("--resume"), "{cmd}");
        assert!(!cmd.contains("||"), "{cmd}");
    }

    #[test]
    fn encodes_path_separators_and_dots() {
        assert_eq!(
            encode_cwd("/Users/nv/src/nvoxland/oxplow"),
            "-Users-nv-src-nvoxland-oxplow"
        );
        assert_eq!(encode_cwd("/a/b.c_d"), "-a-b-c-d");
    }

    /// A transcript that can't be looked at (its folder unreadable) is not
    /// a transcript that isn't there: the first is unknown, so a resume
    /// isn't called stale on a guess.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_transcript_dir_is_unknown_not_missing() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = tempfile::tempdir().unwrap();
        let cwd = "/repo/wt";
        let config = tmp.path().join(".claude");
        let dir = config.join("projects").join(encode_cwd(cwd));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("sess-1.jsonl"), "{}").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        // A process that can read it anyway (root) can't show this.
        let readable = fs::read_dir(&dir).is_ok();
        let state = resume_state(&config, cwd, "sess-1");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert_eq!(state, ResumeState::Unknown);
        }
    }

    /// The project's own folder of Claude's config dir, named as Claude
    /// names it: where its memories are (`root: agent:claude`).
    #[test]
    fn the_project_data_dir_is_the_projects_folder_claude_names() {
        let h = super::super::built_in("oxplow:claude-code", "claude", "Claude").unwrap();
        let dir = h.project_data_dir(Path::new("/home/me"), Path::new("/Users/me/src/my.app"));
        if std::env::var_os("CLAUDE_CONFIG_DIR").is_none_or(|v| v.is_empty()) {
            assert_eq!(
                dir,
                Some(PathBuf::from(
                    "/home/me/.claude/projects/-Users-me-src-my-app"
                ))
            );
        }
        // Codex and opencode keep none oxplow reads.
        for (entry, id) in [
            ("oxplow:codex-cli", "codex"),
            ("oxplow:opencode", "opencode"),
        ] {
            let h = super::super::built_in(entry, id, id).unwrap();
            assert_eq!(
                h.project_data_dir(Path::new("/home/me"), Path::new("/p")),
                None
            );
        }
    }

    #[test]
    fn resume_state_reads_the_transcript_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = "/repo/wt";
        let dir = tmp.path().join(".claude/projects").join(encode_cwd(cwd));
        let config = tmp.path().join(".claude");
        assert_eq!(resume_state(&config, cwd, "x"), ResumeState::Unknown);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(resume_state(&config, cwd, "gone"), ResumeState::Missing);
        fs::write(dir.join("sess-123.jsonl"), "{}").unwrap();
        assert_eq!(resume_state(&config, cwd, "sess-123"), ResumeState::Present);
        assert_eq!(resume_state(&config, cwd, ""), ResumeState::Unknown);
    }

    fn plugin(project: &Path, text: &AgentText) -> PathBuf {
        write_plugin(project, "http://h/hook", text).unwrap()
    }

    #[test]
    fn write_plugin_emits_expected_files() {
        let tmp = TempDir::new().unwrap();
        let dir = plugin(tmp.path(), &oxplow_agent_text::core_text());
        for file in [
            ".claude-plugin/plugin.json",
            "hooks/hooks.json",
            "commands/configure.md",
        ] {
            assert!(dir.join(file).exists(), "missing {file}");
        }
        for skill in oxplow_agent_text::core_text().skills {
            assert!(
                dir.join("skills")
                    .join(&skill.name)
                    .join("SKILL.md")
                    .exists(),
                "missing skill {}",
                skill.name
            );
        }
    }

    /// What's offered is installed; a skill or command oxplow wrote that
    /// isn't offered any more (retired, or its extension's implementation
    /// not active) leaves on the next refresh; a person's own stays.
    #[test]
    fn what_is_no_longer_offered_is_removed() {
        let tmp = TempDir::new().unwrap();
        let mut text = oxplow_agent_text::core_text();
        text.skills.push(Text {
            name: "tasks".into(),
            body: "---\nname: tasks\ndescription: d\n---\n".into(),
            ..Default::default()
        });
        text.commands.push(Text {
            name: "next-task".into(),
            body: "next".into(),
            ..Default::default()
        });
        let dir = plugin(tmp.path(), &text);
        let skills = dir.join("skills");
        let commands = dir.join("commands");
        fs::create_dir_all(skills.join("someone-elses")).unwrap();
        fs::write(skills.join("someone-elses").join("SKILL.md"), "x").unwrap();
        assert!(skills.join("tasks").join("SKILL.md").exists());
        assert!(commands.join("next-task.md").exists());
        let h = harness("oxplow:claude-code", "claude");
        crate::test_launch::block(
            h.refresh_text(&project_only(tmp.path()), &oxplow_agent_text::core_text()),
        )
        .unwrap();
        assert!(!skills.join("tasks").exists());
        assert!(!commands.join("next-task.md").exists());
        assert!(skills.join("someone-elses").exists());
        assert!(skills.join("oxplow-runtime").join("SKILL.md").exists());
        assert!(commands.join("configure.md").exists());
    }

    /// A refresh rewrites a plugin already on disk and creates none.
    #[test]
    fn refresh_text_rewrites_only_runtimes_already_on_disk() {
        let tmp = TempDir::new().unwrap();
        let h = harness("oxplow:claude-code", "claude");
        let text = oxplow_agent_text::core_text();
        crate::test_launch::block(h.refresh_text(&project_only(tmp.path()), &text)).unwrap();
        assert!(!project_only(tmp.path())
            .runtime_dir
            .join(PLUGIN_DIR)
            .exists());
        let skills = project_only(tmp.path())
            .runtime_dir
            .join(PLUGIN_DIR)
            .join("skills");
        fs::create_dir_all(skills.join("oxplow-extension")).unwrap();
        fs::write(skills.join("oxplow-extension/SKILL.md"), "stale").unwrap();
        crate::test_launch::block(h.refresh_text(&project_only(tmp.path()), &text)).unwrap();
        for skill in &text.skills {
            assert_eq!(
                fs::read_to_string(skills.join(&skill.name).join("SKILL.md")).unwrap(),
                skill.body
            );
        }
    }

    #[test]
    fn shipped_plugin_files_never_mention_dot_context() {
        // `.context/` is THIS repo's own docs convention — it must never
        // leak into the skills / prompts / hooks / commands oxplow writes
        // into a user's project (those docs don't exist downstream).
        let tmp = TempDir::new().unwrap();
        plugin(tmp.path(), &oxplow_agent_text::core_text());
        let mut offenders = Vec::new();
        let mut stack = vec![tmp.path().to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if let Ok(body) = fs::read_to_string(&path) {
                    if body.contains(".context") {
                        offenders.push(path.display().to_string());
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "emitted plugin files mention .context: {offenders:?}"
        );
    }

    #[test]
    fn manifest_name_drives_oxplow_command_prefix() {
        // The plugin `name` is the Claude Code command/skill prefix:
        // commands surface as `/<name>:<command>`. Keep it `oxplow`
        // so users type `/oxplow:configure`, not `/oxplow-runtime:…`.
        let tmp = TempDir::new().unwrap();
        let dir = plugin(tmp.path(), &oxplow_agent_text::core_text());
        let body = fs::read_to_string(dir.join(".claude-plugin/plugin.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["name"], "oxplow");
    }

    #[test]
    fn hooks_json_contains_pretooluse_with_matcher() {
        let v = build_hooks_json("http://h/hook");
        let pre = &v["hooks"]["PreToolUse"][0];
        assert_eq!(pre["matcher"], "*");
        let entry = &pre["hooks"][0];
        assert_eq!(entry["type"], "http");
        assert_eq!(entry["url"], "http://h/hook/PreToolUse");
        // The bearer is the whole of who a hook comes from.
        assert_eq!(
            entry["headers"],
            serde_json::json!({ "Authorization": "Bearer $OXPLOW_HOOK_TOKEN" })
        );
        assert_eq!(
            entry["allowedEnvVars"],
            serde_json::json!(["OXPLOW_HOOK_TOKEN"])
        );
    }

    /// The events oxplow only observes (subagents, Claude's own task list,
    /// compaction) are registered too, so their payloads reach the hook
    /// endpoint (acked unread, dumped under `OXPLOW_HOOK_DEBUG`).
    #[test]
    fn hooks_json_registers_the_observed_events() {
        let v = build_hooks_json("http://h/hook");
        for event in [
            "SubagentStart",
            "SubagentStop",
            "TaskCreated",
            "TaskCompleted",
            "PreCompact",
            "PostCompact",
            "Notification",
            "PermissionRequest",
        ] {
            assert_eq!(
                v["hooks"][event][0]["hooks"][0]["url"],
                format!("http://h/hook/{event}"),
                "{event}"
            );
        }
    }

    #[test]
    fn mcp_config_uses_http_transport() {
        let v = build_mcp_config("http://127.0.0.1:8/mcp", "tok");
        assert_eq!(v["mcpServers"]["oxplow"]["type"], "http");
        assert_eq!(v["mcpServers"]["oxplow"]["url"], "http://127.0.0.1:8/mcp");
    }

    #[test]
    fn mcp_config_inlines_literal_bearer_token() {
        // Regression: Claude Code does not env-var-interpolate MCP
        // header values, so the token must land in the file as a
        // literal string — not "Bearer $OXPLOW_HOOK_TOKEN".
        let v = build_mcp_config("http://x/mcp", "abc123");
        assert_eq!(
            v["mcpServers"]["oxplow"]["headers"],
            serde_json::json!({ "Authorization": "Bearer abc123" })
        );
    }

    #[test]
    fn write_plugin_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let text = oxplow_agent_text::core_text();
        write_plugin(tmp.path(), "http://h/hook", &text).unwrap();
        let dir = write_plugin(tmp.path(), "http://h2/hook", &text).unwrap();
        let body = fs::read_to_string(dir.join("hooks/hooks.json")).unwrap();
        assert!(body.contains("http://h2/hook"));
        // No file every session shares holds a bearer.
        assert!(!dir.join("mcp-config.json").exists());
    }

    const ASSISTANT_LINE: &str = r#"{"type":"assistant","message":{"model":"claude-opus-4-8","usage":{"input_tokens":100,"output_tokens":20,"cache_creation_input_tokens":50,"cache_read_input_tokens":200}}}"#;

    /// A prompt line (string content).
    fn user_line(text: &str) -> String {
        serde_json::json!({"type": "user", "message": {"content": text}}).to_string()
    }

    /// An assistant line for message `id` with the given cumulative usage.
    /// Claude writes one per content block, each repeating id and usage.
    fn assistant_id_line(id: &str, input: i64, output: i64) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "id": id,
                "model": "claude-opus-4-8",
                "usage": {"input_tokens": input, "output_tokens": output},
            },
        })
        .to_string()
    }

    /// A Stop names the effort in its body, and the transcript tail's newest
    /// real assistant line the model and the context it ended on (the
    /// input, cache reads and cache writes of its request); either is left
    /// out when Claude doesn't give it. The window isn't in the transcript.
    /// Claude posts `StopFailure` instead of `Stop` when an API error ends
    /// the turn: the turn errored, with the error's words, and the message
    /// it carries is that error, not an answer. It is a hook it posts.
    #[test]
    fn a_stop_failure_ends_the_turn_errored() {
        let h = harness("oxplow:claude-code", "claude");
        let body = json!({
            "hook_event_name": "StopFailure",
            "error": "rate_limit",
            "error_details": "429 Too Many Requests",
            "last_assistant_message": "API Error: Rate limit reached",
        });
        let run = crate::test_launch::block(h.turn_run(&body)).unwrap();
        assert_eq!(run.outcome, Some(oxplow_domain::hook::TurnOutcome::Errored));
        assert_eq!(
            run.error.as_deref(),
            Some("rate_limit: 429 Too Many Requests")
        );
        assert_eq!(h.reading(&body).final_message, None);
        assert!(HOOK_EVENTS.contains(&"StopFailure"));
    }

    /// Claude posts `PostToolUseFailure`, not `PostToolUse`, for a call that
    /// failed: it is asked for, for every tool.
    #[test]
    fn a_failed_calls_hook_is_registered_for_every_tool() {
        let hooks = build_hooks_json("http://127.0.0.1:1/hook");
        assert_eq!(hooks["hooks"]["PostToolUseFailure"][0]["matcher"], "*");
    }

    #[test]
    fn a_stop_names_the_effort_and_the_transcript_names_the_model() {
        let h = harness("oxplow:claude-code", "claude");
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("t.jsonl");
        let assistant = |model: &str, input: u64| {
            json!({"type":"assistant","message":{"model":model,"usage":{
                "input_tokens":input,"cache_read_input_tokens":40_000,
                "cache_creation_input_tokens":2_000,"output_tokens":9}}})
        };
        let lines = [
            assistant("claude-sonnet-5-5", 1),
            assistant("claude-opus-4-8", 10_000),
            // Claude's own placeholder is no model the person chose.
            assistant("<synthetic>", 0),
        ]
        .map(|l| format!("{l}\n"))
        .concat();
        fs::write(&path, format!("{lines}half a li")).unwrap();
        let stop = json!({"effort":{"level":"high"},"transcript_path":path});
        let run = crate::test_launch::block(h.turn_run(&stop)).unwrap();
        assert_eq!(run.model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(run.effort.as_deref(), Some("high"));
        assert_eq!(run.context_tokens, Some(52_000));
        assert_eq!(run.context_window, None);

        // No effort, no transcript: nothing to say.
        assert_eq!(crate::test_launch::block(h.turn_run(&json!({}))), None);
        let missing = json!({"transcript_path": tmp.path().join("gone.jsonl")});
        assert_eq!(crate::test_launch::block(h.turn_run(&missing)), None);
    }

    #[test]
    fn a_turn_sums_its_assistant_lines_and_skips_the_rest() {
        let h = harness("oxplow:claude-code", "claude");
        let content = format!(
            "{}\n{ASSISTANT_LINE}\nnot json at all\n{ASSISTANT_LINE}\n",
            user_line("hi")
        );
        let turns = crate::test_launch::block(h.turns(&content, None)).turns;
        assert_eq!(turns.len(), 1);
        let d = &turns[0].usage;
        assert_eq!(
            (
                d.message_count,
                d.input_tokens,
                d.output_tokens,
                d.cache_creation_input_tokens,
                d.cache_read_input_tokens
            ),
            (2, 200, 40, 100, 400)
        );
        assert_eq!(d.model.as_deref(), Some("claude-opus-4-8"));
        assert!(
            crate::test_launch::block(h.turns("{\"type\":\"user\"}\n", None))
                .turns
                .is_empty()
        );
    }

    #[test]
    fn a_message_counts_once_however_many_lines_carry_it() {
        let line = assistant_id_line("msg_a", 10, 583);
        let content = format!("{}\n{line}\n{line}\n{line}\n", user_line("prompt"));
        let turns = transcript_turns(&content, None).0;
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].usage.output_tokens, 583, "counted once");
        assert_eq!(turns[0].usage.input_tokens, 10);
        assert_eq!(turns[0].usage.message_count, 1);
    }

    #[test]
    fn a_message_ending_one_read_is_skipped_at_the_head_of_the_next() {
        let line = assistant_id_line("msg_a", 10, 583);
        let (first, last) = transcript_turns(&format!("{}\n{line}\n", user_line("p")), None);
        assert_eq!(last.as_deref(), Some("msg_a"));
        assert_eq!(first[0].usage.output_tokens, 583);
        let next = assistant_id_line("msg_b", 1, 5);
        let (second, last) = transcript_turns(&format!("{line}\n{next}\n"), last.as_deref());
        assert_eq!(second[0].usage.output_tokens, 5, "msg_a not counted again");
        assert_eq!(last.as_deref(), Some("msg_b"));
        // Nothing new: the id stays.
        assert_eq!(
            transcript_turns("", Some("msg_b")).1.as_deref(),
            Some("msg_b")
        );
    }

    /// `/branch` starts a transcript with a copy of the conversation it
    /// leaves, each line naming the one it copies (`forkedFrom`): those
    /// tokens are counted where they were spent.
    #[test]
    fn the_lines_a_branch_copied_are_not_counted_again() {
        let copied = |line: String| {
            let mut v: serde_json::Value = serde_json::from_str(&line).unwrap();
            v["forkedFrom"] = json!({"sessionId": "s0", "messageUuid": "m0"});
            v.to_string()
        };
        let content = [
            copied(user_line("before")),
            copied(assistant_id_line("msg_a", 10, 583)),
            user_line("after"),
            assistant_id_line("msg_b", 1, 5),
        ]
        .join("\n");
        let (turns, _) = transcript_turns(&content, None);
        assert_eq!(turns.len(), 1, "{turns:?}");
        assert_eq!(turns[0].prompt.as_deref(), Some("after"));
        assert_eq!(turns[0].usage.output_tokens, 5);
    }

    /// Lines Claude writes as `user` that are no prompt a person typed
    /// open no turn: the interrupt marker and a meta line (a command's
    /// echo, a caveat).
    #[test]
    fn an_interrupt_marker_and_a_meta_line_open_no_turn() {
        let marker = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "text", "text": "[Request interrupted by user for tool use]"}]}
        })
        .to_string();
        let meta = serde_json::json!({
            "type": "user",
            "isMeta": true,
            "message": {"content": "Caveat: the messages below were generated by the user"}
        })
        .to_string();
        let content = format!(
            "{}\n{ASSISTANT_LINE}\n{marker}\n{meta}\n{ASSISTANT_LINE}\n",
            user_line("real prompt"),
        );
        let turns = transcript_turns(&content, None).0;
        assert_eq!(turns.len(), 1, "{turns:?}");
        assert_eq!(turns[0].prompt.as_deref(), Some("real prompt"));
        assert_eq!(turns[0].usage.message_count, 2);
    }

    /// A compaction in a turn writes its summary as a `user` line, and the
    /// turn goes on: what follows is still that prompt's. A command Claude
    /// Code runs itself (`/model`, `!ls`) writes its echo and its output so
    /// too: no turn, unless the agent answers it.
    #[test]
    fn a_compaction_and_a_local_command_open_no_turn() {
        let summary = serde_json::json!({
            "type": "user",
            "isCompactSummary": true,
            "message": {"content": "This session is being continued from …"}
        })
        .to_string();
        let model = [
            user_line(
                "<command-name>/model</command-name>\n<command-message>model</command-message>",
            ),
            user_line("<local-command-stdout>Set model to opus</local-command-stdout>"),
        ]
        .join("\n");
        let shell = [
            user_line("<bash-input>ls</bash-input>"),
            user_line("<bash-stdout>a.txt</bash-stdout><bash-stderr></bash-stderr>"),
        ]
        .join("\n");
        let custom = user_line(
            "<command-message>deploy</command-message>\n<command-name>/deploy</command-name>",
        );
        let line = |id: &str| {
            ASSISTANT_LINE.replace("\"message\":{", &format!("\"message\":{{\"id\":\"{id}\","))
        };
        let content = [
            user_line("real prompt"),
            line("m1"),
            summary,
            line("m2"),
            model.clone(),
            user_line("second"),
            line("m3"),
            shell.clone(),
            line("m4"),
            custom,
            line("m5"),
            model,
            shell,
        ]
        .join("\n");
        let turns = transcript_turns(&content, None).0;
        let read: Vec<(&str, i64)> = turns
            .iter()
            .map(|t| (t.prompt.as_deref().unwrap_or(""), t.usage.message_count))
            .map(|(p, n)| (p.lines().next().unwrap_or(""), n))
            .collect();
        assert_eq!(
            read,
            [
                ("real prompt", 2),
                ("second", 1),
                ("<bash-input>ls</bash-input>", 1),
                ("<command-message>deploy</command-message>", 1),
            ]
        );
    }

    #[test]
    fn each_prompt_opens_a_turn() {
        let content = format!(
            "{}\n{ASSISTANT_LINE}\n{}\n{ASSISTANT_LINE}\n",
            user_line("prompt A"),
            user_line("prompt B"),
        );
        let turns = crate::test_launch::block(
            harness("oxplow:claude-code", "claude").turns(&content, None),
        )
        .turns;
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].prompt.as_deref(), Some("prompt A"));
        assert_eq!(turns[0].usage.input_tokens, 100);
        assert_eq!(turns[1].prompt.as_deref(), Some("prompt B"));
        assert_eq!(turns[1].usage.model.as_deref(), Some("claude-opus-4-8"));
    }

    #[test]
    fn tool_result_user_messages_do_not_open_a_turn() {
        let tool_result = serde_json::json!({
            "type": "user",
            "message": {"content": [{"type": "tool_result", "content": "ok"}]}
        })
        .to_string();
        let content = format!(
            "{}\n{ASSISTANT_LINE}\n{tool_result}\n{ASSISTANT_LINE}\n",
            user_line("real prompt"),
        );
        let turns = transcript_turns(&content, None).0;
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].prompt.as_deref(), Some("real prompt"));
        assert_eq!(turns[0].usage.message_count, 2);
    }

    #[test]
    fn a_prompt_joins_text_blocks_and_skips_tool_results() {
        let arr = serde_json::json!({"content": [
            {"type": "text", "text": "hello"},
            {"type": "tool_result", "content": "ignored"},
            {"type": "text", "text": "world"},
        ]});
        assert_eq!(user_prompt(&arr).as_deref(), Some("hello\nworld"));
        let only_tool = serde_json::json!({"content": [{"type": "tool_result"}]});
        assert!(user_prompt(&only_tool).is_none());
        assert!(user_prompt(&serde_json::json!({"content": "   "})).is_none());
    }

    /// Its token counter's four kinds, the model falling back to the
    /// resource; another metric, an unknown kind and a non-positive count
    /// read as nothing.
    #[test]
    fn the_token_counter_maps_its_four_kinds() {
        use oxplow_domain::agent::observe::{AttrValue, Attrs};
        let h = harness("oxplow:claude-code", "claude");
        let resource = Attrs(vec![("model".into(), AttrValue::Str("claude-x".into()))]);
        let read = |metric: &str, kind: &str, value: i64| {
            let a = Attrs(vec![("type".into(), AttrValue::Str(kind.into()))]);
            crate::test_launch::block(h.token_readings(&[OtlpRecord::Point {
                metric: metric.into(),
                value,
                attributes: a.clone(),
                resource: resource.clone(),
                time_unix_nano: 9,
                start_time_unix_nano: 3,
            }]))
        };
        for (kind, want) in [
            ("input", TokenKind::Input),
            ("output", TokenKind::Output),
            ("cacheRead", TokenKind::CacheRead),
            ("cacheCreation", TokenKind::CacheCreation),
        ] {
            assert_eq!(
                read(TOKEN_METRIC, kind, 5),
                vec![TokenReading {
                    model: "claude-x".into(),
                    kind: want,
                    value: 5,
                    at_unix_nano: 9,
                    from_unix_nano: 3,
                }]
            );
        }
        assert!(read("claude_code.cost.usage", "input", 5).is_empty());
        assert!(read(TOKEN_METRIC, "total", 5).is_empty());
        assert!(read(TOKEN_METRIC, "input", 0).is_empty());
        assert!(read(TOKEN_METRIC, "input", -5).is_empty());
    }

    /// With nothing on PATH or in the common dirs, Claude Code's own
    /// self-contained install is used.
    #[test]
    fn its_local_install_is_the_fallback() {
        let home = TempDir::new().unwrap();
        assert_eq!(local_install(home.path()), None);
        let bin = home.path().join(".claude/local/claude");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "").unwrap();
        assert_eq!(
            local_install(home.path()),
            Some(bin.to_string_lossy().into_owned())
        );
    }
}
