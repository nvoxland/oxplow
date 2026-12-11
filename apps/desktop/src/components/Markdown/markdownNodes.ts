/**
 * How the editor's nodes are written as markdown, where tiptap-markdown's
 * own way loses text: an image, HTML in a line, a task's `[ ]`, a `|` in a
 * table's cell, a cell of two paragraphs, a fence around a fence.
 */
import { Mark, Node, mergeAttributes } from "@tiptap/core";
import type { Node as DocNode } from "@tiptap/pm/model";
import { Table } from "@tiptap/extension-table";
import StarterKit from "@tiptap/starter-kit";

/** tiptap-markdown's serializer state, as these use it. */
export interface MarkdownState {
  out: string;
  inTable: boolean;
  /** The first paragraph of the list item being written. */
  itemStart?: DocNode | null;
  write(text?: string): void;
  text(text: string, escape?: boolean): void;
  ensureNewLine(): void;
  closeBlock(node: DocNode): void;
  renderContent(parent: DocNode): void;
  renderInline(parent: DocNode): void;
}

interface MarkdownItLike {
  inline: {
    ruler: { before(name: string, rule: string, fn: (state: InlineState, silent: boolean) => boolean): void };
  };
  renderer: { rules: Record<string, unknown> };
  utils: { escapeHtml(text: string): string };
}
interface InlineState {
  src: string;
  pos: number;
  push(type: string, tag: string, nesting: number): { content: string };
}

/** A tag, a closing tag or a comment, as CommonMark's inline HTML. */
const HTML = /^(?:<[A-Za-z][A-Za-z0-9-]*(?:\s+[A-Za-z_:][\w.:-]*(?:\s*=\s*(?:[^\s"'=<>`]+|'[^']*'|"[^"]*"))?)*\s*\/?>|<\/[A-Za-z][A-Za-z0-9-]*\s*>|<!--[\s\S]*?-->)/;

/** HTML in the text, shown as it is written and saved so. Typed text that
 *  looks like a tag is text: it is saved escaped. */
export const RawHtml = Mark.create({
  name: "rawHtml",
  priority: 10,
  inclusive: false,
  parseHTML: () => [{ tag: "span[data-raw-html]" }],
  renderHTML: ({ HTMLAttributes }) => ["span", mergeAttributes(HTMLAttributes, { "data-raw-html": "" }), 0],
  addStorage() {
    const taught = new WeakSet<MarkdownItLike>();
    return {
      markdown: {
        serialize: { open: "", close: "", escape: false },
        parse: {
          setup(md: MarkdownItLike) {
            if (taught.has(md)) return;
            taught.add(md);
            md.inline.ruler.before("html_inline", "raw_html", (state, silent) => {
              const html = state.src[state.pos] === "<" ? HTML.exec(state.src.slice(state.pos))?.[0] : undefined;
              if (!html) return false;
              if (!silent) state.push("raw_html", "", 0).content = html;
              state.pos += html.length;
              return true;
            });
            // A wrapped line's end is a space. As a line end, the parser
            // would drop it after any element (code, a mark, a link).
            md.renderer.rules.softbreak = () => " ";
            md.renderer.rules.raw_html = (tokens: Array<{ content: string }>, at: number) =>
              `<span data-raw-html>${md.utils.escapeHtml(tokens[at]!.content)}</span>`;
          },
        },
      },
    };
  },
});

/** An image, written as `![alt](src "title")` (tiptap-markdown's own, by
 *  the node's name). */
export const Image = Node.create({
  name: "image",
  inline: true,
  group: "inline",
  draggable: true,
  addAttributes: () => ({ src: { default: null }, alt: { default: null }, title: { default: null } }),
  parseHTML: () => [{ tag: "img[src]" }],
  renderHTML: ({ HTMLAttributes }) => ["img", HTMLAttributes],
});

/** Text with what markdown would read as HTML escaped. */
function escapeHtml(text: string): string {
  return text.replace(/&(?=#?\w+;)/g, "&amp;").replace(/<(?=[A-Za-z/!?])/g, "&lt;");
}

const TASK = /^\[[ xX]\](?=\s|$)/;

const WRITERS: Record<string, (state: MarkdownState, node: DocNode, parent: DocNode, index: number) => void> = {
  text(state, node, parent, index) {
    let text = node.text ?? "";
    // `[ ] ` at an item's start is the task's box, not text to escape.
    const box = index === 0 && state.itemStart === parent ? TASK.exec(text)?.[0] : undefined;
    if (box) {
      state.text(box, false);
      text = text.slice(box.length);
    }
    state.text(escapeHtml(text));
  },
  listItem(state, node) {
    state.itemStart = node.firstChild;
    state.renderContent(node);
  },
  paragraph(state, node) {
    // What comes before its line (the gap, a quote's `> `) is written before
    // a mark opens it: the serializer takes a mark to start where the text
    // ended when it was opened.
    if (node.childCount > 0) state.write();
    state.renderInline(node);
    state.closeBlock(node);
  },
  hardBreak(state, node, parent, index) {
    // The last ones break nothing.
    for (let i = index + 1; i < parent.childCount; i += 1) {
      if (parent.child(i).type === node.type) continue;
      state.write(state.inTable ? "<br>" : "\\\n");
      // The next line's `> `, before a mark opens on it.
      state.write();
      return;
    }
  },
};

/** StarterKit with `WRITERS` in its nodes, and code that may be bold, struck
 *  or a link's text as markdown's may (Tiptap's takes every other mark off).
 *  Code is the innermost mark: what is in it isn't escaped. */
export const Starter = StarterKit.extend({
  addExtensions() {
    return (this.parent?.() ?? []).map((extension) => {
      if (extension.name === "code") return (extension as Mark).extend({ excludes: "", priority: 10 });
      const serialize = WRITERS[extension.name];
      if (!serialize || extension.type !== "node") return extension;
      return (extension as Node).extend({
        addStorage() {
          return { ...this.parent?.(), markdown: { serialize } };
        },
      });
    });
  },
});

/** A fence longer than any run of backticks at a line's start in it. */
export function writeCodeBlock(state: MarkdownState, node: DocNode): void {
  const runs = [...node.textContent.matchAll(/^\s*(`{3,})/gm)].map((m) => m[1]!.length);
  const fence = "`".repeat(Math.max(3, ...runs.map((n) => n + 1)));
  state.write(`${fence}${(node.attrs.language as string | null) ?? ""}\n`);
  state.text(node.textContent, false);
  state.ensureNewLine();
  state.write(fence);
  state.closeBlock(node);
}

const RULE: Record<string, string> = { left: ":--", right: "--:", center: ":-:" };

/** A GFM table: its first row is the header, a cell's blocks and breaks
 *  are `<br>`, and a `|` in a cell is escaped (in code too). */
export const MarkdownTable = Table.extend({
  addStorage() {
    return {
      ...this.parent?.(),
      markdown: {
        serialize(state: MarkdownState, table: DocNode) {
          state.inTable = true;
          table.forEach((row, _offset, r) => {
            state.write("|");
            row.forEach((cell) => {
              state.write(" ");
              const from = state.out.length;
              cell.descendants((node) => {
                if (!node.isTextblock) return true;
                if (node.childCount === 0) return false;
                if (state.out.length > from) state.write("<br>");
                state.renderInline(node);
                return false;
              });
              const text = state.out.slice(from).replace(/\n/g, "<br>").replace(/(?<!\\)\|/g, "\\|");
              state.out = state.out.slice(0, from) + text;
              state.write(text ? " |" : "|");
            });
            state.ensureNewLine();
            if (r > 0) return;
            const rules: string[] = [];
            row.forEach((cell) => void rules.push(RULE[cell.attrs.align as string] ?? "---"));
            state.write(`| ${rules.join(" | ")} |`);
            state.ensureNewLine();
          });
          state.closeBlock(table);
          state.inTable = false;
        },
      },
    };
  },
});
