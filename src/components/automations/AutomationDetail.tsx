import { KeyboardEvent, useRef, useState } from "react";
import { useSlidingIndicator } from "../../hooks/useSlidingIndicator";
import {
  AUTOMATION_STATUS_LABELS,
  AutomationSummary,
  automationStatus,
  provenance,
  toggleSummary,
  triggerSummary,
} from "../../services/automations";
import { EditorApp } from "../../types";
import { AutomationStatusDot } from "./AutomationStatusDot";
import { AutomationRuns } from "./AutomationRuns";
import { AutomationDefinition } from "./AutomationDefinition";
import { AutomationPipeline } from "./AutomationPipeline";
import { AutomationActions } from "./AutomationActions";
import { AutomationItems } from "./AutomationItems";
import { AutomationDecisions } from "./AutomationDecisions";
import { AutomationVariables } from "./AutomationVariables";
import { CampaignRetirementNotice } from "./CampaignRetirementNotice";
import { useUnsavedSteps } from "./unsavedSteps";
import { isCampaign } from "../../services/automationBoard";

type Tab = "items" | "runs" | "pipeline" | "variables" | "decisions" | "definition";
const ITEMS_TAB: { id: Tab; label: string } = { id: "items", label: "Items" };
const VARIABLES_TAB: { id: Tab; label: string } = { id: "variables", label: "Variables" };
const RUN_TABS: { id: Tab; label: string }[] = [
  { id: "runs", label: "Runs" },
  { id: "pipeline", label: "Pipeline" },
];
const DEFINITION_TABS: { id: Tab; label: string }[] = [
  { id: "decisions", label: "Decisions" },
  { id: "definition", label: "Definition" },
];

interface AutomationDetailProps {
  summary: AutomationSummary;
  editorApp: EditorApp;
  onChanged: () => void;
  /** Shows this run in the Pipeline tab first. */
  runId?: string | null;
}

export function AutomationDetail({
  summary,
  editorApp,
  onChanged,
  runId = null,
}: AutomationDetailProps) {
  const campaign = isCampaign(summary.entry.definition);
  const declaresVariables = Object.keys(summary.entry.definition?.variables ?? {}).length > 0;
  const tabs = [
    ...(campaign ? [ITEMS_TAB] : []),
    ...RUN_TABS,
    ...(declaresVariables ? [VARIABLES_TAB] : []),
    ...DEFINITION_TABS,
  ];
  const [selectedTab, setTab] = useState<Tab>(initialTab(summary, runId));
  const tab = shownTab(selectedTab, campaign, declaresVariables);
  const tabsRef = useRef<HTMLDivElement>(null);
  useSlidingIndicator(tabsRef, tab);
  const [revision, setRevision] = useState(0);
  const { leave } = useUnsavedSteps();
  const [previewsMigration, setPreviewsMigration] = useState(false);
  const selectTab = (next: Tab, previewMigration = false) => {
    if (next === tab) return;
    leave(() => {
      setPreviewsMigration(previewMigration);
      setTab(next);
      tabsRef.current?.querySelector<HTMLElement>(`#automation-tab-${next}`)?.focus();
    });
  };
  const { entry } = summary;
  const status = automationStatus(summary);
  const changed = () => {
    setRevision((current) => current + 1);
    onChanged();
  };

  const switchTabWithArrows = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    const step = event.key === "ArrowRight" ? 1 : -1;
    const index = tabs.findIndex((t) => t.id === tab);
    const next = tabs[(index + step + tabs.length) % tabs.length].id;
    selectTab(next);
  };

  return (
    <div className="flex flex-col h-full min-h-0">
      <div className="flex items-center gap-3 px-6 pt-5 pb-3 flex-shrink-0">
        <AutomationStatusDot status={status} />
        <h3 className="text-sm font-semibold text-text-primary truncate select-text">
          {entry.name}
        </h3>
        <span className="text-xs text-text-muted">{AUTOMATION_STATUS_LABELS[status]}</span>
        <div className="ml-auto">
          <AutomationActions summary={summary} onChanged={changed} />
        </div>
      </div>

      <AutomationFacts summary={summary} />

      {campaign && !entry.archived && tab !== "definition" && (
        <CampaignRetirementNotice onMigrate={() => selectTab("definition", true)} />
      )}

      <div
        ref={tabsRef}
        role="tablist"
        aria-label="Automation"
        className="flex gap-1 px-4 border-b border-border flex-shrink-0"
      >
        {tabs.map(({ id, label }) => (
          <button
            key={id}
            id={`automation-tab-${id}`}
            type="button"
            role="tab"
            aria-selected={tab === id}
            aria-controls="automation-tab-panel"
            tabIndex={tab === id ? 0 : -1}
            onClick={() => selectTab(id)}
            onKeyDown={switchTabWithArrows}
            className={`relative px-3 py-2 text-xs font-medium cursor-pointer transition-colors focus-visible:-outline-offset-2 ${
              tab === id ? "text-text-primary" : "text-text-muted hover:text-text-primary"
            }`}
          >
            {label}
            {tab === id && (
              <span
                data-active-indicator
                aria-hidden="true"
                className="absolute inset-x-0 -bottom-px h-0.5 bg-accent"
              />
            )}
          </button>
        ))}
      </div>

      <div
        id="automation-tab-panel"
        role="tabpanel"
        aria-labelledby={`automation-tab-${tab}`}
        className="flex-1 min-h-0 overflow-y-auto p-6"
      >
        {tab === "items" && campaign && entry.definition && (
          <AutomationItems summary={summary} steps={entry.definition.steps} onChanged={changed} />
        )}
        {tab === "runs" && <AutomationRuns key={`${entry.name}:${revision}`} name={entry.name} />}
        {tab === "pipeline" &&
          (entry.definition ? (
            <AutomationPipeline
              name={entry.name}
              revision={revision}
              initialRunId={runId}
              steps={entry.definition.steps}
              repos={entry.definition.target?.repos}
              costLimit={entry.definition.budgets?.costUsd}
              onChanged={changed}
            />
          ) : (
            <p className="text-sm text-text-muted">Unavailable until the definition is valid</p>
          ))}
        {tab === "variables" && <AutomationVariables summary={summary} onChanged={changed} />}
        {tab === "decisions" && <AutomationDecisions summary={summary} onChanged={changed} />}
        {tab === "definition" && (
          <AutomationDefinition
            entry={entry}
            editorApp={editorApp}
            onChanged={changed}
            previewsMigration={previewsMigration}
          />
        )}
      </div>
    </div>
  );
}

/** The selected tab, or one the definition still has when it changed. */
function shownTab(selected: Tab, campaign: boolean, declaresVariables: boolean): Tab {
  if (selected === "variables" && !declaresVariables) return "definition";
  if (selected === "items" && !campaign) return "runs";
  return selected;
}

function initialTab({ entry }: AutomationSummary, runId: string | null): Tab {
  if (runId) return entry.definition ? "pipeline" : "runs";
  if (entry.errors.length > 0) return "definition";
  return isCampaign(entry.definition) ? "items" : "runs";
}

function AutomationFacts({ summary }: { summary: AutomationSummary }) {
  const { entry, state, stateError } = summary;
  const lastToggle = toggleSummary(state);
  const nextRun = state?.enabled && state.next_run_at ? new Date(state.next_run_at) : null;
  return (
    <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 px-6 pb-3 text-xs border-b border-border flex-shrink-0 select-text">
      {entry.definition?.description && (
        <>
          <dt className="text-text-muted">Description</dt>
          <dd className="text-text-secondary">{entry.definition.description}</dd>
        </>
      )}
      <dt className="text-text-muted">Trigger</dt>
      <dd className="text-text-secondary font-mono">
        {entry.definition
          ? triggerSummary(entry.definition)
          : "Unknown until the definition is valid"}
      </dd>
      <dt className="text-text-muted">Next run</dt>
      <dd className="text-text-secondary">
        {nextRun ? nextRun.toLocaleString() : "Not scheduled"}
      </dd>
      {entry.archived && (
        <>
          <dt className="text-text-muted">Archived</dt>
          <dd className="text-text-secondary">{provenance(entry.archived)}</dd>
        </>
      )}
      {lastToggle && (
        <>
          <dt className="text-text-muted">Last change</dt>
          <dd className="text-text-secondary">{lastToggle}</dd>
        </>
      )}
      {stateError && (
        <>
          <dt className="text-text-muted">State</dt>
          <dd className="text-danger break-words">{stateError}</dd>
        </>
      )}
    </dl>
  );
}
