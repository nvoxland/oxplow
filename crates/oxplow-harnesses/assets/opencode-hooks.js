/// oxplow lifecycle bridge for opencode.
///
/// Loaded via the `plugin` array in the OPENCODE_CONFIG_CONTENT env
/// var oxplow sets at spawn. Translates opencode plugin hooks into the
/// Claude-shaped lifecycle payloads the oxplow control plane already
/// parses (`session_id` / `prompt` / `tool_name` / `tool_input` /
/// `tool_use_id` / `tool_response`), and
/// POSTs them to `$OXPLOW_HOOK_BASE_URL/<Event>` with the session's
/// bearer, which is the whole of who they come from.
///
/// Mappings:
///   chat.message        -> UserPromptSubmit (an answer's `additionalContext`
///                          joins the user's message as a synthetic text
///                          part, which the model reads)
///   tool.execute.before -> PreToolUse   (a child session's are posted as
///                          its parent's, run by subagent `agent_type: task`;
///                          deny response -> throw, which
///                          blocks the tool call in opencode)
///   tool.execute.after  -> PostToolUse  (an answer's `additionalContext` is
///                          appended to the tool's result, which the model
///                          reads)
///   event message.part.updated -> PostToolUseFailure, for a tool part that
///                          ended in an error (it threw, so it has no
///                          `tool.execute.after`)
///   event session.idle  -> Stop         (closes the turn; never refused;
///                          carries the agent's last message and its
///                          `model` / `variant` / `tokens`)
///   event session.compacted
///                       -> PostCompact  (the session's context was
///                          summarized; `trigger` `manual` / `auto`, from
///                          the `compaction` part that began it)
///   event session.created (a child, `info.parentID`)
///                       -> SubagentStart (the parent's, `agent_id` the child)
///   event session.idle / session.error of a child
///                       -> SubagentStop (carries the child's last message,
///                          and the error when it ended in one)
///   event session.error of a session -> kept for its Stop: an abort
///                          (`MessageAbortedError`) or an error, and the
///                          children still running at the Stop ride it as
///                          `background_tasks`
///   tool `question`    -> posted as `AskUserQuestion`: the agent waits on
///                          the person from its PreToolUse to its PostToolUse.
///                          The question events post nothing, but a rejected
///                          question (its tool throws, so no `.after`)
///                          ends the call with a PostToolUse.
///   event permission.asked
///                       -> Notification (a permission prompt, naming it):
///                          the agent waits on the person.
///   event permission.replied
///                       -> PostToolUse  (names no tool: the wait is over).
///                          Only forwarded: the person answers in
///                          opencode's own UI, never here.
///
/// Recording (`OXPLOW_OPENCODE_RAW`, set by oxplow on the launch only while
/// `OXPLOW_HOOK_DEBUG` is set): every plugin hook input/output and every
/// event is first posted as it came, unfiltered and untranslated, to
/// `<base>/opencode.raw`, which oxplow appends to the hook recording as
/// its own line. Then the translation above runs as usual.
///
/// Everything is best-effort: a hook POST failure must never break the
/// agent, matching oxplow's side-band hook policy.

/** @type {import("@opencode-ai/plugin").Plugin} */
export const OxplowHooks = async ({ client }) => {
  const env = process.env;
  const base = (env.OXPLOW_HOOK_BASE_URL || "").replace(/\/+$/, "");
  const headers = {
    "Content-Type": "application/json",
    Authorization: `Bearer ${env.OXPLOW_HOOK_TOKEN || ""}`,
  };

  async function post(event, payload) {
    if (!base) return null;
    try {
      const res = await fetch(`${base}/${event}`, {
        method: "POST",
        headers,
        body: JSON.stringify(payload),
      });
      return await res.json().catch(() => null);
    } catch {
      return null;
    }
  }

  // A session's turn edges in the order they happened: a prompt that comes
  // while the idle session's Stop still reads its last message waits for
  // that Stop, so the turn ends before the next opens.
  const turnEdges = new Map();
  function inOrder(sessionID, work) {
    const done = (turnEdges.get(sessionID) ?? Promise.resolve()).then(work, work);
    const settled = done.catch(() => {});
    turnEdges.set(sessionID, settled);
    settled.then(() => {
      if (turnEdges.get(sessionID) === settled) turnEdges.delete(sessionID);
    });
    return done;
  }

  // The raw recording, on only when oxplow asked for it.
  const recording = !!env.OXPLOW_OPENCODE_RAW;
  // Never awaited: a slow recording must not delay a hook, nor reorder the
  // turn edges the queue above keeps in the order the hooks were called.
  const raw = (kind, payload) => {
    if (recording) post("opencode.raw", { kind, ...payload }).catch(() => {});
  };

  // opencode tool names are lowercase; the control plane's write guard
  // matches Claude's names (Edit/Write/Bash/...).
  const TOOL_NAMES = {
    bash: "Bash",
    edit: "Edit",
    patch: "Edit",
    write: "Write",
    read: "Read",
    grep: "Grep",
    glob: "Glob",
    list: "List",
    task: "Task",
    todowrite: "TodoWrite",
    todoread: "TodoRead",
    webfetch: "WebFetch",
    // The agent asks the person: Claude's name for it, so the call is an
    // ask and waits from its start to its end.
    question: "AskUserQuestion",
  };
  const toolName = (tool) => TOOL_NAMES[tool] || tool;

  // The guards key off Claude's snake_case arg names.
  const toolInput = (args) => {
    const input = { ...(args || {}) };
    if (typeof input.filePath === "string" && input.file_path === undefined) {
      input.file_path = input.filePath;
    }
    return input;
  };

  // Subagent sessions have a parentID; their prompts/idles must not
  // drive the thread's turn lifecycle (mirrors Claude's SubagentStop
  // handling), and their tool hooks are posted as the parent's, run by
  // a subagent. Cached per session id; on lookup failure assume main.
  const parentCache = new Map();
  async function parentOf(sessionID) {
    if (!sessionID) return null;
    if (parentCache.has(sessionID)) return parentCache.get(sessionID);
    let parent = null;
    try {
      const res = await client.session.get({ path: { id: sessionID } });
      const session = res && typeof res === "object" && "data" in res ? res.data : res;
      parent = (session && session.parentID) || null;
    } catch {
      parent = null;
    }
    parentCache.set(sessionID, parent);
    return parent;
  }
  const isChildSession = async (sessionID) => !!(await parentOf(sessionID));

  // Who a tool hook comes from: the session itself, or, for a child
  // session, its parent with the child named as the subagent (what
  // Claude's `agent_id`/`agent_type` say).
  async function whose(sessionID) {
    const parent = await parentOf(sessionID);
    return parent
      ? { session_id: parent, agent_id: sessionID, agent_type: "task" }
      : { session_id: sessionID };
  }

  // Tool calls timed from their two hooks (opencode's carry no duration),
  // the children a session started that have not stopped, and the last
  // error each session reported (kept for its next Stop).
  const toolStarts = new Map();
  const children = new Map();
  const errors = new Map();
  // The tool call each pending question (by its request id) was asked by.
  const askedCalls = new Map();
  // The tool call each pending permission (by its id) is for.
  const permissionCalls = new Map();
  // What oxplow asked the model to read where opencode takes nothing back
  // (a call that failed, a permission answered), per session: it goes with
  // the session's next result or prompt.
  const undelivered = new Map();
  const keep = (sessionID, res) => {
    const context = contextOf(res);
    if (context) undelivered.set(sessionID, [...(undelivered.get(sessionID) ?? []), context]);
  };
  // The context to give the model now: what was kept, then this answer's.
  const contextNow = (sessionID, res) => {
    const context = [...(undelivered.get(sessionID) ?? []), contextOf(res)].filter(Boolean);
    undelivered.delete(sessionID);
    return context.length > 0 ? context.join("\n\n") : null;
  };
  // What started the compaction a session is in ("manual" | "auto").
  const compactions = new Map();

  // A child session ended: its parent's SubagentStop, once.
  async function stopChild(childID, error) {
    const child = children.get(childID);
    if (!child) return;
    children.delete(childID);
    const last = await lastAssistant(childID);
    await post("SubagentStop", {
      session_id: child.parent,
      agent_id: childID,
      agent_type: "task",
      last_assistant_message: textOf(last),
      ...(error ? { error: errorOf(error) } : {}),
    });
  }

  // The text parts of an assistant message, in order.
  const textOf = (message) =>
    (message?.parts || [])
      .filter((p) => p && p.type === "text" && typeof p.text === "string")
      .map((p) => p.text)
      .join("\n");

  // An error as oxplow reads it: its name, and its message when it has one.
  const errorOf = (error) => ({
    name: typeof error?.name === "string" ? error.name : "UnknownError",
    ...(typeof error?.data?.message === "string" ? { message: error.data.message } : {}),
  });

  // What oxplow asks the model to read with an answer, if anything.
  const contextOf = (res) => {
    const text = res?.hookSpecificOutput?.additionalContext;
    return typeof text === "string" && text !== "" ? text : null;
  };

  // A part id opencode accepts: `prt_` and a unique tail.
  let partCounter = 0;
  const partId = () =>
    `prt_${Date.now().toString(16)}${(partCounter++).toString(16).padStart(4, "0")}${Math.random()
      .toString(16)
      .slice(2, 10)}`;

  // The session's last assistant message, or null when the session can't
  // be read.
  async function lastAssistant(sessionID) {
    try {
      const res = await client.session.messages({ path: { id: sessionID } });
      const messages = res && typeof res === "object" && "data" in res ? res.data : res;
      return [...(messages || [])].reverse().find((m) => m?.info?.role === "assistant") ?? null;
    } catch {
      return null;
    }
  }

  // A person's prompt: posted, and the context oxplow answers with added
  // to the message as a synthetic part.
  async function prompted(sessionID, input, output) {
    if (await isChildSession(sessionID)) return;
    const text = (output.parts || [])
      .filter((p) => p && p.type === "text" && typeof p.text === "string")
      .map((p) => p.text)
      .join("\n");
    errors.delete(sessionID);
    const context = contextNow(
      sessionID,
      await post("UserPromptSubmit", {
        session_id: sessionID,
        prompt: text,
        // The turn's id in opencode: the user message it opens.
        message_id: output.message?.id ?? input.messageID,
      }),
    );
    if (context) {
      output.parts.push({
        id: partId(),
        sessionID,
        messageID: output.message?.id ?? input.messageID,
        type: "text",
        text: context,
        synthetic: true,
      });
    }
  }

  return {
    "chat.message": async (input, output) => {
      raw("hook", { name: "chat.message", input, output });
      const sessionID = input.sessionID || output.message?.sessionID;
      await inOrder(sessionID, () => prompted(sessionID, input, output));
    },

    "tool.execute.before": async (input, output) => {
      raw("hook", { name: "tool.execute.before", input, output });
      if (input.callID) toolStarts.set(input.callID, Date.now());
      const res = await post("PreToolUse", {
        ...(await whose(input.sessionID)),
        tool_use_id: input.callID,
        tool_name: toolName(input.tool),
        tool_input: toolInput(output.args),
      });
      const decision = res?.hookSpecificOutput?.permissionDecision;
      if (decision === "deny") {
        // Refused, not run: its part's error is no finish.
        toolStarts.delete(input.callID);
        throw new Error(
          res.hookSpecificOutput.permissionDecisionReason || "Blocked by oxplow runtime",
        );
      }
    },

    "tool.execute.after": async (input, output) => {
      raw("hook", { name: "tool.execute.after", input, output });
      // Its bash tool reports the command's exit code as `metadata.exit`;
      // other tools have none, and send none.
      const exit = output?.metadata?.exit;
      const startedAt = toolStarts.get(input.callID);
      toolStarts.delete(input.callID);
      const res = await post("PostToolUse", {
        ...(await whose(input.sessionID)),
        tool_use_id: input.callID,
        tool_name: toolName(input.tool),
        tool_input: toolInput(input.args),
        ...(startedAt !== undefined ? { duration_ms: Date.now() - startedAt } : {}),
        tool_response: {
          title: output?.title,
          output: output?.output,
          ...(typeof exit === "number" ? { exit_code: exit } : {}),
        },
      });
      const context = output ? contextNow(input.sessionID, res) : null;
      if (context) output.output = `${output.output ?? ""}\n\n${context}`;
    },

    event: async ({ event }) => {
      if (!event) return;
      raw("event", { type: event.type, event });
      const props = event.properties || {};
      // The agent waits on the person (or no longer does): reported, never
      // answered. A child session's wait is its parent's.
      if (event.type === "permission.asked") {
        if (props.id && props.tool?.callID) permissionCalls.set(props.id, props.tool.callID);
        const patterns = Array.isArray(props.patterns) ? props.patterns.join(", ") : "";
        await post("Notification", {
          ...(await whose(props.sessionID)),
          notification_type: "permission_prompt",
          message: patterns ? `${props.permission}: ${patterns}` : `${props.permission || "A permission"}`,
        });
        return;
      }
      // A question is its tool call: the tool hooks carry its start, its
      // wait and its answer, so the question events add nothing to them
      // (both reported it, and it counted twice). They only name the
      // call a rejection ends: a rejected question's tool throws, so its
      // `tool.execute.after` never comes.
      if (event.type === "question.asked") {
        if (props.id && props.tool?.callID) {
          askedCalls.set(props.id, { sessionID: props.sessionID, callID: props.tool.callID });
        }
        return;
      }
      if (event.type === "permission.replied") {
        const callID = permissionCalls.get(props.requestID);
        permissionCalls.delete(props.requestID);
        // A call the person rejected never ran: this ends it, and its part's
        // error is no finish.
        const rejected = props.reply === "reject" && callID !== undefined;
        if (rejected) toolStarts.delete(callID);
        const ended = rejected ? { tool_use_id: callID, tool_response: { rejected: true } } : {};
        keep(props.sessionID, await post("PostToolUse", { ...(await whose(props.sessionID)), ...ended }));
        return;
      }
      if (event.type === "question.replied") {
        askedCalls.delete(props.requestID);
        return;
      }
      if (event.type === "question.rejected") {
        const asked = askedCalls.get(props.requestID);
        askedCalls.delete(props.requestID);
        if (asked) {
          toolStarts.delete(asked.callID);
          const res = await post("PostToolUse", {
            ...(await whose(asked.sessionID)),
            tool_use_id: asked.callID,
            tool_name: "AskUserQuestion",
            tool_input: {},
            tool_response: { rejected: true },
          });
          keep(asked.sessionID, res);
        }
        return;
      }
      if (event.type === "session.created") {
        const info = props.info;
        if (info?.id && info.parentID) {
          parentCache.set(info.id, info.parentID);
          children.set(info.id, { parent: info.parentID, description: info.title });
          await post("SubagentStart", {
            session_id: info.parentID,
            agent_id: info.id,
            agent_type: "task",
          });
        }
        return;
      }
      if (event.type === "session.error") {
        const sessionID = props.sessionID;
        if (!sessionID) return;
        if (children.has(sessionID)) {
          await stopChild(sessionID, props.error);
          return;
        }
        if (props.error) errors.set(sessionID, props.error);
        return;
      }
      // `session.compacted` names only the session; what started the
      // compaction is the `compaction` part opencode adds just before
      // (`auto: false` for the person's /compact).
      if (event.type === "message.part.updated") {
        const part = props.part;
        if (part?.type === "compaction" && props.sessionID) {
          compactions.set(props.sessionID, part.auto ? "auto" : "manual");
        }
        // A tool that threw has no `tool.execute.after`: its part ends in an
        // error. Once, and only for a call that was started and not ended.
        if (part?.type === "tool" && part.state?.status === "error" && toolStarts.has(part.callID)) {
          const startedAt = toolStarts.get(part.callID);
          toolStarts.delete(part.callID);
          const res = await post("PostToolUseFailure", {
            ...(await whose(part.sessionID)),
            tool_use_id: part.callID,
            tool_name: toolName(part.tool),
            tool_input: toolInput(part.state.input),
            duration_ms: Date.now() - startedAt,
            error: typeof part.state.error === "string" ? part.state.error : "The tool failed",
          });
          keep(part.sessionID, res);
        }
        return;
      }
      if (event.type === "session.compacted") {
        const trigger = compactions.get(props.sessionID);
        compactions.delete(props.sessionID);
        await post("PostCompact", {
          ...(await whose(props.sessionID)),
          ...(trigger ? { trigger } : {}),
        });
        return;
      }
      if (event.type !== "session.idle") return;
      const sessionID = props.sessionID;
      await inOrder(sessionID, async () => {
        if (await isChildSession(sessionID)) {
          await stopChild(sessionID, null);
          return;
        }
        const last = await lastAssistant(sessionID);
        const error = errors.get(sessionID);
        errors.delete(sessionID);
        // The children still running: the work this turn left behind.
        const running = [...children.entries()]
          .filter(([, child]) => child.parent === sessionID)
          .map(([id, child]) => ({
            id,
            type: "subagent",
            status: "running",
            ...(child.description ? { description: child.description } : {}),
          }));
        // Its text parts, in order; the model, variant and tokens it ran on;
        // how it ended when it did not simply finish (an abort or an error).
        await post("Stop", {
          session_id: sessionID,
          last_assistant_message: textOf(last),
          model: last?.info?.modelID,
          variant: last?.info?.variant,
          tokens: last?.info?.tokens,
          background_tasks: running,
          ...(error ? { error: errorOf(error) } : {}),
        });
      });
    },
  };
};
