import { ChatItem } from "../../services/chat";

const OWNER_KINDS = new Set<ChatItem["kind"]>(["user", "handoff", "shell"]);
const ASIDE_KINDS = new Set<ChatItem["kind"]>(["notice", "error"]);

const isOwnerAction = (item: ChatItem) => OWNER_KINDS.has(item.kind) && item.status !== "queued";
const isAgentStep = (item: ChatItem) =>
  !OWNER_KINDS.has(item.kind) && !ASIDE_KINDS.has(item.kind) && item.kind !== "turnSummary";

const sum = (a?: number, b?: number) =>
  a === undefined && b === undefined ? undefined : (a ?? 0) + (b ?? 0);

const addSummaries = (earlier: ChatItem, later: ChatItem): ChatItem => ({
  ...later,
  durationMs: sum(earlier.durationMs, later.durationMs),
  costUsd: sum(earlier.costUsd, later.costUsd),
});

/**
 * An agent can go on by itself after a turn ends, such as when a background command finishes.
 * Joins the summaries of those turns into one after the last step, held back while it works.
 */
export function joinTurnSummaries(items: ChatItem[], turnRunning: boolean): ChatItem[] {
  const joined: ChatItem[] = [];
  let shown: ChatItem | null = null;
  let heldBack: ChatItem | null = null;
  const hideShown = () => {
    if (!shown) return;
    joined.splice(joined.lastIndexOf(shown), 1);
    heldBack = shown;
    shown = null;
  };
  for (const item of items) {
    if (isOwnerAction(item)) {
      if (heldBack) joined.push(heldBack);
      heldBack = null;
      shown = null;
      joined.push(item);
    } else if (item.kind === "turnSummary") {
      hideShown();
      shown = heldBack ? addSummaries(heldBack, item) : item;
      heldBack = null;
      joined.push(shown);
    } else {
      if (isAgentStep(item)) hideShown();
      joined.push(item);
    }
  }
  if (heldBack && !turnRunning) joined.push(heldBack);
  return joined;
}
