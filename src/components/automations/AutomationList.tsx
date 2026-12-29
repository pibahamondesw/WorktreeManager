import { KeyboardEvent, ReactNode, useState } from "react";
import {
  AUTOMATION_STATUS_LABELS,
  AutomationSummary,
  automationStatus,
} from "../../services/automations";
import { AutomationStatusDot } from "./AutomationStatusDot";
import { useUnsavedSteps } from "./unsavedSteps";
import { CollapsibleSectionHeader } from "../ui/CollapsibleSectionHeader";

/** The Inbox tab, listed before the automations. */
interface InboxTab {
  unread: number;
  selected: boolean;
  onSelect: () => void;
}

interface AutomationListProps {
  automations: AutomationSummary[];
  selectedName: string | null;
  onSelect: (name: string) => void;
  inbox?: InboxTab;
}

interface ListTab {
  id: string;
  selected: boolean;
  select: () => void;
  label: string;
  detail: string;
  title?: string;
  dot: ReactNode;
}

const automationItemId = (name: string) => `automation-item-${name}`;
const INBOX_ITEM_ID = "automation-inbox-tab";
const ARCHIVED_LIST_ID = "automation-archived-list";

function statusDetail(summary: AutomationSummary): string {
  const status = automationStatus(summary);
  const errors = summary.entry.errors.length;
  if (status === "invalid") return `Invalid · ${errors} error${errors === 1 ? "" : "s"}`;
  return AUTOMATION_STATUS_LABELS[status];
}

function inboxListTab({ unread, selected, onSelect }: InboxTab): ListTab {
  return {
    id: INBOX_ITEM_ID,
    selected,
    select: onSelect,
    label: "Inbox",
    detail: unread > 0 ? `${unread} unread` : "All caught up",
    dot: (
      <span
        aria-hidden="true"
        className={`w-1.5 h-1.5 rounded-full flex-shrink-0 ${unread > 0 ? "bg-accent" : "bg-text-muted/40"}`}
      />
    ),
  };
}

/** Archived automations are listed apart, under a section collapsed unless one is selected. */
export function AutomationList({
  automations,
  selectedName,
  onSelect,
  inbox,
}: AutomationListProps) {
  const [showArchived, setShowArchived] = useState(false);
  const automationTab = (summary: AutomationSummary): ListTab => ({
    id: automationItemId(summary.entry.name),
    selected: !inbox?.selected && summary.entry.name === selectedName,
    select: () => onSelect(summary.entry.name),
    label: summary.entry.name,
    detail: statusDetail(summary),
    title: summary.entry.definition?.description ?? undefined,
    dot: <AutomationStatusDot status={automationStatus(summary)} />,
  });
  const listed = automations.filter((summary) => !summary.entry.archived).map(automationTab);
  const archived = automations.filter((summary) => summary.entry.archived).map(automationTab);
  const archivedSelected = archived.some((tab) => tab.selected);
  const archivedExpanded = showArchived || archivedSelected;

  return (
    <>
      <ListTabs label="Automations" tabs={[...(inbox ? [inboxListTab(inbox)] : []), ...listed]} />
      {archived.length > 0 && (
        <div className="pt-2">
          <CollapsibleSectionHeader
            expanded={archivedExpanded}
            onToggle={() => setShowArchived(!showArchived)}
            controls={ARCHIVED_LIST_ID}
            disabled={archivedSelected}
          >
            Archived automations ({archived.length})
          </CollapsibleSectionHeader>
          {archivedExpanded && (
            <div id={ARCHIVED_LIST_ID}>
              <ListTabs label="Archived automations" tabs={archived} />
            </div>
          )}
        </div>
      )}
    </>
  );
}

/** Without a selected tab, the first one takes the focus from Tab. */
function ListTabs({ label, tabs }: { label: string; tabs: ListTab[] }) {
  const anySelected = tabs.some((tab) => tab.selected);
  const { leave } = useUnsavedSteps();
  const choose = (tab: ListTab) => {
    if (tab.selected) return;
    leave(() => {
      tab.select();
      document.getElementById(tab.id)?.focus();
    });
  };
  const selectWithKeys = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    let next: number;
    if (event.key === "ArrowDown") next = (index + 1) % tabs.length;
    else if (event.key === "ArrowUp") next = (index + tabs.length - 1) % tabs.length;
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = tabs.length - 1;
    else return;
    event.preventDefault();
    choose(tabs[next]);
  };

  return (
    <div role="tablist" aria-label={label} aria-orientation="vertical" className="space-y-1">
      {tabs.map((tab, index) => (
        <button
          key={tab.id}
          id={tab.id}
          type="button"
          role="tab"
          aria-selected={tab.selected}
          aria-controls="automation-panel"
          tabIndex={tab.selected || (!anySelected && index === 0) ? 0 : -1}
          onClick={() => choose(tab)}
          onKeyDown={(event) => selectWithKeys(event, index)}
          title={tab.title}
          className={`w-full flex items-center gap-2 px-3 py-2 rounded-lg text-left transition-colors cursor-pointer ${
            tab.selected
              ? "bg-bg-active text-text-primary"
              : "text-text-secondary hover:bg-bg-hover hover:text-text-primary"
          }`}
        >
          {tab.dot}
          <span className="flex flex-col min-w-0">
            <span className="text-xs truncate">{tab.label}</span>
            <span className="text-[0.625rem] text-text-muted truncate">{tab.detail}</span>
          </span>
        </button>
      ))}
    </div>
  );
}
