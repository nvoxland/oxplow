/// The working tree's open files (`.context/editor-and-monaco.md` "Buffers"):
/// one buffer per (stream, path) — the text saved on disk and the draft —
/// held for as long as a tab shows the file, whichever page draws it.
///
/// A buffer's draft lives in its Monaco model, made when the buffer opens
/// and disposed when it closes: typing and an LSP edit to a file not on
/// screen are both edits to the model, and so both the draft. Every
/// editor showing the file shares the model (and its undo history).
///
/// A stream's language services (`StreamServices`: the LSP mirror) start
/// with its first buffer and stop with its last, told of each open, edit,
/// save and close. The disk changing under a buffer replaces a clean one
/// and asks about a draft (`conflict`: Reload or Keep Mine).
import { useSyncExternalStore } from "react";

import type { Stream } from "../api.js";
import { isUnder, movedPath } from "../fileEvents.js";

export interface Buffer {
  stream: string;
  path: string;
  /** What the file holds on disk, as last read or saved. */
  saved: string;
  /** What the person has (the model's text). */
  draft: string;
  /** `missing`: the path is no file of the working tree; `unshown`: a file
   *  the editor cannot show (binary, too large, a folder; `error` says what
   *  it is) and so has no model; `error`: the read failed (`error` says why). */
  state: "loading" | "ready" | "missing" | "unshown" | "error";
  error: string | null;
  saving: boolean;
  /** Why its text can't be written back as it was (not UTF-8): it is shown
   *  and never saved. Null for a file that can be edited. */
  readOnly: string | null;
  /** The disk changed under unsaved edits: its text, until Reload or Keep
   *  Mine decides. */
  conflict: string | null;
}

/** It holds edits not yet saved. */
export function isDirty(b: Buffer | undefined | null): boolean {
  return !!b && b.state === "ready" && b.draft !== b.saved;
}

/** A buffer's model, as much of Monaco's `ITextModel` as the store needs. */
export interface ModelHandle {
  getValue(): string;
  setValue(text: string): void;
  onDidChangeContent(cb: () => void): { dispose(): void };
  dispose(): void;
  /** The Monaco model itself, for the editor that shows it. */
  readonly editorModel?: unknown;
}

/** What a stream's language services hear (the LSP mirror). */
export interface StreamServices {
  opened(b: Buffer): void;
  changed(b: Buffer): void;
  saved(b: Buffer): void;
  closed(path: string): void;
  dispose(): void;
}

/** What a read of a working-tree file gives: its text (with why it can't be
 *  edited, when it can't), or why it is not shown (`unshownReason`: binary,
 *  too large, a folder). */
export type FileRead = { text: string; readOnly: string | null } | { unshown: string };

/** What the store needs from the world, injected so it tests alone. */
export interface BufferIO {
  /** The file in the working tree; null when it isn't there. */
  read(stream: string, path: string): Promise<FileRead | null>;
  /** Write it (`oxplow.file.save`), for the agent's `call` when one asked. */
  save(stream: string, path: string, content: string, call: CallRef | null): Promise<void>;
  /** A model holding `text` for the file. */
  model(stream: Stream, path: string, text: string): Promise<ModelHandle>;
  /** The stream's language services, started with its first buffer. */
  services?(stream: Stream, store: BufferStore): StreamServices;
  /** Follow the stream's worktree: a file changed on disk (by anyone), or
   *  something did and nobody can say what. Returns the stop. */
  watch?(
    stream: string,
    on: {
      changed(path: string): void;
      everythingChanged(): void;
    },
  ): () => void;
}

/** The daemon's call a save answers (an agent's Save, written as it). */
export interface CallRef {
  client: string;
  id: string;
}

/** A closed dirty buffer's text, for Undo. */
export interface Stash {
  stream: Stream;
  path: string;
  saved: string;
  draft: string;
}

export interface BufferStore {
  /** Open `path`'s buffer: read once (again while it loads is the same
   *  read), and again when there was nothing to show. */
  open(stream: Stream, path: string): Promise<Buffer>;
  get(stream: string, path: string): Buffer | undefined;
  /** How many files, of every stream, hold unsaved edits. */
  unsaved(): number;
  /** The stream's buffers, in the order they opened. */
  list(stream: string): Buffer[];
  /** The model holding the buffer's draft; undefined until it's ready. */
  model(stream: string, path: string): ModelHandle | undefined;
  /** The stream, while it has buffers. */
  streamOf(stream: string): Stream | undefined;
  save(stream: string, path: string, call?: CallRef | null): Promise<void>;
  restore(stash: Stash): Promise<void>;
  /** Close every buffer no tab shows now (`keep`: the ones that do), and
   *  give back the text of those with unsaved edits: however their last tab
   *  went, they can be restored. */
  retainOnly(keep: readonly { stream: string; path: string }[]): Stash[];
  /** A file or a folder moved: its buffers go with it, edits and all. */
  renamed(stream: string, from: string, to: string): void;
  /** A file or a folder was deleted: its buffers are missing, but for the
   *  ones with unsaved edits, which keep them (a save writes the file). */
  deleted(stream: string, path: string): void;
  /** Read the file again after the disk changed under it. */
  diskChanged(stream: string, path: string): Promise<void>;
  /** A conflict resolved for the disk: the draft is what the disk has. */
  reload(stream: string, path: string): void;
  /** A conflict resolved for the draft: the disk's text is the saved one. */
  keepMine(stream: string, path: string): void;
  subscribe(listener: () => void): () => void;
  /** Bumped on every change (`useSyncExternalStore`'s snapshot). */
  version(): number;
}

const keyOf = (stream: string, path: string) => `${stream}\n${path}`;

interface Held {
  buffer: Buffer;
  model?: ModelHandle;
  off?: { dispose(): void };
  /** Saves begun: a disk read that a save overtook is out of date. */
  saves: number;
  /** The disk changed while a save ran: read it once the save is done. */
  changed?: boolean;
}

interface StreamHeld {
  stream: Stream;
  services?: StreamServices;
  unwatch?: () => void;
}

export function createBufferStore(io: BufferIO): BufferStore {
  const held = new Map<string, Held>();
  const pending = new Map<string, Promise<Buffer>>();
  const streams = new Map<string, StreamHeld>();
  const listeners = new Set<() => void>();
  let version = 0;

  const notify = () => {
    version++;
    for (const l of listeners) l();
  };

  const set = (h: Held, patch: Partial<Buffer>) => {
    h.buffer = { ...h.buffer, ...patch };
    notify();
  };

  const streamHeld = (stream: Stream): StreamHeld => {
    let s = streams.get(stream.id);
    if (!s) {
      s = { stream };
      streams.set(stream.id, s);
      s.services = io.services?.(stream, store);
      s.unwatch = io.watch?.(stream.id, {
        changed: (path) => void store.diskChanged(stream.id, path),
        everythingChanged: () => {
          for (const h of [...held.values()]) {
            if (h.buffer.stream === stream.id) void store.diskChanged(stream.id, h.buffer.path);
          }
        },
      });
    } else {
      s.stream = stream;
    }
    return s;
  };

  const servicesOf = (stream: string) => streams.get(stream)?.services;

  /** Put `text` in the model as the person's, without it counting as an edit
   *  of theirs twice: the model's listener writes the draft. */
  const setDraft = (h: Held, text: string) => {
    if (h.model && h.model.getValue() !== text) h.model.setValue(text);
    else if (h.buffer.draft !== text) {
      set(h, { draft: text });
      servicesOf(h.buffer.stream)?.changed(h.buffer);
    }
  };

  const attach = async (stream: Stream, h: Held, draft: string) => {
    const model = await io.model(stream, h.buffer.path, draft);
    h.model = model;
    h.off = model.onDidChangeContent(() => {
      const text = model.getValue();
      if (text === h.buffer.draft) return;
      set(h, { draft: text });
      servicesOf(h.buffer.stream)?.changed(h.buffer);
    });
  };

  const close = (key: string) => {
    const h = held.get(key);
    if (!h) return;
    held.delete(key);
    h.off?.dispose();
    h.model?.dispose();
    const { stream, path } = h.buffer;
    const s = streams.get(stream);
    if (h.buffer.state === "ready") s?.services?.closed(path);
    if (s && ![...held.values()].some((o) => o.buffer.stream === stream)) {
      s.services?.dispose();
      s.unwatch?.();
      streams.delete(stream);
    }
    notify();
  };

  /** Read `path` into its buffer, made when there is none: one read at a
   *  time, shared by whoever asks. A buffer with nothing to show keeps
   *  saying so until the read has an answer. */
  const load = (stream: Stream, path: string, given?: { saved: string; draft: string }): Promise<Buffer> => {
    const key = keyOf(stream.id, path);
    const waiting = pending.get(key);
    if (waiting) return waiting;
    const p = fill(stream, path, given).finally(() => pending.delete(key));
    pending.set(key, p);
    return p;
  };

  const fill = async (stream: Stream, path: string, given?: { saved: string; draft: string }): Promise<Buffer> => {
    const key = keyOf(stream.id, path);
    const s = streamHeld(stream);
    let h = held.get(key)!;
    if (!h) {
      h = {
        buffer: { stream: stream.id, path, saved: "", draft: "", state: "loading", error: null, saving: false, readOnly: null, conflict: null },
        saves: 0,
      };
      held.set(key, h);
      notify();
    }
    let read: FileRead | null;
    try {
      read = given ? { text: given.saved, readOnly: null } : await io.read(stream.id, path);
    } catch (e) {
      set(h, { state: "error", error: e instanceof Error ? e.message : String(e) });
      return h.buffer;
    }
    if (held.get(key) !== h) return h.buffer;
    if (read === null) {
      set(h, { state: "missing", error: null });
      return h.buffer;
    }
    if ("unshown" in read) {
      set(h, { state: "unshown", error: read.unshown });
      return h.buffer;
    }
    const text = read.text;
    const draft = given ? given.draft : text;
    await attach(stream, h, draft);
    if (held.get(key) !== h) {
      h.off?.dispose();
      h.model?.dispose();
      return h.buffer;
    }
    set(h, { saved: text, draft, state: "ready", error: null, readOnly: read.readOnly });
    s.services?.opened(h.buffer);
    return h.buffer;
  };

  const store: BufferStore = {
    open(stream, path) {
      const key = keyOf(stream.id, path);
      const h = held.get(key);
      if (h?.buffer.state === "ready") {
        streamHeld(stream);
        return Promise.resolve(h.buffer);
      }
      return load(stream, path);
    },
    get: (stream, path) => held.get(keyOf(stream, path))?.buffer,
    unsaved: () => [...held.values()].filter((h) => isDirty(h.buffer)).length,
    list: (stream) => [...held.values()].map((h) => h.buffer).filter((b) => b.stream === stream),
    model: (stream, path) => held.get(keyOf(stream, path))?.model,
    streamOf: (stream) => streams.get(stream)?.stream,
    async save(stream, path, call = null) {
      const h = held.get(keyOf(stream, path));
      if (!h) throw new Error(`\`${path}\` isn't open`);
      if (h.buffer.state !== "ready") throw new Error(`\`${path}\` is still loading`);
      if (h.buffer.readOnly) throw new Error(`\`${path}\` can't be saved: ${h.buffer.readOnly}`);
      const content = h.buffer.draft;
      h.saves++;
      set(h, { saving: true });
      try {
        await io.save(stream, path, content, call);
        set(h, { saving: false, saved: content, conflict: null });
        servicesOf(stream)?.saved(h.buffer);
      } catch (e) {
        set(h, { saving: false });
        throw e;
      } finally {
        if (h.changed) {
          h.changed = false;
          void store.diskChanged(stream, h.buffer.path);
        }
      }
    },
    async restore(stash) {
      await pending.get(keyOf(stash.stream.id, stash.path));
      close(keyOf(stash.stream.id, stash.path));
      await load(stash.stream, stash.path, { saved: stash.saved, draft: stash.draft });
    },
    retainOnly(keep) {
      const wanted = new Set(keep.map((k) => keyOf(k.stream, k.path)));
      const unsaved: Stash[] = [];
      // A file still being read has no tab yet (its tab opens once the read
      // is done), so it is not the rest.
      for (const [key, h] of [...held.entries()]) {
        if (wanted.has(key) || pending.has(key)) continue;
        const { stream, path, saved, draft } = h.buffer;
        const s = streams.get(stream);
        if (s && isDirty(h.buffer)) unsaved.push({ stream: s.stream, path, saved, draft });
        close(key);
      }
      return unsaved;
    },
    renamed(stream, from, to) {
      for (const [key, h] of [...held.entries()]) {
        if (h.buffer.stream !== stream || !isUnder(h.buffer.path, from)) continue;
        // Nothing to carry: the moved file is read when it is next shown.
        if (h.buffer.state !== "ready") {
          close(key);
          continue;
        }
        const path = movedPath(h.buffer.path, from, to);
        const s = streams.get(stream);
        servicesOf(stream)?.closed(h.buffer.path);
        held.delete(key);
        h.buffer = { ...h.buffer, path };
        held.set(keyOf(stream, path), h);
        // Its model is the old file's; the moved one gets its own, the
        // draft carried over.
        h.off?.dispose();
        h.model?.dispose();
        h.model = undefined;
        if (s) {
          void attach(s.stream, h, h.buffer.draft).then(() => {
            s.services?.opened(h.buffer);
            notify();
          });
        }
      }
      notify();
    },
    deleted(stream, path) {
      for (const [key, h] of [...held.entries()]) {
        if (h.buffer.stream !== stream || !isUnder(h.buffer.path, path) || isDirty(h.buffer)) continue;
        const gone = h.buffer;
        h.off?.dispose();
        h.model?.dispose();
        h.model = undefined;
        // Not while it loads: that read says what is there.
        if (pending.has(key)) continue;
        if (gone.state === "ready") servicesOf(stream)?.closed(gone.path);
        set(h, { state: "missing", error: null, saved: "", draft: "", conflict: null, readOnly: null });
      }
    },
    async diskChanged(stream, path) {
      const h = held.get(keyOf(stream, path));
      const s = streams.get(stream);
      if (!h || !s) return;
      // It had nothing to show: it may have now.
      if (h.buffer.state !== "ready") {
        await load(s.stream, path);
        return;
      }
      if (h.buffer.saving) {
        h.changed = true;
        return;
      }
      const saves = h.saves;
      const read = await io.read(stream, path);
      if (h.saves !== saves) return store.diskChanged(stream, path);
      // Gone, or no longer text: the buffer keeps what it has.
      if (read === null || "unshown" in read || h.buffer.state !== "ready" || held.get(keyOf(stream, path)) !== h) return;
      if (h.buffer.readOnly !== read.readOnly) set(h, { readOnly: read.readOnly });
      const disk = read.text;
      const b = h.buffer;
      if (disk === b.saved) {
        // Put back since it was asked about: there is nothing to decide.
        if (b.conflict !== null) set(h, { conflict: null });
        return;
      }
      if (disk === b.draft) {
        set(h, { saved: disk, conflict: null });
        return;
      }
      if (isDirty(b)) {
        set(h, { conflict: disk });
        return;
      }
      set(h, { saved: disk });
      setDraft(h, disk);
    },
    reload(stream, path) {
      const h = held.get(keyOf(stream, path));
      if (!h || h.buffer.conflict === null) return;
      const disk = h.buffer.conflict;
      set(h, { saved: disk, conflict: null });
      setDraft(h, disk);
    },
    keepMine(stream, path) {
      const h = held.get(keyOf(stream, path));
      if (!h || h.buffer.conflict === null) return;
      set(h, { saved: h.buffer.conflict, conflict: null });
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    version: () => version,
  };
  return store;
}

/** `path`'s buffer in `store`, re-rendering on each change to it. */
export function useBuffer(store: BufferStore, stream: string | null, path: string | null): Buffer | undefined {
  useSyncExternalStore(store.subscribe, store.version);
  return stream && path ? store.get(stream, path) : undefined;
}

/** The stream's buffers, re-rendering on each change. */
export function useStreamBuffers(store: BufferStore, stream: string | null): Buffer[] {
  useSyncExternalStore(store.subscribe, store.version);
  return stream ? store.list(stream) : [];
}
