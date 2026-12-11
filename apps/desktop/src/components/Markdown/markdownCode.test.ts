import { expect, test } from "bun:test";
import wikilinks from "../../../../../crates/oxplow-domain/tests/fixtures/wikilinks.json";
import { mapProse } from "./markdownCode.js";

// What is code is one rule for the app and for `mask_code_regions`
// (`oxplow-domain`), which indexes a text's links: one list of cases.
for (const { text, prose } of wikilinks.prose) {
  test(`what of ${JSON.stringify(text)} is prose`, () => {
    let seen = "";
    const same = mapProse(text, (t) => {
      seen += t;
      return t;
    });
    expect(same).toBe(text);
    expect(seen.replace(/\s/g, "")).toBe(prose);
  });
}
