/**
 * A page's Contents, a menu in its nav bar (`ContentsMenu`): the markdown headings (`h2`, `h3`) in
 * the page's body and, once the page has two or more sections (a
 * `sections` viz's subsections count), its sections' headings, in order,
 * the one on screen marked; a click scrolls to it. A section nested in
 * another (a `sections` viz's subsections, and its groups) is listed under
 * its parent, the first `CONTENTS_SUBSECTIONS_MAX` of them per parent, then
 * one "… N more" that scrolls to the parent.
 * Nothing is declared: a page whose body has markdown with headings (a
 * viewer or an editor, `.oxplow-md`) or a document of several sections
 * gets it, one without shows nothing. It follows the body as it changes
 * (an edit, a re-run).
 */
import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { TableOfContents } from "lucide-react";

interface Heading {
  /** What a click scrolls to. */
  el: HTMLElement;
  /** Where it sits in the page, when that isn't `el` (a "… N more" is
   *  where the first left-out subsection is, but goes to the parent). */
  at?: HTMLElement;
  text: string;
  level: 2 | 3 | 4;
}

const HEADINGS = ".oxplow-md h2, .oxplow-md h3, .ox-section-title";
const SECTION_HEADING = "ox-section-title";
/** Sections a page has before Contents lists them: a page with a single
 *  one has none. `contentsHas` counts with it. */
export const CONTENTS_FROM = 2;
/** The most subsections of one `sections` viz Contents lists, under their
 *  parent; a viz with more (every page of an extension, a hundred of
 *  them) ends in one "… N more" that goes to the parent. */
export const CONTENTS_SUBSECTIONS_MAX = 10;
/** What a `sections` viz's root carries: its row count. */
export const SUBSECTIONS_ATTR = "data-sections";

/** The element that scrolls `el`: itself or its nearest ancestor that does. */
function scrollParent(el: HTMLElement): HTMLElement | null {
  for (let at: HTMLElement | null = el; at; at = at.parentElement) {
    const overflow = getComputedStyle(at).overflowY;
    if ((overflow === "auto" || overflow === "scroll") && at.scrollHeight > at.clientHeight) return at;
  }
  return null;
}

/** A section that drew nothing under its heading (not one folded shut):
 *  hidden (the kit's `.ox-section` rule), so not a place to go to. A
 *  section that `keepEmpty` is drawn, so it stays. */
function emptySection(el: HTMLElement): boolean {
  const section = el.closest<HTMLElement>(".ox-section");
  return (
    !!section &&
    !section.hasAttribute("data-keep") &&
    !section.hasAttribute("data-collapsed") &&
    Array.from(section.children).every((c) => c.classList.contains("ox-section-head"))
  );
}

function headingsIn(root: HTMLElement): Heading[] {
  const all = Array.from(root.querySelectorAll<HTMLElement>(HEADINGS)).filter((el) => !emptySection(el));
  const sections = all.filter((el) => el.classList.contains(SECTION_HEADING)).length;
  const out: Heading[] = [];
  // How many each `sections` viz's container has listed so far, and the
  // sections left out (what is under one is left out with it).
  const listed = new Map<HTMLElement, number>();
  const leftOut = new Set<Element>();
  for (const el of all) {
    const isSection = el.classList.contains(SECTION_HEADING);
    if (isSection && sections < CONTENTS_FROM) continue;
    const own = el.closest("section");
    if (isSection && own) {
      let under = false;
      for (let up = own.parentElement?.closest("section"); up; up = up.parentElement?.closest("section")) {
        if (leftOut.has(up)) under = true;
      }
      if (under) {
        leftOut.add(own);
        continue;
      }
    }
    const group = isSection ? el.closest<HTMLElement>(`[${SUBSECTIONS_ATTR}]`) : null;
    if (group) {
      const n = (listed.get(group) ?? 0) + 1;
      listed.set(group, n);
      if (n > CONTENTS_SUBSECTIONS_MAX) {
        if (own) leftOut.add(own);
        // One entry for the rest, at the first one left out.
        if (n === CONTENTS_SUBSECTIONS_MAX + 1) {
          const more = Number(group.getAttribute(SUBSECTIONS_ATTR)) - CONTENTS_SUBSECTIONS_MAX;
          const parent = group.closest("section")?.querySelector<HTMLElement>(`.${SECTION_HEADING}`) ?? group;
          out.push({ el: parent, at: el, text: `… ${more} more`, level: levelOf(el) });
        }
        continue;
      }
    }
    const text = el.textContent?.trim() ?? "";
    if (text.length > 0) out.push({ el, text, level: levelOf(el) });
  }
  return out;
}

/** A heading's indent: its `h` level, from `h2` (the page's top) to `h4`. */
function levelOf(el: HTMLElement): 2 | 3 | 4 {
  const n = Number(el.tagName.slice(1));
  return n <= 2 ? 2 : n === 3 ? 3 : 4;
}

/** The headings of `root` (the page's body), read again (once a frame at
 *  most) as it changes, and the index of the one on screen: the last whose
 *  top has passed the scroller's. */
function useHeadings(root: HTMLElement | null) {
  const [headings, setHeadings] = useState<Heading[]>([]);
  const [active, setActive] = useState(0);

  useEffect(() => {
    if (!root) {
      setHeadings([]);
      return;
    }
    let frame: number | null = null;
    const read = () => {
      frame = null;
      const next = headingsIn(root);
      setHeadings((prev) => (prev.length === next.length && prev.every((h, i) => h.el === next[i]!.el && h.text === next[i]!.text) ? prev : next));
    };
    read();
    const observer = new MutationObserver(() => {
      if (frame === null) frame = requestAnimationFrame(read);
    });
    observer.observe(root, { childList: true, subtree: true, characterData: true });
    return () => {
      observer.disconnect();
      if (frame !== null) cancelAnimationFrame(frame);
    };
  }, [root]);

  useEffect(() => {
    if (!root || headings.length === 0) return;
    const scroller = scrollParent(root);
    const compute = () => {
      const top = scroller ? scroller.getBoundingClientRect().top : 0;
      let current = 0;
      headings.forEach((h, i) => {
        if ((h.at ?? h.el).getBoundingClientRect().top - top - 8 <= 0) current = i;
      });
      // At the very bottom the last heading is the one in view, even when
      // the page ends before that heading could reach the top.
      const atEnd = scroller
        ? scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 2
        : window.innerHeight + window.scrollY >= document.documentElement.scrollHeight - 2;
      if (atEnd && (scroller !== null || window.scrollY > 0)) current = headings.length - 1;
      setActive(current);
    };
    compute();
    const target: HTMLElement | Window = scroller ?? window;
    target.addEventListener("scroll", compute, { passive: true });
    return () => target.removeEventListener("scroll", compute);
  }, [root, headings]);

  return { headings, active };
}

/** The nav bar's Contents: an icon button (`TableOfContents`, titled "Contents") that opens a menu
 *  of the page's headings, the one in view marked (`aria-current`). Enter or
 *  a click goes to a heading and closes the menu; ↑ ↓ move, Escape (the
 *  topmost layer only) or a press outside closes it. Nothing is drawn when
 *  the body has no headings to list. `root` is the page's body. */
export function ContentsMenu({ root }: { root: HTMLElement | null }) {
  const { headings, active } = useHeadings(root);
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const items = useRef<Array<HTMLButtonElement | null>>([]);

  useEffect(() => {
    if (!open) return;
    items.current[active]?.focus();
    const down = (e: PointerEvent) => {
      if (!box.current?.contains(e.target as Node)) setOpen(false);
    };
    const key = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") {
        setOpen(false);
        button.current?.focus();
      }
    };
    window.addEventListener("pointerdown", down);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("pointerdown", down);
      window.removeEventListener("keydown", key);
    };
    // Opening focuses the section in view once; scrolling must not steal focus.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  if (headings.length === 0) return null;
  const move = (e: KeyboardEvent, i: number) => {
    if (e.key === "Tab") {
      // Tabbing out of a menu closes it; focus goes back to its button.
      e.preventDefault();
      setOpen(false);
      button.current?.focus();
      return;
    }
    const to = e.key === "ArrowDown" ? Math.min(headings.length - 1, i + 1) : e.key === "ArrowUp" ? Math.max(0, i - 1) : null;
    if (to === null) return;
    e.preventDefault();
    items.current[to]?.focus();
  };
  return (
    <div ref={box} style={{ position: "relative", display: "inline-flex" }}>
      <button
        ref={button}
        type="button"
        data-testid="page-nav-contents"
        aria-haspopup="menu"
        aria-expanded={open}
        title="Contents"
        aria-label="Contents"
        onClick={() => setOpen((v) => !v)}
        style={navStyle}
      >
        <TableOfContents size={18} aria-hidden />
      </button>
      {open ? (
        <div
          role="menu"
          aria-label="Contents"
          data-oxplow-menu=""
          data-testid="page-nav-contents-menu"
          style={menuStyle}
        >
          {headings.map((h, i) => (
            <button
              key={i}
              ref={(el) => {
                items.current[i] = el;
              }}
              type="button"
              role="menuitem"
              className="ox-contents-item"
              data-level={h.level}
              data-active={i === active ? "true" : undefined}
              aria-current={i === active ? "location" : undefined}
              title={h.text}
              // The kit's rail indent is for the rail; in the menu the rows start at its edge.
              style={{ marginLeft: 0, padding: `4px 10px 4px ${10 + (h.level - 2) * 12}px`, flexShrink: 0 }}
              onKeyDown={(e) => move(e, i)}
              onClick={() => {
                setOpen(false);
                button.current?.focus({ preventScroll: true });
                h.el.scrollIntoView({ block: "start", behavior: "smooth" });
              }}
            >
              {h.text}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}

const navStyle: React.CSSProperties = {
  border: "1px solid var(--border-subtle)",
  background: "transparent",
  color: "var(--text-primary)",
  padding: "4px 8px",
  borderRadius: 4,
  cursor: "pointer",
  fontSize: "var(--text-sm)",
  height: "var(--control-height)",
  boxSizing: "border-box",
  minWidth: "var(--control-height)",
  display: "inline-flex",
  alignItems: "center",
  justifyContent: "center",
  lineHeight: 1,
};

const menuStyle: React.CSSProperties = {
  position: "absolute",
  top: "calc(100% + 4px)",
  left: 0,
  zIndex: 20,
  minWidth: 220,
  maxWidth: 360,
  maxHeight: "60vh",
  overflowY: "auto",
  display: "flex",
  flexDirection: "column",
  padding: 4,
  background: "var(--surface-chrome)",
  border: "1px solid var(--border-subtle)",
  borderRadius: 6,
  boxShadow: "var(--shadow-pop)",
};
