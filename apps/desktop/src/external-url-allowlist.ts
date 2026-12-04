/**
 * Scheme allowlist for external URLs: which text is a web URL that opens
 * in the person's browser (`tabs/refOpener.ts`). Pure — no IPC, no DOM.
 *
 * The default policy: allow http: and https: only. Reject every other
 * scheme — file:, javascript:, data:, blob:, app:, custom protocol
 * handlers, etc. — so a malicious page can't trick the renderer into
 * loading attacker-controlled local resources, executing inline JS, or
 * exfiltrating via odd transports.
 */

export type ExternalUrlVerdict = {
  ok: boolean;
  url?: string;
  reason?: ExternalUrlRejectionReason;
};

export type ExternalUrlRejectionReason =
  | "empty"
  | "malformed"
  | "scheme-not-allowed"
  | "host-empty";

const ALLOWED_SCHEMES = new Set(["http:", "https:"]);

/**
 * Validate a URL string as a web URL to open. Trims whitespace,
 * parses with the WHATWG URL parser, and checks the scheme + host.
 *
 * Returns the canonicalized URL string on success (parser-normalized
 * form, e.g. lowercased host, default ports stripped) or a structured
 * rejection reason on failure.
 */
export function classifyExternalUrl(input: string): ExternalUrlVerdict {
  const trimmed = (input ?? "").trim();
  if (!trimmed) return { ok: false, reason: "empty" };
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { ok: false, reason: "malformed" };
  }
  if (!ALLOWED_SCHEMES.has(parsed.protocol)) {
    return { ok: false, reason: "scheme-not-allowed" };
  }
  if (!parsed.host) return { ok: false, reason: "host-empty" };
  return { ok: true, url: parsed.toString() };
}
