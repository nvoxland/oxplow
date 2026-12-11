import { afterEach, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import type { Plugin } from "vite";
import config from "./vite.config.js";

// `vite` on a daemon of your own: the page says where its daemon is before any
// other script, as the shell does for a window it creates.

const html = readFileSync(new URL("./index.html", import.meta.url), "utf8");
const plugin = (config.plugins as Plugin[]).flat().find((p) => p.name === "oxplow-inject-daemon")!;
const served = () => (plugin.transformIndexHtml as (html: string) => string)(html);

afterEach(() => {
  delete process.env.VITE_OXPLOW_REMOTE;
  delete process.env.VITE_OXPLOW_REMOTE_TOKEN;
});

/** What the page's first script leaves on `window`. */
function injected(page: string): unknown {
  const script = /<script>([\s\S]*?)<\/script>/.exec(page)![1]!;
  const window: { __OXPLOW__?: unknown } = {};
  new Function("window", script)(window);
  return window.__OXPLOW__;
}

test("the dev page names the daemon first in its head, whatever the token holds", () => {
  process.env.VITE_OXPLOW_REMOTE = " http://127.0.0.1:7420 ";
  process.env.VITE_OXPLOW_REMOTE_TOKEN = "a$&b</script>$'c";
  const page = served();
  expect(page.indexOf("<script>")).toBe(page.indexOf("<head>") + "<head>".length);
  expect(injected(page)).toEqual({
    kind: "project",
    base: "http://127.0.0.1:7420",
    token: "a$&b</script>$'c",
    projectDir: null,
  });
});

test("with no daemon named the page is untouched, and a build never carries one", () => {
  expect(served()).toBe(html);
  expect(plugin.apply).toBe("serve");
});
