/**
 * `viz: markdown`: the first row's text (`markdown: { text }`, else its
 * first column) in the one Markdown component. With an edit action
 * (`edit: true`) it is the editor, and that action is its Save: the forms
 * rule (usability.md "A form that edits what is saved saves only when
 * changed") — the draft is the tab's history state (`markdown:<viz id>`),
 * Save is enabled only when it differs from the saved text, Discard puts
 * the saved text back, Cmd/Ctrl+S saves, and a re-read never wipes a
 * draft while a clean editor follows the saved text. A draft remembers the
 * saved text it began from: one changed by someone else since is replaced
 * only when the person confirms it. The text is laid over
 * the action's edited field (`editField`) as a form action's input;
 * Save keeps the page.
 */
import { InlineError } from "../kit/InlineError.js";
import { useContext, useRef, useState } from "react";

import type { VizRun } from "../api.js";
import { useVizActionRunner } from "./vizActionRunner.js";
import { CommandConfirm } from "../components/CommandConfirm.js";
import { Markdown } from "../components/Markdown/Markdown.js";
import type { PageAction } from "../tauri-bridge/generated/bindings.js";
import { useDraft } from "../tabs/useViewParam.js";
import { useOptionalPageNavigation, useTabEditing, type PageNavigation } from "../tabs/PageNavigationContext.js";
import { RENDERER_VIEW_KEY, pickRenderer } from "../pages/renderers.js";
import { identityOf, withUriView } from "../uri/uri.js";
import { rowRecord } from "./vizActions.js";
import { PageViewContext } from "../pages/PageViewContext.js";
import { useFormSubmit } from "./useFormSubmit.js";

/** The text a markdown viz shows: its `text` column of the first row,
 *  else the first column. */
export function markdownText(run: VizRun): string {
  const { columns, rows } = run.result;
  const named = run.config.markdown?.text ?? null;
  const at = named === null ? 0 : Math.max(0, columns.indexOf(named));
  const cell = rows[0]?.[at] ?? null;
  return cell === null ? "" : String(cell);
}

/** The URI the text came from (`markdown: { base }`, the first row's), or
 *  null: what its relative links and images resolve against. */
export function markdownBase(run: VizRun): string | null {
  const named = run.config.markdown?.base ?? null;
  if (named === null) return null;
  const at = run.result.columns.indexOf(named);
  const cell = at < 0 ? null : run.result.rows[0]?.[at] ?? null;
  return typeof cell === "string" && cell ? cell : null;
}

/** The base as the document's links read it: when the document is the
 *  tab's own file (the Markdown page's), it carries the page drawing it
 *  (`#oxplow.renderer=`, none for the default), so a link to a sibling
 *  `.md` opens as a document too. A document shown inside another page
 *  (a README on a commit page) carries nothing of that page. */
export function baseAsRead(base: string | null, nav: PageNavigation | null): string | null {
  if (base === null || !nav?.ref || !nav.renderers || identityOf(nav.ref.id) !== identityOf(base)) return base;
  const drawn = pickRenderer(nav.renderers, nav.viewParams ?? {});
  return withUriView(base, { [RENDERER_VIEW_KEY]: drawn && !drawn.default ? drawn.page : null });
}

export function MarkdownViz({ run, streamId }: { run: VizRun; streamId: string | null }) {
  const nav = useOptionalPageNavigation();
  const edit = run.config.actions.find((a) => a.edit) ?? null;
  const text = markdownText(run);
  if (!edit) return <Markdown value={text} base={baseAsRead(markdownBase(run), nav)} testId="viz-markdown" />;
  return <MarkdownEditor run={run} streamId={streamId} action={edit} saved={text} />;
}

function MarkdownEditor({ run, streamId, action, saved }: { run: VizRun; streamId: string | null; action: PageAction; saved: string }) {
  // The page the text is on: what a selection added to the context names.
  const pageUri = useContext(PageViewContext)?.uri ?? null;
  // What the person typed, this step of the tab's; null: untouched, the
  // editor shows the saved text, whatever it is now.
  const [draft, setDraft, clearDraft] = useDraft<string | null>(`markdown:${run.config.id}`, null);
  // The saved text the draft was started from.
  const [from, setFrom, clearFrom] = useDraft<string | null>(`markdown:${run.config.id}:from`, null);
  const typed = useRef(draft);
  typed.current = draft;
  const keep = (md: string | null, over: string) => {
    typed.current = md;
    if (md === null) {
      clearDraft();
      clearFrom();
      return;
    }
    if (draft === null || over !== shownSaved) setFrom(over);
    setDraft(md);
  };
  // Just saved: shown until the re-read brings it, so the editor doesn't
  // flash the text from before the save.
  const [justSaved, setJustSaved] = useState<{ text: string; over: string } | null>(null);
  const shownSaved = justSaved && justSaved.over === saved ? justSaved.text : saved;
  const field = action.editField ?? "";
  const row = run.result.rows[0] ? rowRecord(run.result.columns, run.result.rows[0]) : null;
  const press = useVizActionRunner();
  const sent = useRef({ text: "", over: "" });
  const form = useFormSubmit(
    action.label,
    (input, confirmed) => press(run.config.id, action.id, run.params, row, streamId, confirmed, input),
    () => {
      setJustSaved(sent.current);
      // What was typed while it ran stays, a draft over what was sent.
      const now = typed.current;
      keep(now === sent.current.text ? null : now, sent.current.text);
    },
  );
  const note = (md: string) => keep(md === shownSaved ? null : md, shownSaved);
  const dirty = draft !== null;
  // Someone else saved a text since the draft began: it is replaced only
  // when the person says so.
  const changed = dirty && from !== null && from.trim() !== shownSaved.trim();
  const [asks, setAsks] = useState<string | null>(null);
  const send = (md: string) => {
    setAsks(null);
    sent.current = { text: md, over: saved };
    void form.submit({ [field]: md }, false);
  };
  const save = (md: string) => {
    if (md === shownSaved || form.busy) return;
    if (changed) setAsks(md);
    else send(md);
  };
  // The tab's ● and the menu's Save.
  useTabEditing({ dirty, save: () => draft !== null && save(draft) });
  const error = form.serverErrors?.[field] ?? null;
  return (
    <div data-testid="viz-markdown" className="ox-markdown-editor">
      {asks !== null ? (
        <CommandConfirm
          label={action.label}
          command={action.command ?? ""}
          onConfirm={() => send(asks)}
          onCancel={() => setAsks(null)}
          details={["This text was changed after you started to edit it. Your text replaces that change."]}
          testIdPrefix="viz-markdown-confirm"
        />
      ) : form.pending ? (
        <CommandConfirm
          label={action.label}
          command={action.command ?? ""}
          onConfirm={() => void form.submit(form.pending!, true)}
          onCancel={form.cancel}
          details={form.pendingDetails}
          testIdPrefix="viz-markdown-confirm"
        />
      ) : null}
      <Markdown
        value={draft ?? shownSaved}
        testId="viz-markdown-editor"
        placeholder="Write here…"
        contextUri={pageUri}
        onChange={note}
        onSaveShortcut={(md) => {
          note(md);
          save(md);
        }}
      />
      {error ? (
        <p data-testid="viz-markdown-error" className="ox-error">
          {error}
        </p>
      ) : form.failure ? (
        <InlineError failure={form.failure} testId="viz-markdown-error" />
      ) : null}
      {changed ? (
        <p data-testid="viz-markdown-changed" role="alert" className="ox-warning">
          This text changed after you started to edit it. {action.label} replaces that change with your text; Discard shows it.
        </p>
      ) : null}
      <div className="ox-markdown-editor-actions">
        <button type="button" data-testid="viz-markdown-save" disabled={!dirty || form.busy} onClick={() => draft !== null && save(draft)}>
          {action.label}
        </button>
        <button type="button" data-testid="viz-markdown-discard" disabled={!dirty || form.busy} onClick={() => keep(null, shownSaved)}>
          Discard
        </button>
      </div>
    </div>
  );
}
