/**
 * Where a markdown text is code: fenced blocks (``` and ~~~, closed by a
 * run at least as long as the one that opened them), indented blocks and
 * inline spans. What rewrites a text's links leaves these alone
 * (`markdownLinks.ts`); `mask_code_regions` in `oxplow-domain` is the same
 * rule where the links are indexed.
 */

/** A line's quote and list markers, and the fence after them. */
const FENCE = /^(?:\s|>|[-*+]\s|\d{1,9}[.)]\s)*(`{3,}|~{3,})(.*)$/;
const LIST_ITEM = /^ {0,3}(?:[-*+]|\d{1,9}[.)])(?:\s|$)/;

/** `body` with `rewrite` run over each stretch of it that is not code. */
export function mapProse(body: string, rewrite: (prose: string) => string): string {
  let out = "";
  let prose = "";
  let fence: { char: string; length: number } | null = null;
  let indentedCode = false;
  let inList = false;
  let afterBlank = true;
  const flush = () => {
    if (prose) out += mapOutsideSpans(prose, rewrite);
    prose = "";
  };
  for (const line of body.split(/(?<=\n)/)) {
    const text = line.replace(/\r?\n$/, "");
    const blank = text.trim() === "";
    const run = FENCE.exec(text);
    if (fence) {
      out += line;
      if (run && run[1]![0] === fence.char && run[1]!.length >= fence.length && run[2]!.trim() === "") fence = null;
      afterBlank = false;
      continue;
    }
    if (run && !(run[1]![0] === "`" && run[2]!.includes("`"))) {
      flush();
      out += line;
      fence = { char: run[1]![0]!, length: run[1]!.length };
      continue;
    }
    if (blank) {
      // A span doesn't cross a blank line.
      flush();
      out += line;
      afterBlank = true;
      continue;
    }
    if (LIST_ITEM.test(text)) inList = true;
    else if (afterBlank && !/^\s/.test(text)) inList = false;
    indentedCode = !inList && /^(?: {4}| {0,3}\t)/.test(text) && (afterBlank || indentedCode);
    afterBlank = false;
    if (indentedCode) {
      flush();
      out += line;
    } else {
      prose += line;
    }
  }
  flush();
  return out;
}

/** `text`, a paragraph's worth of lines, with `rewrite` run over what is
 *  between its code spans. A run of backticks opens one only when a run of
 *  the same length closes it. */
function mapOutsideSpans(text: string, rewrite: (prose: string) => string): string {
  let out = "";
  let from = 0;
  let at = 0;
  while (at < text.length) {
    if (text[at] === "\\") {
      at += 2;
      continue;
    }
    if (text[at] !== "`") {
      at += 1;
      continue;
    }
    const run = /^`+/.exec(text.slice(at))![0].length;
    let close = -1;
    for (const m of text.slice(at + run).matchAll(/`+/g)) {
      if (m[0].length === run) {
        close = at + run + m.index + run;
        break;
      }
    }
    if (close === -1) {
      at += run;
      continue;
    }
    out += rewrite(text.slice(from, at)) + text.slice(at, close);
    from = at = close;
  }
  return out + rewrite(text.slice(from));
}
