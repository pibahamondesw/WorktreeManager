export type PullRequestDisplayState = "open" | "draft" | "merged" | "closed" | "conflicts";

export const PULL_REQUEST_STATE_COLORS: Record<PullRequestDisplayState, string> = {
  open: "text-success",
  draft: "text-text-muted",
  merged: "text-merged",
  closed: "text-danger",
  conflicts: "text-warning",
};
