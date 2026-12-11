import { afterEach, expect, test } from "bun:test";
import { Editor } from "@tiptap/react";
import { loadedText, storedText, type LoadedText } from "./keepSource.js";
import { richTextExtensions } from "./richTextExtensions.js";

// An edit changes the block it is in. Every other block is saved as its
// author wrote it, whatever the editor can or can't hold.

let editor: Editor | null = null;
afterEach(() => {
  editor?.destroy();
  editor = null;
});

function open(stored: string): { editor: Editor; loaded: LoadedText; text: () => string } {
  const loaded = loadedText(stored);
  const ed = new Editor({ extensions: richTextExtensions(), content: loaded.shown });
  editor = ed;
  return { editor: ed, loaded, text: () => storedText(ed, loaded) };
}

/** Type `add` right before `at` in the document's text. */
function typeBefore(ed: Editor, at: string, add: string) {
  let pos: number | null = null;
  ed.state.doc.descendants((node, p) => {
    if (pos === null && node.isText && node.text!.includes(at)) pos = p + node.text!.indexOf(at);
  });
  if (pos === null) throw new Error(`no “${at}” in ${ed.state.doc.textContent}`);
  ed.view.dispatch(ed.state.tr.insertText(add, pos));
}

const PAGE = `---
title: A page
---

# Heading
right under it, a line
broken here

<details><summary>More</summary>

Text<br>and <kbd>K</kbd> <!-- note -->

</details>

![shot](https://x/a.png)

* star
* list

- [ ] one
- [x] two

| a | b |
|:--|--:|
| x \\| y | \`c \\| d\` |

\`\`\`\`md
\`\`\`ts
inner
\`\`\`
\`\`\`\`

~~~
[[not/a/link.ts]]
~~~

See [[src/__init__.py]], [[src/a.ts|the file]] and [a ref][r].

[r]: https://example.com

Last one.
`;

test("a text nobody edited is the stored text", () => {
  expect(open(PAGE).text()).toBe(PAGE);
});

test("an edit changes its own block and no other", () => {
  const { editor: ed, text } = open(PAGE);
  typeBefore(ed, "Last one.", "The ");
  expect(text()).toBe(PAGE.replace("Last one.", "The Last one."));
});

test("an edit at the top keeps everything under it", () => {
  const { editor: ed, text } = open(PAGE);
  typeBefore(ed, "Heading", "My ");
  expect(text()).toBe(PAGE.replace("# Heading\n", "# My Heading\n\n"));
});

test("two edits keep what is between them", () => {
  const { editor: ed, text } = open(PAGE);
  typeBefore(ed, "Last one.", "The ");
  typeBefore(ed, "Heading", "My ");
  expect(text()).toBe(PAGE.replace("# Heading\n", "# My Heading\n\n").replace("Last one.", "The Last one."));
});

test("a deleted block goes, and its neighbours stay as they were", () => {
  const { editor: ed, text } = open("* a\n\n![x](y.png)\n\n* b\n\nend\n");
  const image = ed.state.doc.child(1);
  const at = ed.state.doc.child(0).nodeSize;
  ed.view.dispatch(ed.state.tr.delete(at, at + image.nodeSize));
  expect(text()).toBe("* a\n\n* b\n\nend\n");
});

test("a new block is written between the ones it was typed between", () => {
  const { editor: ed, text } = open("* a\n\n* b\n\n<kbd>K</kbd>\n");
  ed.commands.insertContentAt(ed.state.doc.content.size, { type: "paragraph", content: [{ type: "text", text: "new" }] });
  expect(text()).toBe("* a\n\n* b\n\n<kbd>K</kbd>\n\nnew\n");
});

test("an edited block keeps what it holds", () => {
  const edited = (stored: string, at: string) => {
    const { editor: ed, text } = open(stored);
    typeBefore(ed, at, "X");
    const out = text();
    editor?.destroy();
    return out;
  };
  expect(edited("see ![shot](https://x/a.png) here", "here")).toBe("see ![shot](https://x/a.png) Xhere");
  expect(edited("- [ ] one\n- [x] two", "two")).toBe("- [ ] one\n- [x] Xtwo");
  expect(edited("1. [ ] one\n2. plain", "plain")).toBe("1. [ ] one\n2. Xplain");
  expect(edited("a <kbd>K</kbd> & b<br>c", "a ")).toBe("Xa <kbd>K</kbd> & b<br>c");
  expect(edited("| a | b |\n| --- | --- |\n| x \\| y | `c \\| d` |\n| z | w |", "z")).toBe("| a | b |\n| --- | --- |\n| x \\| y | `c \\| d` |\n| Xz | w |");
  expect(edited("````md\n```ts\ninner\n```\n````", "inner")).toBe("````md\n```ts\nXinner\n```\n````");
  expect(edited("at [[src/__init__.py]] now", "now")).toBe("at [[src/__init__.py]] Xnow");
  expect(edited("| a |\n| --- |\n| [[src/a.ts\\|the file]] z |", "z")).toBe("| a |\n| --- |\n| [[src/a.ts\\|the file]] Xz |");
});

test("a wrapped line keeps a space where it broke, whatever is before the break", () => {
  for (const before of ["`code`", "**bold**", "[a](https://example.com)", "[[src/a.ts]]", "<kbd>K</kbd>", "plain"]) {
    const { editor: ed, text } = open(`See ${before}\nthen one lookup.\n`);
    typeBefore(ed, "lookup", "quick ");
    expect(text()).toBe(`See ${before} then one quick lookup.\n`);
    ed.destroy();
  }
});

test("a quote's later paragraph that starts with a mark keeps its line and its mark", () => {
  for (const [stored, saved] of [
    ["> **A.** Done.\n>\n> **Why.** So.\n", "> **A.** X Done.\n>\n> **Why.** So.\n"],
    ["> Is Done.\n>\n> *Why* so.\n", "> Is X Done.\n>\n> *Why* so.\n"],
    ["> Is Done.\\\n> **Why** so.\n", "> Is X Done.\\\n> **Why** so.\n"],
  ] as const) {
    const { editor: ed, text } = open(stored);
    typeBefore(ed, "Done", "X ");
    expect(text()).toBe(saved);
    ed.destroy();
  }
});

test("a text whose blocks can't be told apart is the stored text until it is edited", () => {
  const stored = "1. ```sh\n   make\n   ```\n2. then run it\n\n<kbd>K</kbd> [a][r]\n\n[r]: https://example.com\n";
  const { editor: ed, text } = open(stored);
  expect(text()).toBe(stored);
  typeBefore(ed, "then run", "and ");
  expect(text()).toContain("and then run it");
  expect(text()).toContain("make");
});

test("code keeps the marks around it", () => {
  for (const line of ["a **b `c_d` e** f", "a [`c`](https://x/y) f", "a *`c`* f", "a ~~b `c`~~ f"]) {
    const { editor: ed, text } = open(line);
    typeBefore(ed, "f", "!");
    expect(text()).toBe(line.replace(/f$/, "!f"));
    ed.destroy();
  }
});

test("an emptied text is empty, and text typed in an empty one is all there is", () => {
  const { editor: ed, text } = open("one\n\ntwo\n");
  ed.commands.clearContent();
  expect(text().trim()).toBe("");
  editor?.destroy();
  const blank = open("");
  blank.editor.commands.insertContentAt(0, "Hi");
  expect(blank.text()).toBe("Hi");
});

test("a text with Windows line ends keeps them where nobody edited", () => {
  const { editor: ed, text } = open("* a\r\n\r\n<b>x</b>\r\n\r\nend\r\n");
  typeBefore(ed, "end", "the ");
  expect(text()).toBe("* a\r\n\r\n<b>x</b>\r\n\r\nthe end\r\n");
});
