/** Whether a layer that takes Escape before the page does is open: a menu,
 *  a dialog or a popover that is on screen. A chart's `role="listbox"` is
 *  not one (every live chart has it), and a layer inside a tab that is
 *  hidden (`display: none`, the tabs stay mounted) does not count. */
export function hasOpenLayer(doc: Document = document): boolean {
  return [...doc.querySelectorAll('[data-oxplow-menu], [role="dialog"], .ox-popover')].some(onScreen);
}

function onScreen(el: Element): boolean {
  for (let at: Element | null = el; at; at = at.parentElement) {
    if (at instanceof HTMLElement && (at.hidden || getComputedStyle(at).display === "none")) return false;
  }
  return true;
}
