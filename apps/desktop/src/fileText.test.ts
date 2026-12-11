import { expect, test } from "bun:test";

import { decodeText } from "./fileText.js";

const utf8 = (text: string) => new TextEncoder().encode(text);

test("UTF-8 text reads as it is, its byte order mark kept", () => {
  expect(decodeText(utf8("café\n"))).toEqual({ text: "café\n", exact: true });
  expect(decodeText(utf8("\ufeffa"))).toEqual({ text: "\ufeffa", exact: true });
  expect(decodeText(utf8("\ufffd"))).toEqual({ text: "\ufffd", exact: true });
});

test("text in another encoding shows, and says it can't be written back", () => {
  expect(decodeText(new Uint8Array([0x63, 0x61, 0x66, 0xe9]))).toEqual({ text: "caf\ufffd", exact: false });
});
