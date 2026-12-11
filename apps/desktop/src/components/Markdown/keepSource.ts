/**
 * What the rich editor saves: the text it was given, with only the blocks
 * the person changed written again. The editor's document can't hold all
 * of markdown (HTML, a link's definition, a list's marker, a wrapped
 * line), so a block that wasn't touched is never written from it: its
 * lines are taken from the text as they are.
 */
import { createDocument, type Editor } from "@tiptap/core";
import type { Node as DocNode } from "@tiptap/pm/model";
import { postprocessWikilinks, preprocessWikilinks } from "./markdownLinks.js";

/** A text the editor was given. */
export interface LoadedText {
  /** As stored. */
  stored: string;
  /** What the editor is given: its links in the editor's spelling, and no
   *  front matter (shown in the Source view only). */
  shown: string;
  /** The front matter, as stored; empty with none. */
  front: string;
  /** Its blocks, once an edit asks for them. */
  blocks?: SourceBlocks;
}

interface SourceBlocks {
  /** The document's blocks as the text gives them. */
  nodes: DocNode[];
  /** Each one's lines, as stored. */
  text: string[];
  /** What is between them: `gaps[i]` is before block `i`, the last one
   *  after the last block. Blank lines and link definitions. */
  gaps: string[];
  /** Whether the lines can't be told apart by block: `text` and `gaps` are
   *  empty, and an edit writes the whole text again. */
  whole?: boolean;
}

/** `key: value` lines between two `---`, at the top. */
const FRONT_MATTER = /^---[ \t]*\r?\n[\w-]+[ \t]*:[\s\S]*?\r?\n---[ \t]*(?:\r?\n|$)/;
const LINE_END = /\r\n|\r|\n/g;

export function loadedText(stored: string): LoadedText {
  const front = FRONT_MATTER.exec(stored)?.[0] ?? "";
  return { stored, shown: preprocessWikilinks(stored.slice(front.length)), front };
}

/** The editor's text as it is saved, over the text it was given. */
export function storedText(editor: Editor, loaded: LoadedText): string {
  const source = (loaded.blocks ??= sourceBlocks(editor, loaded));
  const now = blocksOf(editor.state.doc);
  const kept = matches(source.nodes, now);
  if (kept.length === source.nodes.length && now.length === source.nodes.length) return loaded.stored;

  const eol = loaded.stored.includes("\r\n") ? "\r\n" : "\n";
  if (source.whole) {
    return loaded.front + write(editor, now).replace(/\n/g, eol) + /\s*$/.exec(loaded.stored)![0];
  }
  let out = loaded.front;
  let wrote = false;
  // The blocks of the source, and of the document, that are written.
  let from = 0;
  let at = 0;
  for (const [src, doc] of [...kept, [source.nodes.length, now.length] as const]) {
    const last = src === source.nodes.length;
    const changed = write(editor, now.slice(at, doc)).replace(/\n/g, eol);
    const gaps = source.gaps.slice(from, src + 1);
    if (changed) {
      // The gap before the changed blocks, then the rest's definitions.
      out += between(gaps.slice(0, 1), !wrote, false, eol) + changed;
      // With one gap, what is after is the text's own end.
      out += between(gaps.length > 1 ? gaps.slice(1) : [last ? /\s*$/.exec(gaps[0]!)![0] : ""], false, last, eol);
      wrote = true;
    } else {
      out += gaps.length === 1 ? gaps[0] : between(gaps, !wrote, last, eol);
    }
    if (last) break;
    out += source.text[src];
    wrote = true;
    from = src + 1;
    at = doc + 1;
  }
  return out;
}

/** What goes between two blocks one of which is new: the gaps' own text
 *  when it holds something, and a blank line at least, so the two don't
 *  run into one. Nothing is needed at the text's two ends. */
function between(gaps: string[], first: boolean, last: boolean, eol: string): string {
  const held = gaps.filter((gap) => gap.trim() !== "");
  if (held.length === 0) {
    if (last) return gaps[gaps.length - 1] ?? "";
    if (first) return gaps[0] ?? "";
    return gaps.find((gap) => (gap.match(LINE_END) ?? []).length > 1) ?? eol + eol;
  }
  const text = held.map((gap) => gap.trim()).join(eol);
  return (first ? "" : eol + eol) + text + (last ? (/\s*$/.exec(gaps[gaps.length - 1]!)?.[0] ?? "") : eol + eol);
}

/** `nodes` as markdown, in the stored spelling. */
function write(editor: Editor, nodes: DocNode[]): string {
  if (nodes.length === 0) return "";
  const { serializer } = editor.storage.markdown;
  return postprocessWikilinks(serializer.serialize(editor.state.doc.type.create(null, nodes))).trimEnd();
}

/** A document's blocks, without the empty line the editor keeps at its end. */
function blocksOf(doc: DocNode): DocNode[] {
  const nodes: DocNode[] = [];
  doc.forEach((node) => void nodes.push(node));
  const last = nodes[nodes.length - 1];
  if (last?.type.name === "paragraph" && last.childCount === 0) nodes.pop();
  return nodes;
}

/** The blocks of the text the editor was given, with the lines of each. A
 *  text whose lines can't be told apart by block (a list item that starts with
 *  a fence, which the editor takes out of its list) is `whole`: it stays as it
 *  is until it is edited. */
function sourceBlocks(editor: Editor, loaded: LoadedText): SourceBlocks {
  const { parser } = editor.storage.markdown;
  const doc = createDocument(parser.parse(loaded.shown), editor.schema);
  const nodes = blocksOf(doc);
  const body = loaded.stored.slice(loaded.front.length);
  const starts = [0, ...[...body.matchAll(LINE_END)].map((m) => m.index + m[0].length)];
  const offset = (line: number) => starts[line] ?? body.length;
  const ranges: Array<[number, number]> = [];
  for (const token of parser.md.parse(loaded.shown, {})) {
    if (token.level !== 0 || token.nesting < 0 || !token.map) continue;
    const from = offset(token.map[0]);
    // A list's lines run on over the blank ones after it.
    ranges.push([from, from + body.slice(from, offset(token.map[1])).trimEnd().length]);
  }
  if (ranges.length !== nodes.length) return { nodes, text: [], gaps: [], whole: true };
  let end = 0;
  const gaps = ranges.map(([from, to]) => {
    const gap = body.slice(end, from);
    end = to;
    return gap;
  });
  return { nodes, text: ranges.map(([from, to]) => body.slice(from, to)), gaps: [...gaps, body.slice(end)] };
}

/** The blocks in both, in order: pairs of an index in `a` and one in `b`. */
function matches(a: DocNode[], b: DocNode[]): Array<readonly [number, number]> {
  let head = 0;
  while (head < a.length && head < b.length && a[head]!.eq(b[head]!)) head += 1;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail]!.eq(b[b.length - 1 - tail]!)) tail += 1;
  const rows = a.length - head - tail;
  const cols = b.length - head - tail;
  // The longest run of pairs from (i, j) on, in what is left.
  const longest = Array.from({ length: rows + 1 }, () => new Uint32Array(cols + 1));
  for (let i = rows - 1; i >= 0; i -= 1) {
    for (let j = cols - 1; j >= 0; j -= 1) {
      longest[i]![j] = a[head + i]!.eq(b[head + j]!) ? longest[i + 1]![j + 1]! + 1 : Math.max(longest[i + 1]![j]!, longest[i]![j + 1]!);
    }
  }
  const pairs: Array<readonly [number, number]> = [];
  for (let i = 0; i < head; i += 1) pairs.push([i, i]);
  for (let i = 0, j = 0; i < rows && j < cols; ) {
    if (a[head + i]!.eq(b[head + j]!)) pairs.push([head + i++, head + j++]);
    else if (longest[i + 1]![j]! >= longest[i]![j + 1]!) i += 1;
    else j += 1;
  }
  for (let i = tail; i > 0; i -= 1) pairs.push([a.length - i, b.length - i]);
  return pairs;
}
