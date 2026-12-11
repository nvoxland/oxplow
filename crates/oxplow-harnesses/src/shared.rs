//! What the harnesses share: shell quoting, the launch command's shape,
//! writing skills and commands into a runtime, and the hook answer's shape.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use oxplow_domain::agent::harness::HarnessError;
use oxplow_domain::agent::observe::HookAnswer;
use oxplow_domain::agent::text::Text;
use oxplow_domain::agent::tool::{ToolKind, ToolUse};
use oxplow_domain::hook::RunningWork;
use oxplow_domain::HookKind;
use serde_json::json;

/// POSIX single-quote escape: wraps `'`, replaces internal `'` with
/// `'\''`.
pub fn shell_escape(s: &str) -> String {
    let escaped = s.replace('\'', r"'\''");
    format!("'{escaped}'")
}

/// What to exec, plus a preflight to run before it.
///
/// With a resolved absolute path there's nothing to check — PATH is out of
/// the picture. Without one we keep the bare name, because resolution is a
/// heuristic and the login shell may still find it, but we first test PATH
/// so a miss reports the actual cause: a bare `sh: claude: command not
/// found` lands under the stale-resume notice and reads as a session
/// problem.
pub fn program_and_guard(program: Option<&str>, bin: &str) -> (String, String) {
    match program {
        Some(path) => (shell_escape(path), String::new()),
        None => {
            let msg = format!(
                "[oxplow] agent CLI '{bin}' not found on PATH. If oxplow was launched from the \
                 Finder or the launcher it does not inherit your shell PATH (and `sh -l` does not \
                 read ~/.zshrc) — install {bin} to a standard location, or launch oxplow from a \
                 terminal. See DEV.md."
            );
            let guard = format!(
                "command -v {bin} >/dev/null 2>&1 || {{ echo {} >&2; exit 127; }}; ",
                shell_escape(&msg)
            );
            (bin.to_string(), guard)
        }
    }
}

/// The saved conversation a launch continues: its id, and whether as a
/// copy (a fork) rather than itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saved<'a> {
    pub id: &'a str,
    pub fork: bool,
}

/// A text setting (`agentConfig.<harness>.<key>`) the person filled in:
/// trimmed, and `None` when unset or blank.
pub fn setting<'a>(config: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    config
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// What `input` continues, if anything.
pub fn saved(input: &oxplow_domain::agent::harness::LaunchInput) -> Option<Saved<'_>> {
    input
        .resume
        .as_deref()
        .filter(|r| !r.is_empty())
        .map(|id| Saved {
            id,
            fork: input.fork,
        })
}

/// A session started fresh, or resumed: the harness's own session `args`
/// (`--resume <id>`).
pub enum Resume {
    Fresh,
    Saved(String),
}

/// `exec <base>`, resuming as `resume` says. The harness's process is the
/// session's, and whatever it exits with ends the PTY: a resume that
/// fails is reported to the person and never replaced by a fresh
/// conversation (only `agent_session.start_fresh` makes one).
pub fn resume_or_fresh(base: &str, resume: Resume) -> String {
    match resume {
        Resume::Fresh => format!("exec {base}"),
        Resume::Saved(args) => format!("exec {base} {args}"),
    }
}

/// `cd <cwd> && <guard><command>`, as one login shell runs it.
pub fn in_shell(cwd: &str, guard: &str, command: &str) -> String {
    let inner = format!("cd {} && {guard}{command}", shell_escape(cwd));
    format!("sh -lc {}", shell_escape(&inner))
}

/// A TOML string for a `--config key=value` override.
pub fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `answer` in Claude Code's hook-response shape, which Codex's hooks and
/// opencode's bridge speak too: `{}` for nothing to say, else a
/// `hookSpecificOutput` naming the event. The wording inside is core's
/// (pinned by the control plane's goldens).
pub fn render(answer: &HookAnswer) -> serde_json::Value {
    match answer {
        HookAnswer::Ack => json!({}),
        HookAnswer::Deny { reason } => json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason,
            }
        }),
        HookAnswer::Context { event, text } => json!({
            "hookSpecificOutput": {
                "hookEventName": event_name(*event),
                "additionalContext": text,
            }
        }),
    }
}

/// The hook event's name on the wire.
fn event_name(kind: HookKind) -> &'static str {
    match kind {
        HookKind::UserPromptSubmit => "UserPromptSubmit",
        HookKind::PreToolUse => "PreToolUse",
        HookKind::PostToolUse => "PostToolUse",
        HookKind::PostToolUseFailure => "PostToolUseFailure",
        HookKind::Stop => "Stop",
        HookKind::Interrupt => "Interrupt",
        HookKind::SessionStart => "SessionStart",
        HookKind::SessionEnd => "SessionEnd",
        HookKind::Notification => "Notification",
        HookKind::PermissionRequest => "PermissionRequest",
        HookKind::SubagentStart => "SubagentStart",
        HookKind::SubagentStop => "SubagentStop",
        HookKind::PostCompact => "PostCompact",
    }
}

/// The files an `apply_patch` names (`*** Add File: a`, `*** Update File:
/// b`, `*** Delete File: c`, `*** Move to: d`), from its patch text —
/// Codex's `command` (older: `input` or `patch`), OpenCode's `patchText` —
/// or an explicit `path`. Codex's and OpenCode's edit tools both take this
/// format.
pub fn patch_paths(input: &serde_json::Value) -> Vec<String> {
    let text = ["command", "input", "patch", "patchText"]
        .iter()
        .find_map(|k| input.get(*k).and_then(|v| v.as_str()))
        .unwrap_or_default();
    let mut paths: Vec<String> = text
        .lines()
        .filter_map(|l| {
            [
                "*** Add File: ",
                "*** Update File: ",
                "*** Delete File: ",
                "*** Move to: ",
            ]
            .iter()
            .find_map(|p| l.strip_prefix(p))
        })
        .map(|p| p.trim().to_string())
        .collect();
    if let Some(p) = input.get("path").and_then(|p| p.as_str()) {
        paths.push(p.to_string());
    }
    paths
}

/// The subagent a hook came from, when its body names one: Claude Code's
/// and Codex's `agent_id` / `agent_type` (and opencode's, as its bridge
/// sends a child session's).
pub fn subagent_of(body: &serde_json::Value) -> Option<oxplow_domain::agent::tool::Subagent> {
    let id = body.get("agent_id")?.as_str().filter(|s| !s.is_empty())?;
    Some(oxplow_domain::agent::tool::Subagent {
        id: id.into(),
        kind: body
            .get("agent_type")
            .and_then(|t| t.as_str())
            .map(str::to_string),
    })
}

/// What a Stop's turn left running: its `background_tasks`, the ones not
/// reported as finished (`status` other than `running` is left out). `None`
/// when the body has no list.
pub fn left_running(body: &serde_json::Value) -> Option<Vec<RunningWork>> {
    let tasks = body.get("background_tasks")?.as_array()?;
    let text = |t: &serde_json::Value, key: &str| {
        t.get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some(
        tasks
            .iter()
            .filter(|t| text(t, "status").is_none_or(|s| s == "running"))
            .filter_map(|t| {
                Some(RunningWork {
                    id: text(t, "id")?,
                    kind: text(t, "type"),
                    description: text(t, "description"),
                })
            })
            .collect(),
    )
}

/// The files a shell call's response says it changed:
/// `tool_response.bashEditDiff`'s `changedFiles` and `files[].filePath`,
/// each once. `moreFiles` (a longer list than it carries) adds nothing.
fn reported_files(body: &serde_json::Value) -> Vec<String> {
    let Some(diff) = body.pointer("/tool_response/bashEditDiff") else {
        return Vec::new();
    };
    let named = diff
        .get("changedFiles")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str());
    let diffed = diff
        .get("files")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
        .filter_map(|f| f.get("filePath")?.as_str());
    let mut out: Vec<String> = Vec::new();
    for path in named.chain(diffed).filter(|p| !p.is_empty()) {
        if !out.iter().any(|o| o == path) {
            out.push(path.to_string());
        }
    }
    out
}

/// A hook body's meaning in Claude Code's shape (what Claude sends, and
/// what opencode's bridge translates its events to).
pub fn claude_shaped_reading(body: &serde_json::Value) -> oxplow_domain::hook::HookReading {
    let text = |k: &str| {
        body.get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let end_reason = text("reason");
    oxplow_domain::hook::HookReading {
        transcript: text("transcript_path"),
        final_message: text("last_assistant_message"),
        waits_on_person: matches!(
            body.get("notification_type").and_then(|t| t.as_str()),
            Some("permission_prompt" | "elicitation_dialog" | "agent_needs_input")
        ),
        notice: text("message"),
        compact_summary: text("compact_summary"),
        compact_trigger: text("trigger"),
        compaction: body.get("source").and_then(|s| s.as_str()) == Some("compact"),
        clears_conversation: end_reason.as_deref() == Some("clear"),
        end_reason,
    }
}

/// A tool hook's body in Claude Code's shape (`tool_name`, `tool_input`,
/// `tool_response`, or `error` for one that failed, `tool_use_id`) mapped onto oxplow's vocabulary — what
/// Claude Code sends, and what opencode's bridge translates its calls to.
pub fn claude_shaped_tool_use(body: &serde_json::Value) -> Option<ToolUse> {
    let name = body.get("tool_name")?.as_str()?.to_string();
    let kind = match name.as_str() {
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => ToolKind::Edit,
        "Bash" => ToolKind::Shell,
        "Task" | "Agent" => ToolKind::Subagent,
        "AskUserQuestion" => ToolKind::Ask,
        "ExitPlanMode" => ToolKind::Plan,
        "Read" => ToolKind::Read,
        "Grep" | "Glob" | "List" => ToolKind::Search,
        "WebFetch" | "WebSearch" => ToolKind::Fetch,
        n if n.starts_with("mcp__") => ToolKind::Mcp,
        _ => ToolKind::Other,
    };
    let input = body.get("tool_input");
    let field = |k: &str| input.and_then(|i| i.get(k)).and_then(|v| v.as_str());
    // Every key naming a file, not just the first: a null `file_path`
    // mustn't hide a `notebook_path`.
    let paths = ["file_path", "notebook_path", "path"]
        .iter()
        .filter_map(|k| field(k))
        .map(str::to_string)
        .collect();
    // A shell call's files the harness says it changed (Claude Code's
    // `bashEditDiff`): evidence when present, and its absence says nothing.
    let paths = if kind == ToolKind::Shell {
        reported_files(body)
    } else {
        paths
    };
    let command = (kind == ToolKind::Shell)
        .then(|| field("command"))
        .flatten()
        .map(str::to_string);
    let detail = field("command")
        .or_else(|| field("pattern"))
        .or_else(|| field("query"))
        .or_else(|| field("url"))
        .map(str::to_string);
    let question = field("question")
        .or_else(|| {
            input
                .and_then(|i| i.get("questions"))
                .and_then(|q| q.get(0))
                .and_then(|q| q.get("question"))
                .and_then(|q| q.as_str())
        })
        .map(str::to_string);
    let response = body.get("tool_response").filter(|r| !r.is_null());
    let error = body.get("error").and_then(|e| e.as_str());
    let exit_code = match error.filter(|_| kind == ToolKind::Shell) {
        Some(error) => exit_code_of(error),
        None => response.and_then(|r| {
            ["exit_code", "exitCode", "returnCode", "code"]
                .iter()
                .find_map(|k| r.get(*k).and_then(|x| x.as_i64()))
        }),
    };
    let ok = response.map(|r| {
        let failed = r
            .get("is_error")
            .or_else(|| r.get("isError"))
            .and_then(|e| e.as_bool())
            .unwrap_or(false);
        !failed && exit_code.is_none_or(|c| c == 0)
    });
    // A shell call with no exit code and no error says nothing of success.
    let ok = match (kind, ok, exit_code) {
        (ToolKind::Shell, Some(true), None) => None,
        (_, ok, _) => ok,
    };
    let ok = if error.is_some() { Some(false) } else { ok };
    Some(ToolUse {
        name,
        kind,
        paths,
        command,
        detail,
        call_id: body
            .get("tool_use_id")
            .and_then(|t| t.as_str())
            .map(str::to_string),
        duration_ms: body.get("duration_ms").and_then(|d| d.as_u64()),
        sent: None,
        started_job: None,
        ok,
        exit_code,
        question,
        subagent: subagent_of(body),
        input: body.get("tool_input").filter(|v| !v.is_null()).cloned(),
        output: response
            .cloned()
            .or_else(|| error.map(serde_json::Value::from)),
    })
}

/// The exit code a failed shell call's error names on its first line
/// (`Exit code 1`), as Claude Code writes it.
fn exit_code_of(error: &str) -> Option<i64> {
    let first = error.lines().next()?;
    first.strip_prefix("Exit code ")?.trim().parse().ok()
}

/// A runtime file that couldn't be written.
pub fn runtime(e: io::Error) -> HarnessError {
    HarnessError::Runtime(e.to_string())
}

/// The file in each skill folder oxplow writes: how it tells its own
/// from a person's when one is no longer offered.
const SKILL_MARKER: &str = ".oxplow";

/// Write each of `skills` as `<skills_dir>/<name>/SKILL.md` (its reference
/// files in `references/`), and remove
/// any other skill folder oxplow wrote there (one it no longer ships, or
/// an extension's no longer offered); a person's own stay.
pub fn write_skills(skills_dir: &Path, skills: &[Text]) -> io::Result<()> {
    if let Ok(entries) = fs::read_dir(skills_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().join(SKILL_MARKER).is_file() && !skills.iter().any(|s| s.name == name) {
                fs::remove_dir_all(entry.path())?;
            }
        }
    }
    for skill in skills {
        let dir = skills_dir.join(&skill.name);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("SKILL.md"), &skill.body)?;
        let references = dir.join("references");
        if references.exists() {
            fs::remove_dir_all(&references)?;
        }
        if !skill.references.is_empty() {
            fs::create_dir_all(&references)?;
            for reference in &skill.references {
                fs::write(
                    references.join(format!("{}.md", reference.name)),
                    &reference.body,
                )?;
            }
        }
        fs::write(dir.join(SKILL_MARKER), "")?;
    }
    Ok(())
}

/// Where a harness that finds skills only beside the directory it runs in
/// keeps oxplow's: the worktree's `.agents/skills/`, where agents look
/// for a repo's skills.
pub const WORKTREE_SKILLS_REL: &str = ".agents/skills";

/// [`write_skills`] into `workspace`'s [`WORKTREE_SKILLS_REL`], each
/// folder with a `*` `.gitignore` so it never reaches the person's
/// commits.
pub fn write_worktree_skills(workspace: &Path, skills: &[Text]) -> io::Result<()> {
    let skills_dir = workspace.join(WORKTREE_SKILLS_REL);
    write_skills(&skills_dir, skills)?;
    for skill in skills {
        fs::write(skills_dir.join(&skill.name).join(".gitignore"), "*\n")?;
    }
    Ok(())
}

/// [`write_worktree_skills`] for each of `workspaces` where oxplow wrote
/// skills before, creating none.
pub fn refresh_worktree_skills(workspaces: &[PathBuf], skills: &[Text]) -> io::Result<()> {
    for workspace in workspaces {
        let ours = fs::read_dir(workspace.join(WORKTREE_SKILLS_REL)).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|e| e.path().join(SKILL_MARKER).is_file())
        });
        if ours {
            write_worktree_skills(workspace, skills)?;
        }
    }
    Ok(())
}

/// Write each of `commands` as `<commands_dir>/<name>.md`, removing every
/// other `.md` there: the folder is oxplow's.
pub fn write_commands(commands_dir: &Path, commands: &[Text]) -> io::Result<()> {
    if let Ok(entries) = fs::read_dir(commands_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".md") {
                if !commands.iter().any(|c| c.name == stem) {
                    fs::remove_file(entry.path())?;
                }
            }
        }
    }
    for command in commands {
        fs::write(
            commands_dir.join(format!("{}.md", command.name)),
            &command.body,
        )?;
    }
    Ok(())
}

/// `value` as pretty JSON, newline-terminated, at `path`.
/// Write `value` as pretty JSON, readable by its owner only: a runtime
/// file may hold the session's bearer.
pub fn write_json(path: &Path, value: &serde_json::Value) -> io::Result<()> {
    let mut s = serde_json::to_string_pretty(value).map_err(io::Error::other)?;
    s.push('\n');
    fs::write(path, s)?;
    owner_only(path)
}

/// Make `path` readable and writable by its owner alone.
#[cfg(unix)]
fn owner_only(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn owner_only(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// How long a harness's CLI may take to answer a metadata question.
pub const METADATA_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// What `program args…` prints, within [`METADATA_TIMEOUT`]; a failure
/// to start, a nonzero exit or a timeout is
/// [`HarnessError::Unavailable`], with what it printed to stderr.
pub async fn program_output(
    program: &str,
    args: &[&str],
    cwd: Option<&std::path::Path>,
) -> Result<String, oxplow_domain::agent::harness::HarnessError> {
    use oxplow_domain::agent::harness::HarnessError;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let run = command.output();
    let out = tokio::time::timeout(METADATA_TIMEOUT, run)
        .await
        .map_err(|_| HarnessError::Unavailable(format!("`{program}` didn't answer in time")))?
        .map_err(|e| HarnessError::Unavailable(format!("running `{program}`: {e}")))?;
    if !out.status.success() {
        return Err(HarnessError::Unavailable(format!(
            "`{program} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claude Code's names map onto oxplow's kinds, with the files, the
    /// command, the call id and the outcome read from its shape.
    #[test]
    fn claude_shaped_bodies_map_onto_the_vocabulary() {
        let edit = claude_shaped_tool_use(&json!({
            "tool_name": "NotebookEdit", "tool_use_id": "tu1",
            "tool_input": {"file_path": null, "notebook_path": "nb.ipynb"}
        }))
        .unwrap();
        assert_eq!(
            (edit.kind, edit.paths.clone(), edit.call_id.as_deref()),
            (ToolKind::Edit, vec!["nb.ipynb".to_string()], Some("tu1"))
        );
        assert_eq!(edit.ok, None, "a request has no outcome");
        let ran = claude_shaped_tool_use(&json!({
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test"},
            "tool_response": {"exit_code": 101}
        }))
        .unwrap();
        assert_eq!(ran.kind, ToolKind::Shell);
        assert_eq!(ran.command.as_deref(), Some("cargo test"));
        assert_eq!((ran.exit_code, ran.ok), (Some(101), Some(false)));
        let silent = claude_shaped_tool_use(&json!({
            "tool_name": "Bash", "tool_input": {"command": "ls"}, "tool_response": {}
        }))
        .unwrap();
        assert_eq!(silent.ok, None, "no exit code: success unknown");
        // A failed call (`PostToolUseFailure`) says why at the top, a shell
        // command's exit code on its first line.
        let failed = |tool: &str, error: &str| {
            let body = json!({
                "tool_name": tool, "tool_input": {"command": "npm test"},
                "error": error, "is_interrupt": false, "duration_ms": 4187
            });
            claude_shaped_tool_use(&body).unwrap()
        };
        let text = "Exit code 1\nError: Cannot find module 'express'";
        let test = failed("Bash", text);
        assert_eq!((test.exit_code, test.ok), (Some(1), Some(false)));
        assert_eq!(
            (test.duration_ms, test.output),
            (Some(4187), Some(json!(text)))
        );
        let unstarted = failed("Bash", "Exit code unknown");
        assert_eq!((unstarted.exit_code, unstarted.ok), (None, Some(false)));
        let edit = failed("Edit", "Exit code 3 is in the text");
        assert_eq!((edit.exit_code, edit.ok), (None, Some(false)));
        let asked = claude_shaped_tool_use(&json!({
            "tool_name": "AskUserQuestion",
            "tool_input": {"questions": [{"question": "Which one?"}]}
        }))
        .unwrap();
        assert_eq!(
            (asked.kind, asked.question.as_deref()),
            (ToolKind::Ask, Some("Which one?"))
        );
        // A plan proposal waits on the person; the file its plan was saved
        // in is not a file the call edits.
        let planned = claude_shaped_tool_use(&json!({
            "tool_name": "ExitPlanMode",
            "tool_input": {"plan": "1. Do it", "planFilePath": "/home/u/.claude/plans/x.md"}
        }))
        .unwrap();
        assert_eq!(planned.kind, ToolKind::Plan);
        assert!(planned.paths.is_empty());
        for (name, kind) in [
            ("Write", ToolKind::Edit),
            ("MultiEdit", ToolKind::Edit),
            ("Task", ToolKind::Subagent),
            ("Agent", ToolKind::Subagent),
            ("ExitPlanMode", ToolKind::Plan),
            ("Read", ToolKind::Read),
            ("Grep", ToolKind::Search),
            ("WebFetch", ToolKind::Fetch),
            ("mcp__oxplow__run_command", ToolKind::Mcp),
            ("TodoWrite", ToolKind::Other),
        ] {
            assert_eq!(
                claude_shaped_tool_use(&json!({ "tool_name": name }))
                    .unwrap()
                    .kind,
                kind,
                "{name}"
            );
        }
        assert!(claude_shaped_tool_use(&json!({})).is_none());
    }

    /// A deny and a context are Claude's `hookSpecificOutput`; an ack is
    /// an empty object (anything else prints a warning in Claude's
    /// terminal).
    #[test]
    fn answers_render_in_the_hook_response_shape() {
        assert_eq!(render(&HookAnswer::Ack), json!({}));
        assert_eq!(
            render(&HookAnswer::Deny {
                reason: "no".into()
            }),
            json!({"hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": "no",
            }})
        );
        assert_eq!(
            render(&HookAnswer::Context {
                event: HookKind::PostToolUse,
                text: "ctx".into()
            }),
            json!({"hookSpecificOutput": {
                "hookEventName": "PostToolUse",
                "additionalContext": "ctx",
            }})
        );
    }

    #[test]
    fn shell_escape_handles_apostrophes() {
        assert_eq!(shell_escape("it's"), r"'it'\''s'");
    }

    /// An unresolved program still gets its shot at PATH, with a legible
    /// message instead of a bare `command not found`; a resolved one needs
    /// no guard.
    #[test]
    fn an_unresolved_program_is_guarded_and_a_resolved_one_is_not() {
        let (prog, guard) = program_and_guard(None, "claude");
        assert_eq!(prog, "claude");
        assert!(guard.contains("command -v claude") && guard.contains("launched from the"));
        let (prog, guard) = program_and_guard(Some("/opt/agents/claude"), "claude");
        assert_eq!(
            (prog.as_str(), guard.as_str()),
            ("'/opt/agents/claude'", "")
        );
    }
}
