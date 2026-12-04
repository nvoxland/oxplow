/**
 * A thread dragged in the Navigator, as the move it makes: the thread it
 * lands before (`oxplow.thread.move`'s `before`; `null` is last), from the
 * row it was dropped on and that row's half.
 */

/** The move a drop of `dragged` on `target`'s `side` makes in `ids` (the
 *  stream's open threads, in their order), or `null` when it lands where it
 *  already is. */
export function threadMoveFor(
  ids: readonly string[],
  dragged: string,
  target: string,
  side: "before" | "after",
): { before: string | null } | null {
  const from = ids.indexOf(dragged);
  if (from < 0 || target === dragged || !ids.includes(target)) return null;
  const rest = ids.filter((id) => id !== dragged);
  const before = side === "before" ? target : (rest[rest.indexOf(target) + 1] ?? null);
  const now = ids[from + 1] ?? null;
  return before === now ? null : { before };
}

/** `threads` with `id` moved before `before` (last for `null`): the order
 *  the move gives, shown before the backend answers. */
export function applyThreadMove<T extends { id: string }>(
  threads: readonly T[],
  id: string,
  before: string | null,
): readonly T[] {
  const moved = threads.find((t) => t.id === id);
  if (!moved) return threads;
  const rest = threads.filter((t) => t.id !== id);
  const at = before === null ? rest.length : rest.findIndex((t) => t.id === before);
  return [...rest.slice(0, at < 0 ? rest.length : at), moved, ...rest.slice(at < 0 ? rest.length : at)];
}
