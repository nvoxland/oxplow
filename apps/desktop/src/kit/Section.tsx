import { CircleHelp, Maximize2, Minimize2 } from "lucide-react";

import { DisclosureGlyph } from "./Disclosure.js";
import { createContext, useContext, type CSSProperties, type ReactNode } from "react";

import { useCoarsePointer } from "../coarsePointer.js";
import { useSectionCollapse } from "../components/CollapsibleSections.js";
import { iconFor } from "../icons.js";
import type { TabRef } from "../tabs/tabState.js";
import { ActionButtons } from "./ActionButtons.js";
import { OpenPageLink } from "./OpenPageLink.js";
import type { PageAction } from "./actions.js";

/** The heading level of the section a part of the page is in: a section
 *  draws its heading one level below (`h2` at the top of a page, `h3` in
 *  a section, to `h6`), so a nested section nests in the outline. */
const SectionLevelContext = createContext(1);

/** The heading level a section drawn here gets. */
export function useSectionLevel(): 2 | 3 | 4 | 5 | 6 {
  return Math.min(useContext(SectionLevelContext) + 1, 6) as 2 | 3 | 4 | 5 | 6;
}

export interface SectionProps {
  /** The section's stable id: what an extension's mount names to go
   *  beside it (`at: { after: <id> }`). */
  id?: string;
  title: ReactNode;
  /** The page the thing this section is about has: an arrow after the
   *  heading's text opens it (`OpenPageLink`). The heading is never the
   *  link. `name` is the heading's text, for the arrow's "Open <name>". */
  opens?: { to: TabRef | string; name: string; onNavigate?: (ref: TabRef, opts?: { newTab?: boolean }) => void };
  /** The heading isn't drawn: it stays in the page, visually hidden, for
   *  Contents and screen readers. */
  hideTitle?: boolean;
  /** It stands apart in a panel, over the rest of the page. */
  callout?: boolean;
  /** An icon's name (`icons.ts`), drawn before the heading's text. */
  icon?: string | null;
  description?: ReactNode;
  /** What the section holds, in a sentence: a ⓘ after the heading's text
   *  says it on hover (and to screen readers); the page stays quiet. */
  help?: string;
  actions?: readonly PageAction[];
  /** The extension it comes from, when it isn't the page's own: said by
   *  the heading, so added content is never mistaken for the page's. */
  source?: string;
  testId?: string;
  /** The heading toggles the body open and closed, remembered per page
   *  through the page's `CollapsibleSections` provider (and its Expand all /
   *  Collapse all). Needs an `id`; outside a provider the section is plain. */
  collapsible?: boolean;
  /** A collapsible section starts closed (until the person opens it). */
  defaultCollapsed?: boolean;
  /** It takes the height left in its page (a document's last section when
   *  the document fills): a flex column its body stretches in. */
  fill?: boolean;
  /** It stays when nothing is under its heading (a subsection of a
   *  `sections` viz: a thing with only a name still has its section). */
  keepEmpty?: boolean;
  /** The section can fill the tab: an icon button at the end of the
   *  heading row ("Expand <name>", "Back to the page" while `expanded`).
   *  The page decides what the section does (`PageTree`); this is the button. */
  expand?: { name: string; expanded: boolean; onToggle(): void };
  /** The body shows whatever the section's fold says: an expanded section
   *  (or what holds one) is never folded shut. */
  forceOpen?: boolean;
  children?: ReactNode;
}

/** A part of a page: a heading over a rule, its body under it. No box —
 *  pages read as documents. */
export function Section({
  id,
  title,
  opens,
  hideTitle = false,
  callout = false,
  icon = null,
  description,
  help,
  actions,
  source,
  testId,
  collapsible = false,
  defaultCollapsed = false,
  fill = false,
  keepEmpty = false,
  expand,
  forceOpen = false,
  children,
}: SectionProps) {
  const level = useSectionLevel();
  // A finger has no hover: the help is text under the heading, not a title.
  const coarse = useCoarsePointer();
  const Heading = `h${level}` as "h2";
  const collapse = useSectionCollapse(id, collapsible, defaultCollapsed);
  const open = forceOpen || (collapse ? collapse.expanded : true);
  const Icon = iconFor(icon);
  // A finger cannot hover the ? for its help: the help is a line of the
  // body instead (shown while the body is, with the section's description).
  const touchHelp =
    help && coarse ? (
      <p data-testid="section-help-text" className="ox-section-desc">
        {help}
      </p>
    ) : null;
  return (
    <SectionLevelContext.Provider value={level}>
      <section
        className="ox-section"
        data-section={id}
        data-level={level}
        data-keep={keepEmpty ? "true" : undefined}
        data-title-hidden={hideTitle ? "true" : undefined}
        data-callout={callout ? "true" : undefined}
        // Folded shut: its heading alone is all it shows, not an empty section.
        data-collapsed={open ? undefined : "true"}
        data-testid={testId ?? (collapse ? `${collapse.prefix}-group-${id}` : undefined)}
        style={fill ? (hideTitle ? hiddenFillStyle : fillStyle) : undefined}
      >
        <div className={hideTitle && !actions && !source ? "ox-section-head ox-sr-only" : "ox-section-head"}>
          <Heading className={hideTitle ? "ox-section-title ox-sr-only" : "ox-section-title"}>
            {Icon ? <Icon size={14} aria-hidden className="ox-section-icon" /> : null}
            {collapse ? (
              // The toggle sits INSIDE the heading: it stays a heading for the
              // outline, and a real button gets the keyboard for free.
              <button
                type="button"
                className="ox-section-toggle"
                data-testid={`${collapse.prefix}-section-toggle-${id}`}
                aria-expanded={open}
                onClick={collapse.toggle}
              >
                <span aria-hidden className="ox-section-chevron">
                  <DisclosureGlyph open={open} />
                </span>
                <span>{title}</span>
              </button>
            ) : (
              title
            )}
            {opens ? <OpenPageLink to={opens.to} name={opens.name} onNavigate={opens.onNavigate} /> : null}
            {help && !coarse ? (
              <span data-testid="section-help" className="ox-section-help" role="img" aria-label={help} title={help}>
                <CircleHelp size={14} aria-hidden />
              </span>
            ) : null}
          </Heading>
          {source ? (
            <span className="ox-badge" data-source={source} title={`Added by the ${source} extension`}>
              {source}
            </span>
          ) : null}
          {actions ? <ActionButtons actions={actions} /> : null}
          {expand ? <ExpandButton {...expand} /> : null}
        </div>
        {open ? (
          collapse ? (
            <div data-testid={`${collapse.prefix}-section-body-${id}`} style={fill ? fillStyle : undefined}>
              {touchHelp}
              {description ? <p className="ox-section-desc">{description}</p> : null}
              {children}
            </div>
          ) : (
            <>
              {touchHelp}
              {description ? <p className="ox-section-desc">{description}</p> : null}
              {children}
            </>
          )
        ) : null}
      </section>
    </SectionLevelContext.Provider>
  );
}

/** The section's Expand control: the same button expands and returns. */
function ExpandButton({ name, expanded, onToggle }: NonNullable<SectionProps["expand"]>) {
  const label = expanded ? "Back to the page" : `Expand ${name}`;
  const Icon = expanded ? Minimize2 : Maximize2;
  return (
    <button type="button" className="ox-section-expand" data-testid="section-expand" title={label} aria-label={label} aria-pressed={expanded} onClick={onToggle}>
      <Icon size={14} aria-hidden />
    </button>
  );
}

const fillStyle: CSSProperties = { display: "flex", flexDirection: "column", flex: 1, minHeight: 0 };
/** A filling section with no heading draws as the filling body alone. */
const hiddenFillStyle: CSSProperties = { ...fillStyle, marginTop: 0 };
