import { describe, expect, test } from "bun:test";
import {
  formatDateOnly, formatTimeOnly, isSameCalendarDay,
  formatMetricValue,
  formatMetricValueExact,
  formatDurationMs,
  formatRelative,
  formatRelativeSeconds,
  formatSize,
} from "./format.js";

describe("formatSize", () => {
  test("a gigabyte and up reads in GB", () => {
    expect(formatSize(1282.8 * 1024 * 1024)).toBe("1.3 GB");
    expect(formatSize(2.1 * 1024 * 1024)).toBe("2.1 MB");
  });
});

describe("formatDateOnly", () => {
  test("returns a non-empty date label for a valid timestamp", () => {
    expect(formatDateOnly("2026-06-27T03:00:00").length).toBeGreaterThan(0);
  });
  test("a date with no time is that day, wherever the person is", () => {
    const zone = process.env.TZ;
    try {
      for (const tz of ["America/Chicago", "Pacific/Auckland", "UTC"]) {
        process.env.TZ = tz;
        expect(formatDateOnly("2026-12-10")).toBe(new Date(2026, 11, 10).toLocaleDateString());
      }
    } finally {
      if (zone === undefined) delete process.env.TZ;
      else process.env.TZ = zone;
    }
  });
  test("falls back to the raw string when unparseable", () => {
    expect(formatDateOnly("not a date")).toBe("not a date");
  });
});

describe("isSameCalendarDay", () => {
  test("true for two times on the same local day", () => {
    expect(isSameCalendarDay("2026-06-27T03:00:00", "2026-06-27T20:30:00")).toBe(true);
  });
  test("false across a day boundary", () => {
    expect(isSameCalendarDay("2026-06-27T23:59:00", "2026-06-28T00:01:00")).toBe(false);
  });
  test("false when either timestamp is unparseable", () => {
    expect(isSameCalendarDay("nope", "2026-06-27T03:00:00")).toBe(false);
    expect(isSameCalendarDay("2026-06-27T03:00:00", "")).toBe(false);
  });
});

describe("formatTimeOnly", () => {
  test("returns a non-empty time label for a valid timestamp", () => {
    expect(formatTimeOnly("2026-06-27T03:00:00").length).toBeGreaterThan(0);
  });
  test("falls back to the raw string when unparseable", () => {
    expect(formatTimeOnly("not a date")).toBe("not a date");
  });
});

describe("formatMetricValue", () => {
  // Expectations are computed through the SAME Intl configs the formatter
  // uses, so assertions hold under any OS locale the test host runs with —
  // what's under test is the ROUTING (unit branches, compact threshold),
  // not Intl itself.
  const grouped = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
  const compact = new Intl.NumberFormat(undefined, {
    notation: "compact",
    maximumFractionDigits: 1,
  });

  test("plain counts group with the locale's separators", () => {
    expect(formatMetricValue(1234)).toBe(grouped.format(1234));
  });
  test("large counts compact, with the exact form for hovers", () => {
    expect(formatMetricValue(240417)).toBe(compact.format(240417));
    expect(formatMetricValueExact(240417)).toBe(
      new Intl.NumberFormat(undefined, { maximumFractionDigits: 4 }).format(240417),
    );
  });
  test("integers render clean", () => {
    expect(formatMetricValue(5)).toBe(grouped.format(5));
  });
  test("percent unit renders one decimal with the sign attached", () => {
    expect(formatMetricValue(87.444, "%").endsWith("%")).toBe(true);
    expect(formatMetricValue(87.444, "%")).toBe(
      `${new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 }).format(87.444)}%`,
    );
  });
  test("ms unit humanizes into duration tiers", () => {
    expect(formatMetricValue(850, "ms").endsWith(" ms")).toBe(true);
    expect(formatMetricValue(1234, "ms").endsWith(" s")).toBe(true);
    expect(formatMetricValue(200_000, "ms").endsWith(" m")).toBe(true);
    expect(formatDurationMs(7_200_000).endsWith(" h")).toBe(true);
  });
  test("other units append after the locale-formatted number", () => {
    expect(formatMetricValue(1234, "lines")).toBe(`${grouped.format(1234)} lines`);
  });
  test("non-finite values pass through instead of formatting garbage", () => {
    expect(formatMetricValue(Number.NaN)).toBe("NaN");
  });
});

// The one "how long ago": every surface that says it uses these.
describe("formatRelative", () => {
  const now = Date.parse("2026-10-10T12:00:00Z");
  const ago = (ms: number) => new Date(now - ms).toISOString();
  test("says how long ago, coarsest unit that fits", () => {
    expect(formatRelative(ago(20_000), now)).toBe("just now");
    expect(formatRelative(ago(5 * 60_000), now)).toBe("5 min ago");
    expect(formatRelative(ago(3 * 3_600_000), now)).toBe("3 h ago");
    expect(formatRelative(ago(2 * 86_400_000), now)).toBe("2 d ago");
  });
  test("a time that isn't one comes back as given, and a time in the future is just now", () => {
    expect(formatRelative("whenever", now)).toBe("whenever");
    expect(formatRelative(ago(-60_000), now)).toBe("just now");
  });
  test("a unix-seconds time reads the same way", () => {
    expect(formatRelativeSeconds((now - 3 * 3_600_000) / 1000, now)).toBe("3 h ago");
  });
});
