# Web links

What this doc covers: where an `http(s)` link goes when a person or an
agent opens it, and why oxplow has no browser of its own.

## A web link opens in the person's browser

Every `http(s)` URL opens in the system browser. A URL is never a tab,
and oxplow opens no window for it.

- `tabs/refOpener.ts` decides where a URI opens. A text that
  `classifyExternalUrl` (`external-url-allowlist.ts`, http and https only)
  takes is `{ browser: url }`. `refFromTabId` returns null for it.
- `openRef` (every link in a page, the rail, the palette, a search hit)
  sends that target to `RefHost.browse`, which the window sets to
  `openInBrowser`.
- `oxplow.window.navigate` (`tabs/navigation.ts`, `planNavigation`) with
  a web URL opens the browser and changes nothing in the window. It
  answers `{ opened: null, browser: <url> }`.
- A markdown web link (`components/Markdown/links.ts`) and Open In ▸
  Browser (`openIn.ts`) open the browser directly.

The browser itself is `tauri-bridge/systemBrowser.ts`
(`openInSystemBrowser`, through `tauri-plugin-shell`'s `shell:allow-open`;
http(s), `mailto:` and `tel:` only). In a plain-browser session it is a
new browser tab. Never `window.open` in a project window: WKWebView has no
new-window handler there, so it does nothing.

## Why no in-app web page

oxplow once opened a URL as a tab whose page (`viz: embed`) opened the
site in a sandboxed `WebviewWindow` with an empty capability. It was
removed because:

- It was a weak second browser: no address bar, no password manager, no
  extensions, and a cookie jar of its own, so the person was logged out
  of the sites they link to most (GitHub, Jira).
- Sign-in pages often refuse embedded webviews (RFC 8252).
- A page inside the tab (a Tauri child webview, or an iframe) costs much
  more: a native webview draws over oxplow's menus and takes the
  keyboard, and most sites refuse framing (`X-Frame-Options`,
  `frame-ancestors`) and lose their cookies in an iframe.

The person's browser already has their logins and its own security
updates. Don't add an in-app browser back without revisiting this.

The `https` and `http` resource types stay: a link field can be `about`
a web URL, and the `url` label filter still formats one.
