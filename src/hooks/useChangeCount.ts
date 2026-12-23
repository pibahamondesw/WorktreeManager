import { useState } from "react";

/** How many times `value` changed since mount, to play something once per change and not on load. */
export function useChangeCount(value: unknown) {
  const [seen, setSeen] = useState({ value, changes: 0 });
  if (Object.is(seen.value, value)) return seen.changes;
  const next = { value, changes: seen.changes + 1 };
  setSeen(next);
  return next.changes;
}
