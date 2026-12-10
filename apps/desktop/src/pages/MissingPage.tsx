/// A route no enabled extension has a page file for: said in its place,
/// never an error.
import { useEffect, useState } from "react";
import { EmptyState } from "../components/Prompts/EmptyState.js";
import { reloadExtensions } from "../extensionsStore.js";
import { LoadingScreen } from "../kit/Loading.js";
import { Page } from "../tabs/Page.js";
import type { PagePayload } from "../tabs/pageRefs.js";

/** Says so only once the extensions were read again: a page just made (Save
 *  as Page, a new dashboard) opens as its command answers, before the window
 *  has heard of it. With that answer its tab draws the page instead. */
export function MissingPage({ page }: { page: PagePayload }) {
  const name = page.namespace ? `${page.namespace}/${page.page}` : page.page;
  const [checked, setChecked] = useState(false);
  useEffect(() => {
    let live = true;
    void reloadExtensions().then(() => {
      if (live) setChecked(true);
    });
    return () => {
      live = false;
    };
  }, []);
  if (!checked) return <LoadingScreen />;
  return (
    <Page testId="page-missing" title={name}>
      <div style={{ padding: 16 }}>
        <EmptyState title="No such page" text={`No enabled extension declares the page \`${name}\`.`} />
      </div>
    </Page>
  );
}
