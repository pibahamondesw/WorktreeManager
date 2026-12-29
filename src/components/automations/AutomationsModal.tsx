import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ApprovalAnswer,
  AutomationSummary,
  retryItem,
  signalAutomationStep,
} from "../../services/automations";
import { EditorApp, Task } from "../../types";
import { Modal } from "../ui/Modal";
import { AutomationList } from "./AutomationList";
import { AutomationDetail } from "./AutomationDetail";
import { AutomationInbox } from "./AutomationInbox";
import { OpenConversation, OpenConversationContext } from "./openConversation";
import { AutomationTasksContext } from "./automationTasks";
import { DiscardStepsConfirmation } from "./DiscardStepsConfirmation";
import { UnsavedStepsContext } from "./unsavedSteps";
import { InboxItem } from "../../services/automationInbox";
import { useSlackEventsOff } from "../../hooks/useSlackEventsOff";

const NO_TASKS: Task[] = [];

interface InboxProps {
  items: InboxItem[];
  unread: number;
  setRead: (keys: string[], read: boolean) => void;
  setArchived: (keys: string[], archived: boolean) => void;
  /** The entry to focus when the Inbox shows, such as a clicked notification's. */
  focusKey?: string | null;
}

interface AutomationsModalProps {
  open: boolean;
  onClose: () => void;
  automations: AutomationSummary[];
  error: string | null;
  /** Reloads the automations after an action changed one. */
  onChanged: () => void;
  /** Falls back to the first automation when unset or no longer listed. */
  selectedName: string | null;
  onSelect: (name: string) => void;
  editorApp: EditorApp;
  inbox: InboxProps;
  /** The Inbox replaces the selected automation's detail. */
  inboxSelected: boolean;
  onSelectInbox: () => void;
  onOpenConversation: OpenConversation;
  /** Campaign items show their task's branch and issue. */
  tasks?: Task[];
}

export function AutomationsModal({
  open,
  onClose,
  automations,
  error,
  onChanged,
  selectedName,
  onSelect,
  editorApp,
  inbox,
  inboxSelected,
  onSelectInbox,
  onOpenConversation,
  tasks = NO_TASKS,
}: AutomationsModalProps) {
  const selected =
    automations.find((summary) => summary.entry.name === selectedName) ??
    automations.find((summary) => !summary.entry.archived) ??
    automations[0];
  const contentRef = useRef<HTMLDivElement>(null);
  const taskIds = useMemo(() => new Set(tasks.map((task) => task.id)), [tasks]);
  const slackEventsOff = useSlackEventsOff();
  const [inboxRunId, setInboxRunId] = useState<string | null>(null);

  const [stepsUnsaved, setStepsUnsaved] = useState(false);
  const [pendingLeave, setPendingLeave] = useState<(() => void) | null>(null);
  const report = useCallback((unsaved: boolean) => {
    setStepsUnsaved(unsaved);
    if (!unsaved) setPendingLeave(null);
  }, []);
  const leave = useCallback(
    (action: () => void) => (stepsUnsaved ? setPendingLeave(() => action) : action()),
    [stepsUnsaved]
  );
  const unsavedSteps = useMemo(() => ({ report, leave }), [report, leave]);

  const select = (name: string) => {
    setInboxRunId(null);
    onSelect(name);
  };
  const openRun = (item: InboxItem) => {
    onSelect(item.automation);
    setInboxRunId(item.runId);
  };

  useEffect(() => {
    if (!open) return;
    const previous = document.activeElement;
    contentRef.current?.querySelector<HTMLElement>('[aria-selected="true"]')?.focus();
    return () => {
      setInboxRunId(null);
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
    };
  }, [open]);

  return (
    <Modal
      open={open}
      onClose={() => (pendingLeave ? setPendingLeave(null) : leave(onClose))}
      title="Automations"
      size="settings"
      trapFocus
    >
      {open && (
        <OpenConversationContext.Provider value={onOpenConversation}>
          <UnsavedStepsContext.Provider value={unsavedSteps}>
            <div className="flex flex-col h-full min-h-0">
              <div ref={contentRef} className="flex flex-1 min-h-0">
                <div className="w-52 shrink-0 border-r border-border p-3 overflow-y-auto bg-bg-tertiary/30">
                  {error && (
                    <p className="px-1 pb-2 text-xs text-danger break-words select-text">{error}</p>
                  )}
                  <AutomationList
                    automations={automations}
                    selectedName={selected?.entry.name ?? null}
                    onSelect={select}
                    inbox={{
                      unread: inbox.unread,
                      selected: inboxSelected,
                      onSelect: onSelectInbox,
                    }}
                  />
                  {automations.length === 0 && !error && (
                    <p className="px-3 pt-2 text-xs text-text-muted">No automations yet</p>
                  )}
                </div>
                <div
                  id="automation-panel"
                  role="tabpanel"
                  aria-label={inboxSelected ? "Inbox" : selected?.entry.name}
                  className="flex-1 min-w-0 min-h-0"
                >
                  {inboxSelected ? (
                    <AutomationInbox
                      items={inbox.items}
                      onOpen={(item) => !!item.target && onOpenConversation(item.target)}
                      onOpenRun={openRun}
                      onSetRead={inbox.setRead}
                      onSetArchived={inbox.setArchived}
                      onAnswer={(item, answer) => answerApproval(item, answer).then(onChanged)}
                      onContinue={(item) => continuePastCostLimit(item).then(onChanged)}
                      taskIds={taskIds}
                      focusKey={inbox.focusKey}
                      slackEventsOff={slackEventsOff}
                    />
                  ) : (
                    selected && (
                      <AutomationTasksContext.Provider value={tasks}>
                        <AutomationDetail
                          key={selected.entry.name}
                          summary={selected}
                          runId={inboxRunId}
                          editorApp={editorApp}
                          onChanged={onChanged}
                        />
                      </AutomationTasksContext.Provider>
                    )
                  )}
                </div>
              </div>
              {pendingLeave && (
                <DiscardStepsConfirmation
                  onKeepEditing={() => setPendingLeave(null)}
                  onDiscard={pendingLeave}
                />
              )}
            </div>
          </UnsavedStepsContext.Provider>
        </OpenConversationContext.Provider>
      )}
    </Modal>
  );
}

function continuePastCostLimit({ automation, runId, costLimit }: InboxItem) {
  return retryItem({ name: automation, runId, item: costLimit?.item ?? "" }, "current");
}

function answerApproval(item: InboxItem, answer: ApprovalAnswer) {
  const { runId, step, item: itemId } = item.approval ?? { runId: "", step: "", item: "" };
  return signalAutomationStep({
    name: item.automation,
    runId,
    step,
    item: itemId,
    payload: { ...answer },
  });
}
