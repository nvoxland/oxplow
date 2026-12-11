import { expect, test } from "bun:test";

import { createBufferStore, isDirty, type BufferIO, type ModelHandle, type StreamServices } from "./buffers.js";
import type { Stream } from "../api.js";

// The working tree's open files: one buffer per (stream, path), its saved
// text and its draft, held for as long as a tab shows the file. A Monaco
// model per buffer holds the draft; edits to the model (typing, an LSP
// edit) are the draft.

const stream = { id: "str1", worktree_path: "/w" } as Stream;

class FakeModel implements ModelHandle {
  listeners: (() => void)[] = [];
  disposed = false;
  constructor(public text: string) {}
  getValue() {
    return this.text;
  }
  setValue(text: string) {
    this.text = text;
    for (const l of this.listeners) l();
  }
  onDidChangeContent(cb: () => void) {
    this.listeners.push(cb);
    return { dispose: () => (this.listeners = this.listeners.filter((l) => l !== cb)) };
  }
  dispose() {
    this.disposed = true;
  }
  /** Typing (or an LSP edit) into the model. */
  type(text: string) {
    this.setValue(text);
  }
}

function fixture(files: Record<string, string | null> = { "a.rs": "fn a() {}" }, unshown: Record<string, string> = {}, readOnly: Record<string, string> = {}) {
  // What holds a save's answer, or a read's after it read the disk.
  const gate: { save: Promise<void> | null; read: Promise<void> | null } = { save: null, read: null };
  const disk = { ...files };
  const watching: { everythingChanged?: () => void } = {};
  const saves: { path: string; content: string; call: unknown }[] = [];
  const models = new Map<string, FakeModel>();
  const services: string[] = [];
  const io: BufferIO = {
    read: async (_s, path) => {
      if (unshown[path]) return { unshown: unshown[path]! };
      const text = disk[path];
      if (gate.read) await gate.read;
      return text == null ? null : { text, readOnly: readOnly[path] ?? null };
    },
    save: async (_s, path, content, call) => {
      saves.push({ path, content, call });
      disk[path] = content;
      if (gate.save) await gate.save;
    },
    model: async (_s, path, text) => {
      const m = new FakeModel(text);
      models.set(path, m);
      return m;
    },
    services: (s): StreamServices => {
      services.push(`start ${s.id}`);
      return {
        opened: (b) => services.push(`open ${b.path}`),
        changed: (b) => services.push(`change ${b.path}`),
        saved: (b) => services.push(`save ${b.path}`),
        closed: (path) => services.push(`close ${path}`),
        dispose: () => services.push(`stop ${s.id}`),
      };
    },
  };
  io.watch = (_s, on) => {
    watching.everythingChanged = on.everythingChanged;
    return () => {};
  };
  return { store: createBufferStore(io), disk, saves, models, services, watching, gate };
}

test("opening reads the file once; the buffer is clean and its model holds the text", async () => {
  const { store, models } = fixture();
  const b = await store.open(stream, "a.rs");
  expect(b.state).toBe("ready");
  expect(b.saved).toBe("fn a() {}");
  expect(isDirty(b)).toBe(false);
  expect(models.get("a.rs")!.getValue()).toBe("fn a() {}");
  await store.open(stream, "a.rs");
  expect(models.size).toBe(1);
});

test("a file that isn't there opens as missing, with no model", async () => {
  const { store, models } = fixture({});
  const b = await store.open(stream, "gone.rs");
  expect(b.state).toBe("missing");
  expect(models.size).toBe(0);
});

// A file the editor cannot show (binary, too large, a folder) opens as
// unshown, saying what it is, with no model to type into.
test("a binary file opens as unshown, saying what it is, with no model", async () => {
  const { store, models } = fixture({}, { "blob.bin": "binary file, 6 bytes" });
  const b = await store.open(stream, "blob.bin");
  expect(b.state).toBe("unshown");
  expect(b.error).toBe("binary file, 6 bytes");
  expect(models.size).toBe(0);
  expect(isDirty(b)).toBe(false);
});

test("typing into the model is the draft; saving writes it and the buffer is clean again", async () => {
  const { store, models, saves } = fixture();
  await store.open(stream, "a.rs");
  models.get("a.rs")!.type("fn b() {}");
  expect(isDirty(store.get("str1", "a.rs")!)).toBe(true);
  expect(store.get("str1", "a.rs")!.draft).toBe("fn b() {}");
  await store.save("str1", "a.rs");
  expect(saves).toEqual([{ path: "a.rs", content: "fn b() {}", call: null }]);
  expect(isDirty(store.get("str1", "a.rs")!)).toBe(false);
});

test("the unsaved count is of every stream's files with edits", async () => {
  const { store, models } = fixture({ "a.rs": "a", "b.rs": "b" });
  await store.open(stream, "a.rs");
  expect(store.unsaved()).toBe(0);
  models.get("a.rs")!.type("a2");
  await store.open({ ...stream, id: "str2" }, "b.rs");
  models.get("b.rs")!.type("b2");
  expect(store.unsaved()).toBe(2);
  await store.save("str1", "a.rs");
  expect(store.unsaved()).toBe(1);
});

test("an agent's save is written for its call", async () => {
  const { store, models, saves } = fixture();
  await store.open(stream, "a.rs");
  models.get("a.rs")!.type("x");
  const call = { client: "c", id: "1" };
  await store.save("str1", "a.rs", call);
  expect(saves[0]!.call).toEqual(call);
});

test("subscribers hear each change", async () => {
  const { store, models } = fixture();
  let heard = 0;
  const off = store.subscribe(() => heard++);
  await store.open(stream, "a.rs");
  const before = heard;
  models.get("a.rs")!.type("y");
  expect(heard).toBeGreaterThan(before);
  off();
});

test("buffers follow the tabs: one no tab holds is closed, its model disposed; a dirty one can be restored", async () => {
  const { store, models } = fixture({ "a.rs": "A", "b.rs": "B" });
  await store.open(stream, "a.rs");
  await store.open(stream, "b.rs");
  models.get("a.rs")!.type("A2");
  const [stash] = store.retainOnly([{ stream: "str1", path: "b.rs" }]);
  expect(stash).toEqual({ stream, path: "a.rs", saved: "A", draft: "A2" });
  expect(store.get("str1", "a.rs")).toBeUndefined();
  expect(models.get("a.rs")!.disposed).toBe(true);
  await store.restore(stash!);
  expect(store.get("str1", "a.rs")!.draft).toBe("A2");
  expect(isDirty(store.get("str1", "a.rs")!)).toBe(true);
});

test("a rename moves the buffers under it; a delete leaves no text of them", async () => {
  const { store } = fixture({ "src/a.rs": "A", "src/b.rs": "B", "c.rs": "C" });
  await store.open(stream, "src/a.rs");
  await store.open(stream, "src/b.rs");
  await store.open(stream, "c.rs");
  store.renamed("str1", "src", "lib");
  expect(store.get("str1", "lib/a.rs")?.saved).toBe("A");
  expect(store.get("str1", "src/a.rs")).toBeUndefined();
  store.deleted("str1", "lib/b.rs");
  expect(store.get("str1", "lib/b.rs")?.state).toBe("missing");
  expect(store.get("str1", "c.rs")?.state).toBe("ready");
});

test("a deleted file keeps the person's unsaved edits, and saving writes it again", async () => {
  const { store, models, disk } = fixture({ "a.rs": "A" });
  await store.open(stream, "a.rs");
  models.get("a.rs")!.type("mine");
  disk["a.rs"] = null;
  store.deleted("str1", "a.rs");
  expect(store.get("str1", "a.rs")!.draft).toBe("mine");
  expect(store.unsaved()).toBe(1);
  await store.save("str1", "a.rs");
  expect(disk["a.rs"]).toBe("mine");
});

// A file that came back, or a daemon that answers again.
test("a file that wasn't there or couldn't be read is read again when opened and when the disk changes", async () => {
  const { store, disk, watching } = fixture({ "b.rs": "B" });
  expect((await store.open(stream, "a.rs")).state).toBe("missing");
  disk["a.rs"] = "A";
  expect((await store.open(stream, "a.rs")).state).toBe("ready");
  expect((await store.open(stream, "new.rs")).state).toBe("missing");
  disk["new.rs"] = "N";
  watching.everythingChanged!();
  await Bun.sleep(0);
  expect(store.get("str1", "new.rs")).toMatchObject({ state: "ready", draft: "N" });
});

// A formatter that runs on save writes before the save has answered.
test("a disk change that comes while a save runs is read once the save is done", async () => {
  const { store, models, disk, gate } = fixture({ "a.rs": "A" });
  await store.open(stream, "a.rs");
  models.get("a.rs")!.type("mine");
  let answer = () => {};
  gate.save = new Promise<void>((done) => (answer = done));
  const saving = store.save("str1", "a.rs");
  await Bun.sleep(0);
  disk["a.rs"] = "mine, formatted";
  await store.diskChanged("str1", "a.rs");
  answer();
  await saving;
  await Bun.sleep(0);
  expect(store.get("str1", "a.rs")).toMatchObject({ saved: "mine, formatted", draft: "mine, formatted" });
});

// A read the save overtook holds what the disk had before it.
test("a disk read that a save overtook doesn't put the old text back", async () => {
  const { store, models, disk, gate } = fixture({ "a.rs": "A" });
  await store.open(stream, "a.rs");
  disk["a.rs"] = "B";
  let answer = () => {};
  gate.read = new Promise<void>((done) => (answer = done));
  const reading = store.diskChanged("str1", "a.rs");
  models.get("a.rs")!.type("mine");
  await store.save("str1", "a.rs");
  gate.read = null;
  answer();
  await reading;
  expect(store.get("str1", "a.rs")).toMatchObject({ saved: "mine", draft: "mine", conflict: null });
});

// Saving would write the stand-ins for what couldn't be read.
test("a file whose text can't be written back as it was is never saved", async () => {
  const { store, models, saves } = fixture({ "a.txt": "caf\ufffd" }, {}, { "a.txt": "not UTF-8" });
  expect(await store.open(stream, "a.txt")).toMatchObject({ state: "ready", readOnly: "not UTF-8" });
  models.get("a.txt")!.type("x");
  await expect(store.save("str1", "a.txt")).rejects.toThrow("not UTF-8");
  expect(saves).toEqual([]);
});

// Whoever drops the last tab of a file, its edits can be had back.
test("closing the buffers no tab shows gives back the ones with unsaved edits", async () => {
  const { store, models } = fixture({ "a.rs": "A", "b.rs": "B" });
  await store.open(stream, "a.rs");
  await store.open(stream, "b.rs");
  models.get("a.rs")!.type("A2");
  expect(store.retainOnly([])).toEqual([{ stream, path: "a.rs", saved: "A", draft: "A2" }]);
  expect(store.retainOnly([])).toEqual([]);
});

// A burst too big to name its paths: whatever is open may have changed.
test("when the changes can't all be named, every open buffer of the stream reads the disk", async () => {
  const { store, disk, watching } = fixture({ "a.rs": "A", "b.rs": "B" });
  await store.open(stream, "a.rs");
  await store.open(stream, "b.rs");
  disk["a.rs"] = "A2";
  disk["b.rs"] = "B2";
  watching.everythingChanged!();
  await Bun.sleep(0);
  expect(store.get("str1", "a.rs")!.draft).toBe("A2");
  expect(store.get("str1", "b.rs")!.draft).toBe("B2");
});

test("the disk changing under a clean buffer replaces it; under a draft it asks, and Reload or Keep Mine decides", async () => {
  const { store, models, disk } = fixture({ "a.rs": "A" });
  await store.open(stream, "a.rs");
  disk["a.rs"] = "A from disk";
  await store.diskChanged("str1", "a.rs");
  expect(store.get("str1", "a.rs")!.draft).toBe("A from disk");
  expect(models.get("a.rs")!.getValue()).toBe("A from disk");

  models.get("a.rs")!.type("mine");
  disk["a.rs"] = "theirs";
  await store.diskChanged("str1", "a.rs");
  expect(store.get("str1", "a.rs")!.conflict).toBe("theirs");
  store.keepMine("str1", "a.rs");
  expect(store.get("str1", "a.rs")!.conflict).toBeNull();
  expect(store.get("str1", "a.rs")!.saved).toBe("theirs");
  expect(store.get("str1", "a.rs")!.draft).toBe("mine");

  disk["a.rs"] = "theirs again";
  await store.diskChanged("str1", "a.rs");
  store.reload("str1", "a.rs");
  expect(store.get("str1", "a.rs")!.draft).toBe("theirs again");
  expect(isDirty(store.get("str1", "a.rs")!)).toBe(false);
});

test("a stream's language services start with its first buffer and stop with its last, told of each open, edit, save and close", async () => {
  const { store, models, services } = fixture({ "a.rs": "A", "b.rs": "B" });
  await store.open(stream, "a.rs");
  await store.open(stream, "b.rs");
  models.get("a.rs")!.type("A2");
  await store.save("str1", "a.rs");
  store.retainOnly([{ stream: "str1", path: "a.rs" }]);
  store.retainOnly([]);
  expect(services).toEqual([
    "start str1",
    "open a.rs",
    "open b.rs",
    "change a.rs",
    "save a.rs",
    "close b.rs",
    "close a.rs",
    "stop str1",
  ]);
});

test("the dirty files of a stream are what an agent is told is open", async () => {
  const { store, models } = fixture({ "a.rs": "A", "b.rs": "B" });
  await store.open(stream, "a.rs");
  await store.open(stream, "b.rs");
  models.get("b.rs")!.type("B2");
  expect(store.list("str1").map((b) => [b.path, isDirty(b)])).toEqual([
    ["a.rs", false],
    ["b.rs", true],
  ]);
});

// A file being opened has no tab yet (its tab opens once the buffer reads),
// so a `retainOnly` from another tab's change must not drop it.
test("retainOnly keeps a file whose open is still loading", async () => {
  const { store } = fixture({ "a.rs": "A", "b.rs": "B" });
  const opening = store.open(stream, "b.rs");
  store.retainOnly([]);
  expect((await opening).state).toBe("ready");
  expect(store.get("str1", "b.rs")?.state).toBe("ready");
  // Once read, a file no tab shows goes at the next retain.
  store.retainOnly([]);
  expect(store.get("str1", "b.rs")).toBeUndefined();
});

test("a disk change put back before the person answers is no conflict any more", async () => {
  const { store, models, disk } = fixture({ "a.rs": "A" });
  await store.open(stream, "a.rs");
  models.get("a.rs")!.type("mine");
  disk["a.rs"] = "theirs";
  await store.diskChanged("str1", "a.rs");
  disk["a.rs"] = "A";
  await store.diskChanged("str1", "a.rs");
  expect(store.get("str1", "a.rs")).toMatchObject({ conflict: null, saved: "A", draft: "mine" });
});
