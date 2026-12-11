import type { ILink, ILinkProvider, Terminal } from "@xterm/xterm";
import { describe, expect, it, test } from "bun:test";
import {
  createMemoizedScanner,
  findFilePathMatches,
  findUrlMatches,
  installFilePathLinkProvider,
  installUrlLinkProvider,
} from "./terminal-link-provider.js";

describe("findFilePathMatches", () => {
  it("finds a relative path with extension", () => {
    const m = findFilePathMatches("see apps/desktop/src/App.tsx for details");
    expect(m).toEqual([
      { start: 4, end: 28, text: "apps/desktop/src/App.tsx", line: undefined, column: undefined },
    ]);
  });

  it("captures :line suffix", () => {
    const m = findFilePathMatches("apps/desktop/src/App.tsx:42 broken");
    expect(m).toEqual([
      { start: 0, end: 27, text: "apps/desktop/src/App.tsx", line: 42, column: undefined },
    ]);
  });

  it("captures :line:col suffix", () => {
    const m = findFilePathMatches("crates/oxplow-app/src/lib.rs:120:8");
    expect(m).toEqual([
      { start: 0, end: 34, text: "crates/oxplow-app/src/lib.rs", line: 120, column: 8 },
    ]);
  });

  it("strips trailing prose punctuation", () => {
    const m = findFilePathMatches("see apps/desktop/src/App.tsx:627.");
    expect(m).toEqual([
      { start: 4, end: 32, text: "apps/desktop/src/App.tsx", line: 627, column: undefined },
    ]);
  });

  it("handles absolute paths", () => {
    const m = findFilePathMatches("/etc/hosts is real");
    expect(m).toEqual([
      { start: 0, end: 10, text: "/etc/hosts", line: undefined, column: undefined },
    ]);
  });

  it("handles ./ and ../ prefixes", () => {
    const m = findFilePathMatches("./foo.ts and ../bar.rs");
    expect(m.map((x) => x.text)).toEqual(["./foo.ts", "../bar.rs"]);
  });

  it("matches a bare extensioned filename", () => {
    const m = findFilePathMatches("edit Cargo.toml please");
    expect(m).toEqual([
      { start: 5, end: 15, text: "Cargo.toml", line: undefined, column: undefined },
    ]);
  });

  it("rejects URLs", () => {
    const m = findFilePathMatches("see https://example.com/foo.html for context");
    expect(m).toEqual([]);
  });

  it("drops path-shaped tokens that validatePath rejects", () => {
    // A collector name in prose looks like name.ext but isn't a real file.
    const validate = (p: string) => p === "apps/desktop/src/App.tsx";
    const prose = findFilePathMatches("the oxplow.junit collector", validate);
    expect(prose).toEqual([]);
    const real = findFilePathMatches("see apps/desktop/src/App.tsx now", validate);
    expect(real.map((x) => x.text)).toEqual(["apps/desktop/src/App.tsx"]);
  });

  it("validatePath gets the bare path without the line:col suffix", () => {
    const seen: string[] = [];
    findFilePathMatches("apps/desktop/src/App.tsx:42 here", (p) => {
      seen.push(p);
      return true;
    });
    expect(seen).toEqual(["apps/desktop/src/App.tsx"]);
  });

  it("rejects bare numbers and version-y dots", () => {
    const m = findFilePathMatches("version 1.5 of x has 3.14 problems");
    expect(m).toEqual([]);
  });

  it("rejects time-of-day", () => {
    const m = findFilePathMatches("ran at 12:34 today");
    expect(m).toEqual([]);
  });

  it("finds multiple paths on a line", () => {
    const m = findFilePathMatches("moved foo/a.ts to bar/b.ts:10");
    expect(m.map((x) => `${x.text}:${x.line ?? ""}`)).toEqual([
      "foo/a.ts:",
      "bar/b.ts:10",
    ]);
  });

  it("excludes surrounding quote chars", () => {
    const m = findFilePathMatches('opened "apps/desktop/src/App.tsx" already');
    expect(m).toEqual([
      { start: 8, end: 32, text: "apps/desktop/src/App.tsx", line: undefined, column: undefined },
    ]);
  });

  it("excludes a trailing closing paren", () => {
    const m = findFilePathMatches("(see apps/desktop/src/App.tsx:42)");
    expect(m).toEqual([
      { start: 5, end: 32, text: "apps/desktop/src/App.tsx", line: 42, column: undefined },
    ]);
  });

  it("handles backticked paths", () => {
    const m = findFilePathMatches("the `apps/desktop/src/App.tsx` file");
    expect(m).toEqual([
      { start: 5, end: 29, text: "apps/desktop/src/App.tsx", line: undefined, column: undefined },
    ]);
  });

  it("ignores http path with no scheme prefix when colon-port-y", () => {
    // `localhost:3000` should NOT match — no slash, no extension.
    const m = findFilePathMatches("listening on localhost:3000");
    expect(m).toEqual([]);
  });

  it("rejects email-shaped tokens", () => {
    const m = findFilePathMatches("contact nathan@voxland.net for info");
    expect(m).toEqual([]);
  });
});

describe("createMemoizedScanner", () => {
  it("scans a text once, then serves repeats from cache (same reference)", () => {
    let calls = 0;
    const scan = createMemoizedScanner((t) => {
      calls++;
      return findFilePathMatches(t);
    });
    const a = scan("open src/main.rs:10 now");
    const b = scan("open src/main.rs:10 now");
    expect(calls).toBe(1); // second call was a cache hit
    expect(b).toBe(a); // same cached array, not a recompute
    expect(a).toEqual([{ start: 5, end: 19, text: "src/main.rs", line: 10, column: undefined }]);
  });

  it("recomputes for different text", () => {
    let calls = 0;
    const scan = createMemoizedScanner((t) => {
      calls++;
      return findFilePathMatches(t);
    });
    scan("a.ts");
    scan("b.ts");
    expect(calls).toBe(2);
  });

  it("is bounded — evicts the oldest entry past the cap", () => {
    let calls = 0;
    const scan = createMemoizedScanner(() => {
      calls++;
      return [];
    }, 2);
    scan("1"); // miss (cache [1])
    scan("2"); // miss (cache [1,2])
    scan("3"); // miss → evicts "1" (cache [2,3])
    scan("2"); // hit
    expect(calls).toBe(3);
    scan("1"); // "1" was evicted → recompute
    expect(calls).toBe(4);
  });

  it("is a true LRU — a hit refreshes recency so it survives eviction", () => {
    let calls = 0;
    const scan = createMemoizedScanner(() => {
      calls++;
      return [];
    }, 2);
    scan("a"); // [a]
    scan("b"); // [a,b]
    scan("a"); // hit → refresh recency → [b,a]
    scan("c"); // miss → evict LRU "b" (not "a") → [a,c]
    scan("a"); // still cached because it was recently used
    // Under FIFO "a" would have been evicted by "c" and recomputed here.
    expect(calls).toBe(3); // only a, b, c ever computed
  });
});

// A web URL in terminal output is a link of its own: the browser opens it,
// and the path scanner skips it.
describe("findUrlMatches", () => {
  it("finds http(s) URLs, without trailing prose punctuation", () => {
    const line = "see https://example.com/a?b=1, or (http://x.io/p).";
    expect(findUrlMatches(line)).toEqual([
      { start: 4, end: 29, url: "https://example.com/a?b=1" },
      { start: 35, end: 48, url: "http://x.io/p" },
    ]);
  });
  it("a URL's own balanced parentheses stay", () => {
    expect(findUrlMatches("https://en.wikipedia.org/wiki/Foo_(bar)").map((m) => m.url)).toEqual([
      "https://en.wikipedia.org/wiki/Foo_(bar)",
    ]);
  });
  it("a URL's own brackets stay; a closing one it didn't open goes", () => {
    expect(findUrlMatches("[http://[::1]:5173/x?q=[1]]").map((m) => m.url)).toEqual(["http://[::1]:5173/x?q=[1]"]);
  });
  it("no scheme, no URL", () => {
    expect(findUrlMatches("example.com and ftp://x")).toEqual([]);
  });
});

/** A terminal of `cols` columns that shows `lines`, each wrapped. */
function wrapped(cols: number, lines: string[]) {
  const rows = lines.flatMap((line) =>
    Array.from({ length: Math.max(1, Math.ceil(line.length / cols)) }, (_, i) => ({
      isWrapped: i > 0,
      translateToString: (trim?: boolean) => {
        const cells = line.slice(i * cols, (i + 1) * cols).padEnd(cols);
        return trim ? cells.trimEnd() : cells;
      },
    })),
  );
  let provider: ILinkProvider | null = null;
  const term = {
    cols,
    buffer: { active: { length: rows.length, getLine: (i: number) => rows[i] } },
    registerLinkProvider: (p: ILinkProvider) => {
      provider = p;
      return { dispose() {} };
    },
  } as unknown as Terminal;
  const linksAt = (row: number) => {
    let found: ILink[] = [];
    provider!.provideLinks(row, (links) => void (found = links ?? []));
    return found.map((l) => ({ text: l.text, start: l.range.start, end: l.range.end }));
  };
  return { term, linksAt };
}

test("a link on any row of a wrapped line is found from each of its rows", () => {
  const url = "https://example.com/a";
  const { term, linksAt } = wrapped(20, ["before", `${"x".repeat(24)} src/a.ts then`, "after src/b.ts"]);
  installFilePathLinkProvider(term, { onActivate: () => {} });
  const link = { text: "src/a.ts", start: { x: 6, y: 3 }, end: { x: 13, y: 3 } };
  expect(linksAt(2)).toEqual([link]);
  expect(linksAt(3)).toEqual([link]);
  expect(linksAt(4)).toEqual([{ text: "src/b.ts", start: { x: 7, y: 4 }, end: { x: 14, y: 4 } }]);
  const web = wrapped(20, [`${"x".repeat(30)} ${url}`]);
  installUrlLinkProvider(web.term, { onActivate: () => {} });
  const at = { text: url, start: { x: 12, y: 2 }, end: { x: 12, y: 3 } };
  for (const row of [1, 2, 3]) expect(web.linksAt(row)).toEqual([at]);
});

test("a wrapped row that ends in blanks keeps its columns", () => {
  const { term, linksAt } = wrapped(10, ["ab        src/a.ts"]);
  installFilePathLinkProvider(term, { onActivate: () => {} });
  expect(linksAt(1)).toEqual([{ text: "src/a.ts", start: { x: 1, y: 2 }, end: { x: 8, y: 2 } }]);
});
