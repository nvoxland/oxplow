import type { Editor, Extensions } from "@tiptap/core";
import type { Node as DocNode } from "@tiptap/pm/model";
import Placeholder from "@tiptap/extension-placeholder";
import { TableCell, TableHeader, TableRow } from "@tiptap/extension-table";
import { Markdown, type MarkdownStorage } from "tiptap-markdown";
import { InternalLink } from "./InternalLink.js";
import { RefTitles } from "./RefTitles.js";
import { RefCompletion, type RefCompletionOptions } from "./RefCompletion.js";
import { FencedBlock } from "./FencedBlock.js";
import { Image, MarkdownTable, RawHtml, Starter } from "./markdownNodes.js";

/** tiptap-markdown's markdown-it, as `keepSource.ts` reads a text's blocks. */
interface MarkdownIt {
  parse(text: string, env: object): Array<{ level: number; nesting: number; map: [number, number] | null }>;
}

// tiptap-markdown doesn't augment Tiptap 3's typed `Storage`, so
// `editor.storage.markdown` would otherwise be unknown.
declare module "@tiptap/core" {
  interface Storage {
    markdown: MarkdownStorage & {
      parser: { parse(content: string): string; md: MarkdownIt };
      serializer: { serialize(doc: DocNode): string };
    };
  }
}

/** The whole document as markdown, in the editor's spelling. What is
 *  saved is `storedText` (`keepSource.ts`). */
export function getMarkdown(editor: Editor): string {
  return editor.storage.markdown?.getMarkdown() ?? "";
}

/**
 * The extension list every `RichTextField` mounts. Lives outside the
 * component so tests exercise the real configuration, not a copy.
 */
export function richTextExtensions({
  inlineOnly = false,
  placeholder = "",
  refCompletion,
}: { inlineOnly?: boolean; placeholder?: string; refCompletion?: RefCompletionOptions } = {}): Extensions {
  return [
    Starter.configure({
      // Replaced by FencedBlock (which `extend`s CodeBlock under the
      // same name "codeBlock"). Avoid the duplicate name warning.
      codeBlock: false,
      // Replaced by InternalLink (StarterKit bundles Link since Tiptap 3).
      link: false,
      // Markdown has no underline syntax and we parse/serialize with
      // html:false, so an underline mark would vanish on save.
      underline: false,
      // Inline-only fields skip block features at the schema level.
      heading: inlineOnly ? false : undefined,
      bulletList: inlineOnly ? false : undefined,
      orderedList: inlineOnly ? false : undefined,
      blockquote: inlineOnly ? false : undefined,
      horizontalRule: inlineOnly ? false : undefined,
    }),
    FencedBlock,
    InternalLink,
    Image,
    RawHtml,
    // A bare ref link shows its title, as in the viewer (decorations only).
    RefTitles,
    // `[[` completes over resources, when the owner gives a search.
    ...(refCompletion ? [RefCompletion.configure(refCompletion)] : []),
    // GFM tables (block content — off for inline-only fields). markdown-it parses
    // them and `MarkdownTable` writes them.
    ...(inlineOnly ? [] : [MarkdownTable.configure({ resizable: true }), TableRow, TableHeader, TableCell]),
    Placeholder.configure({ placeholder }),
    Markdown.configure({
      html: false,
      linkify: false,
      breaks: false,
      transformPastedText: true,
      transformCopiedText: false,
    }),
  ];
}
