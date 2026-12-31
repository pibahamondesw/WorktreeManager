import { KeyboardShortcutsSettings } from "./KeyboardShortcutsSettings";
import { CircleciSettings } from "./CircleciSettings";
import { SlackSettings } from "./SlackSettings";
import { TypographySettings } from "./TypographySettings";
import { FirstPromptSettings } from "./FirstPromptSettings";
import { ToolVisibilitySettings } from "./ToolVisibilitySettings";
import { TaskTagsSettings } from "./TaskTagsSettings";
import { AutoShelveSetting } from "./AutoShelveSetting";
import { AutoDeleteFinishedSetting } from "./AutoDeleteFinishedSetting";
import { IdleSuspensionSetting } from "./IdleSuspensionSetting";
import { IS_WINDOWS } from "../../platform";
import type { Operations } from "../../services/operations";
import { useEffect, useRef } from "react";
import { Modal } from "../ui/Modal";
import { Switch } from "../ui/Switch";
import {
  BellIcon,
  BotIcon,
  DocumentIcon,
  GearIcon,
  GlobeIcon,
  NotebookIcon,
  SunIcon,
  WrenchIcon,
} from "../ui/Icons";
import { ThemeSettings } from "../ui/ThemePicker";
import { VaultSettings } from "../sidebar/VaultSettingsModal";
import { AgentAlertSettingsPanel } from "../sidebar/AgentAlertsModal";
import { DependencySettings } from "../doctor/DoctorModal";
import { VaultAgent } from "../../services/vault";
import { VaultConfig } from "../../types";
import { Typography } from "../../appearance";
import { AgentAlertSettings } from "../../services/agentActivity";
import { CheckSeverity, DoctorReport } from "../../services/doctor";

export type SettingsSection =
  | "theme"
  | "typography"
  | "vault"
  | "dependencies"
  | "alerts"
  | "firstPrompt"
  | "integrations"
  | "preferences";

const SECTIONS = [
  { id: "theme", label: "Theme", icon: SunIcon },
  { id: "typography", label: "Typography", icon: DocumentIcon },
  { id: "vault", label: "Obsidian vault", icon: NotebookIcon },
  { id: "dependencies", label: "Dependencies", icon: WrenchIcon },
  { id: "alerts", label: "Agent alerts", icon: BellIcon },
  { id: "firstPrompt", label: "First prompt", icon: BotIcon },
  { id: "integrations", label: "Integrations", icon: GlobeIcon },
  { id: "preferences", label: "Preferences", icon: GearIcon },
] as const;

interface SettingsModalProps {
  shortcutOperations?: Pick<Operations, "updateShortcut" | "resetShortcuts">;
  workspaceCount?: number;
  taskCount?: number;
  paletteTaskCount?: number;
  section: SettingsSection | null;
  onSectionChange: (section: SettingsSection) => void;
  onClose: () => void;
  /** Opens Preferences at its keyboard shortcuts. */
  revealShortcuts?: boolean;
  themeId: string;
  onThemeChange: (id: string) => void;
  customColors: Record<string, string> | null;
  onCustomColorsChange: (colors: Record<string, string>) => void;
  typography: Typography;
  onTypographyChange: (typography: Typography) => void;
  contrast: number;
  onContrastChange: (contrast: number) => void;
  vault: VaultConfig;
  onVaultChange: (vault: VaultConfig) => void | Promise<void>;
  onRepairVaultAgents: (agent?: VaultAgent) => Promise<void>;
  alerts: AgentAlertSettings;
  onAlertsChange: (alerts: AgentAlertSettings) => void;
  keepRunningInBackground: boolean;
  onKeepRunningInBackgroundChange: (keepRunning: boolean) => void;
  compactIdleChats: boolean;
  onCompactIdleChatsChange: (compact: boolean) => void;
  suspendIdleChatsAfterMinutes: number | null;
  onSuspendIdleChatsAfterMinutesChange: (minutes: number | null) => void;
  cloneCheckouts: boolean;
  onCloneCheckoutsChange: (clone: boolean) => void;
  autoShelveInactiveDays?: number | null;
  onAutoShelveInactiveDaysChange?: (inactiveDays: number | null) => void;
  autoDeleteFinishedDays?: number | null;
  onAutoDeleteFinishedDaysChange?: (finishedDays: number | null) => void;
  firstPromptTemplate?: string;
  onFirstPromptTemplateChange?: (template: string) => Promise<void>;
  report: DoctorReport | null;
  running: boolean;
  severity: CheckSeverity | null;
  onRecheck: () => void;
}

export function SettingsModal(props: SettingsModalProps) {
  const { section, onSectionChange, onClose, revealShortcuts } = props;
  const contentRef = useRef<HTMLDivElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const shortcutsRef = useRef<HTMLHeadingElement>(null);
  const open = section !== null;

  useEffect(() => {
    if (panelRef.current) panelRef.current.scrollTop = 0;
    if (revealShortcuts) shortcutsRef.current?.scrollIntoView();
  }, [section, revealShortcuts]);

  useEffect(() => {
    if (!open) return;
    contentRef.current?.querySelector<HTMLButtonElement>('[aria-selected="true"]')?.focus();
  }, [open]);

  return (
    <Modal open={open} onClose={onClose} title="Settings" size="settings">
      {open && (
        <div ref={contentRef} className="flex h-full min-h-0">
          <div
            role="tablist"
            aria-label="Settings sections"
            aria-orientation="vertical"
            className="w-44 shrink-0 border-r border-border p-3 space-y-1 bg-bg-tertiary/30"
          >
            {SECTIONS.map(({ id, label, icon: Icon }, index) => (
              <button
                key={id}
                id={`settings-tab-${id}`}
                role="tab"
                aria-selected={section === id}
                aria-controls={`settings-panel-${id}`}
                tabIndex={section === id ? 0 : -1}
                onClick={() => onSectionChange(id)}
                onKeyDown={(event) => {
                  let next: number;
                  if (event.key === "ArrowDown") next = (index + 1) % SECTIONS.length;
                  else if (event.key === "ArrowUp")
                    next = (index + SECTIONS.length - 1) % SECTIONS.length;
                  else if (event.key === "Home") next = 0;
                  else if (event.key === "End") next = SECTIONS.length - 1;
                  else return;
                  event.preventDefault();
                  onSectionChange(SECTIONS[next].id);
                  document.getElementById(`settings-tab-${SECTIONS[next].id}`)?.focus();
                }}
                className={`w-full flex items-center gap-2 px-3 py-2 rounded-lg text-xs text-left transition-colors cursor-pointer ${section === id ? "bg-bg-active text-text-primary" : "text-text-secondary hover:bg-bg-hover hover:text-text-primary"}`}
              >
                <Icon size={14} />
                {label}
                {id === "dependencies" && props.severity && props.severity !== "ok" && (
                  <span
                    aria-label="Dependencies need attention"
                    className={`ml-auto w-1.5 h-1.5 shrink-0 rounded-full ${props.severity === "error" ? "bg-danger" : "bg-warning"}`}
                  />
                )}
              </button>
            ))}
          </div>
          <div ref={panelRef} className="flex-1 min-w-0 min-h-0 overflow-y-auto">
            {SECTIONS.map(({ id, label }) => (
              <section
                key={id}
                id={`settings-panel-${id}`}
                role="tabpanel"
                aria-labelledby={`settings-tab-${id}`}
                hidden={section !== id}
                tabIndex={0}
              >
                <h3 className="px-6 pt-5 text-sm font-semibold text-text-primary">{label}</h3>
                {id === "preferences" && section === id && (
                  <>
                    {props.onAutoShelveInactiveDaysChange && (
                      <>
                        <h4 className="px-6 pt-4 text-xs font-semibold text-text-primary">Tasks</h4>
                        <AutoShelveSetting
                          inactiveDays={props.autoShelveInactiveDays ?? null}
                          onChange={props.onAutoShelveInactiveDaysChange}
                        />
                        {props.onAutoDeleteFinishedDaysChange && (
                          <AutoDeleteFinishedSetting
                            finishedDays={props.autoDeleteFinishedDays ?? null}
                            onChange={props.onAutoDeleteFinishedDaysChange}
                          />
                        )}
                        {!IS_WINDOWS && (
                          <CloneCheckoutsSetting
                            clone={props.cloneCheckouts}
                            onChange={props.onCloneCheckoutsChange}
                          />
                        )}
                      </>
                    )}
                    <h4 className="px-6 pt-4 text-xs font-semibold text-text-primary">Task tags</h4>
                    <TaskTagsSettings />
                    <h4 className="px-6 pt-4 text-xs font-semibold text-text-primary">Chat</h4>
                    <ToolVisibilitySettings />
                    {props.shortcutOperations && (
                      <>
                        <h4
                          ref={shortcutsRef}
                          className="px-6 pt-6 text-xs font-semibold text-text-primary"
                        >
                          Keyboard shortcuts
                        </h4>
                        <KeyboardShortcutsSettings
                          operations={props.shortcutOperations}
                          workspaceCount={props.workspaceCount ?? 0}
                          taskCount={props.taskCount ?? 0}
                          paletteTaskCount={props.paletteTaskCount}
                        />
                      </>
                    )}
                  </>
                )}
                {id === "integrations" && section === id && (
                  <>
                    <h4 className="px-6 pt-4 text-xs font-semibold text-text-primary">CircleCI</h4>
                    <CircleciSettings />
                    <h4 className="px-6 text-xs font-semibold text-text-primary">Slack</h4>
                    <SlackSettings />
                  </>
                )}
                {id === "firstPrompt" && section === id && props.onFirstPromptTemplateChange && (
                  <FirstPromptSettings
                    template={props.firstPromptTemplate ?? ""}
                    onSave={props.onFirstPromptTemplateChange}
                  />
                )}
                {id === "theme" && (
                  <ThemeSettings
                    currentThemeId={props.themeId}
                    onThemeChange={props.onThemeChange}
                    customColors={props.customColors}
                    onCustomColorsChange={props.onCustomColorsChange}
                  />
                )}
                {id === "typography" && section === id && (
                  <TypographySettings
                    typography={props.typography}
                    onTypographyChange={props.onTypographyChange}
                    contrast={props.contrast}
                    onContrastChange={props.onContrastChange}
                  />
                )}
                {id === "vault" && (
                  <VaultSettings
                    vault={props.vault}
                    onVaultChange={props.onVaultChange}
                    onRepairAgents={props.onRepairVaultAgents}
                    onClose={onClose}
                  />
                )}
                {id === "dependencies" && (
                  <DependencySettings
                    open={section === id}
                    report={props.report}
                    running={props.running}
                    onRecheck={props.onRecheck}
                    onRepairVaultAgents={props.onRepairVaultAgents}
                  />
                )}
                {id === "alerts" && (
                  <>
                    <AgentAlertSettingsPanel
                      open={section === id}
                      alerts={props.alerts}
                      onAlertsChange={props.onAlertsChange}
                    />
                    <BackgroundSetting
                      keepRunning={props.keepRunningInBackground}
                      onChange={props.onKeepRunningInBackgroundChange}
                    />
                    <IdleCompactionSetting
                      compact={props.compactIdleChats}
                      onChange={props.onCompactIdleChatsChange}
                    />
                    <IdleSuspensionSetting
                      minutes={props.suspendIdleChatsAfterMinutes}
                      onChange={props.onSuspendIdleChatsAfterMinutesChange}
                    />
                  </>
                )}
              </section>
            ))}
          </div>
        </div>
      )}
    </Modal>
  );
}

function BackgroundSetting({
  keepRunning,
  onChange,
}: {
  keepRunning: boolean;
  onChange: (keepRunning: boolean) => void;
}) {
  return (
    <div className="px-6 pb-6 space-y-1">
      <label className="flex items-center gap-2 text-sm text-text-primary cursor-pointer">
        <Switch checked={keepRunning} onChange={onChange} />
        Keep running in the background
      </label>
      <p className="text-xs text-text-muted">
        Closing the window while an agent is mid-turn hides it instead of quitting, so the turn can
        finish; the app quits once it does. Reopen it from the Dock or with wtm. Quitting ends
        sessions; chats can be resumed.
      </p>
    </div>
  );
}

function CloneCheckoutsSetting({
  clone,
  onChange,
}: {
  clone: boolean;
  onChange: (clone: boolean) => void;
}) {
  return (
    <div className="px-6 pb-6 space-y-1">
      <label className="flex items-center gap-2 text-sm text-text-primary cursor-pointer">
        <Switch checked={clone} onChange={onChange} />
        Create worktrees from cached checkouts
      </label>
      <p className="text-xs text-text-muted">
        Clones one of the three most recent checkouts of each repository with APFS copy-on-write
        instead of writing every file again, then updates it to the new branch. Falls back to a
        normal checkout for Git LFS, sparse checkouts or a different disk. The cache lives in
        ~/Library/Caches/WorktreeManager and shares disk blocks with your worktrees.
      </p>
    </div>
  );
}

function IdleCompactionSetting({
  compact,
  onChange,
}: {
  compact: boolean;
  onChange: (compact: boolean) => void;
}) {
  return (
    <div className="px-6 pb-6 space-y-1">
      <label className="flex items-center gap-2 text-sm text-text-primary cursor-pointer">
        <Switch checked={compact} onChange={onChange} />
        Compact idle Claude chats before the cache expires
      </label>
      <p className="text-xs text-text-muted">
        A Claude chat with a large context (over 200k tokens, or half its window) that sits idle
        runs /compact shortly before Claude's one-hour prompt cache expires, so resuming it doesn't
        re-read the whole history uncached. Compacting summarizes earlier messages and loses detail.
        Needs a Claude subscription.
      </p>
    </div>
  );
}
