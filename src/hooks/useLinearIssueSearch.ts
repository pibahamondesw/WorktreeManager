import { useEffect, useState } from "react";
import { useLinear } from "../contexts/useLinear";
import { matchIssues } from "../services/linear";
import { LinearIssue } from "../types";
import { useDebounce } from "./useDebounce";

const SEARCH_DELAY_MS = 300;

export type IssueSearchState = "loading" | "failed" | "done";

/** Linear issues for a query: the suggested ones load once searching starts, a query also searches Linear. */
export function useLinearIssueSearch(query: string | null) {
  const linear = useLinear();
  const searching = query !== null;
  const term = query?.trim() ?? "";
  const debouncedTerm = useDebounce(term, SEARCH_DELAY_MS);
  const [suggested, setSuggested] = useState<LinearIssue[] | null>(null);
  const [suggestionsFailed, setSuggestionsFailed] = useState(false);
  const [found, setFound] = useState<{ term: string; issues: LinearIssue[] | null }>({
    term: "",
    issues: [],
  });

  useEffect(() => {
    if (!linear || !searching || suggested) return;
    let stale = false;
    setSuggestionsFailed(false);
    linear
      .fetchSuggestedIssues()
      .then((issues) => !stale && setSuggested(issues))
      .catch(() => !stale && setSuggestionsFailed(true));
    return () => {
      stale = true;
    };
  }, [linear, searching, suggested]);

  useEffect(() => {
    if (!linear || !debouncedTerm) return;
    let stale = false;
    linear
      .fetchSuggestedIssues(debouncedTerm)
      .then((issues) => !stale && setFound({ term: debouncedTerm, issues }))
      .catch(() => !stale && setFound({ term: debouncedTerm, issues: null }));
    return () => {
      stale = true;
    };
  }, [linear, debouncedTerm]);

  const foundForTerm = found.term === term ? found.issues : [];
  const issues = matchIssues(suggested ?? [], foundForTerm ?? [], term);
  const failed = foundForTerm === null || (!suggested && suggestionsFailed);
  const loading = (!suggested && !suggestionsFailed) || (term !== "" && found.term !== term);
  const state: IssueSearchState = failed ? "failed" : loading ? "loading" : "done";
  return { issues, state };
}
