import { useEffect, useState } from "react";
import { Button } from "../ui/Button";
import { Switch } from "../ui/Switch";
import { AgentId } from "../../types";
import { agentPresentation, alertHookAgents } from "../../services/agents";
import { useAgentCatalog } from "../../hooks/useAgentCatalog";
import {
  AgentAlertSettings,
  AgentHooksStatus,
  AlertCategory,
  HooksState,
  SYSTEM_SOUNDS,
  agentHooksStatus,
  installAgentHooks,
  openAgentNotificationSettings,
  previewSound,
  removeAgentHooks,
  testAgentNotification,
} from "../../services/agentActivity";

interface AgentAlertSettingsPanelProps {
  open: boolean;
  alerts: AgentAlertSettings;
  onAlertsChange: (alerts: AgentAlertSettings) => void;
}

const ACTION_LABELS: Record<HooksState["state"], string> = {
  missing: "Install hooks",
  outdated: "Update hooks",
  installed: "Remove hooks",
  otherApp: "Use this app",
};

const CATEGORIES: { id: AlertCategory; label: string }[] = [
  { id: "waiting", label: "Needs your input" },
  { id: "done", label: "Finished" },
];

export function AgentAlertSettingsPanel({
  open,
  alerts,
  onAlertsChange,
}: AgentAlertSettingsPanelProps) {
  const [hooks, setHooks] = useState<AgentHooksStatus | null>(null);
  const [busy, setBusy] = useState<AgentId | null>(null);
  const [confirming, setConfirming] = useState<AgentId | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [testingNotification, setTestingNotification] = useState(false);
  const [notificationMessage, setNotificationMessage] = useState<string | null>(null);
  const isMac = /Macintosh/.test(navigator.userAgent);
  const catalog = useAgentCatalog();

  useEffect(() => {
    if (!open) return;
    setError(null);
    setConfirming(null);
    void agentHooksStatus()
      .then(setHooks)
      .catch((e) => setError(String(e)));
  }, [open]);

  const toggleHooks = async (agent: AgentId) => {
    const state = hooks?.[agent]?.state;
    if (state === "otherApp" && confirming !== agent) {
      setConfirming(agent);
      return;
    }
    setConfirming(null);
    setBusy(agent);
    setError(null);
    try {
      await (state === "installed"
        ? removeAgentHooks(agent)
        : installAgentHooks(agent, state === "otherApp"));
      setHooks(await agentHooksStatus());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const setSound = (category: AlertCategory, sound: string | null) => {
    onAlertsChange({ ...alerts, sounds: { ...alerts.sounds, [category]: sound } });
    if (sound) void previewSound(sound).catch(() => undefined);
  };

  const openNotificationSettings = async () => {
    try {
      await openAgentNotificationSettings();
    } catch (e) {
      setNotificationMessage(`Could not open notification settings. ${String(e)}`);
    }
  };

  const sendTestNotification = async () => {
    if (testingNotification) return;
    setTestingNotification(true);
    setNotificationMessage(null);
    try {
      if (await testAgentNotification()) {
        setNotificationMessage(
          "Test notification sent. If you didn't see it, check the banner style for WorktreeManager in notification settings."
        );
      } else {
        setNotificationMessage(
          "Allow notifications for WorktreeManager in notification settings, then try again."
        );
        await openNotificationSettings();
      }
    } catch (e) {
      setNotificationMessage(String(e));
    } finally {
      setTestingNotification(false);
    }
  };

  const setNotification = (category: AlertCategory, enabled: boolean) => {
    onAlertsChange({
      ...alerts,
      notifications: { ...alerts.notifications, [category]: enabled },
    });
    if (enabled && isMac) void sendTestNotification();
  };

  return (
    <div className="p-6 space-y-5">
      <div className="space-y-2">
        <p className="text-sm text-text-secondary">
          Global hooks tell WorktreeManager when an agent starts working, needs your input or
          approval, finishes or reaches its usage limit in embedded terminals and editors, Cursor
          and external terminals. Embedded chats report it on their own. Subagent activity is
          ignored. Alerts require WorktreeManager to be running. Your other hooks are kept as they
          are.
        </p>
        {alertHookAgents(catalog).map(({ id, label }) => {
          const state = hooks?.[id];
          const { alertHooksConfig, alertHooksTrust } = agentPresentation(id);
          return (
            <div
              key={id}
              className="space-y-2 rounded-lg bg-bg-tertiary border border-border px-3 py-2"
            >
              <div className="flex items-center justify-between gap-3">
                <div className="min-w-0">
                  <p className="text-sm text-text-primary">{label}</p>
                  <p className="text-xs font-mono text-text-muted truncate select-text">
                    {alertHooksConfig}
                  </p>
                  {alertHooksTrust && state && state.state !== "missing" && (
                    <p className="text-xs text-text-muted select-text">{alertHooksTrust}</p>
                  )}
                </div>
                <Button
                  variant={state?.state === "installed" ? "ghost" : "primary"}
                  disabled={!hooks || busy !== null || confirming === id}
                  loading={busy === id}
                  onClick={() => void toggleHooks(id)}
                >
                  {ACTION_LABELS[state?.state ?? "missing"]}
                </Button>
              </div>
              {state?.state === "otherApp" && (
                <OtherAppHooks
                  target={state.target}
                  confirming={confirming === id}
                  onConfirm={() => void toggleHooks(id)}
                  onCancel={() => setConfirming(null)}
                />
              )}
            </div>
          );
        })}
        {error && <p className="text-sm text-danger select-text">{error}</p>}
      </div>

      <div className="space-y-2">
        {CATEGORIES.map((category) => (
          <div key={category.id} className="flex items-center gap-3">
            <span className="text-sm text-text-primary flex-1">{category.label}</span>
            <select
              value={alerts.sounds[category.id] ?? ""}
              onChange={(e) => setSound(category.id, e.target.value || null)}
              className="bg-bg-tertiary border border-border rounded-md px-2 py-1 text-xs text-text-primary cursor-pointer"
              aria-label={`${category.label} sound`}
            >
              <option value="">No sound</option>
              {SYSTEM_SOUNDS.map((sound) => (
                <option key={sound} value={sound}>
                  {sound}
                </option>
              ))}
            </select>
            <label className="flex items-center gap-1.5 text-xs text-text-secondary cursor-pointer">
              <Switch
                checked={alerts.notifications[category.id]}
                onChange={(notify) => setNotification(category.id, notify)}
              />
              Notify
            </label>
          </div>
        ))}
        <p className="text-xs text-text-muted">
          Notifications appear only while WorktreeManager is in the background; clicking one opens
          its task.
        </p>
        {isMac && (
          <>
            <div className="flex flex-wrap gap-2">
              <Button
                variant="secondary"
                loading={testingNotification}
                disabled={testingNotification}
                onClick={() => void sendTestNotification()}
              >
                Send test notification
              </Button>
              <Button variant="ghost" onClick={() => void openNotificationSettings()}>
                Open notification settings
              </Button>
            </div>
            {notificationMessage && (
              <p role="status" className="text-xs text-text-secondary select-text">
                {notificationMessage}
              </p>
            )}
          </>
        )}
      </div>
    </div>
  );
}

interface OtherAppHooksProps {
  target: string;
  confirming: boolean;
  onConfirm: () => void;
  onCancel: () => void;
}

function OtherAppHooks({ target, confirming, onConfirm, onCancel }: OtherAppHooksProps) {
  return (
    <div className="space-y-1">
      <p className="text-xs text-text-secondary">
        These hooks report to another WorktreeManager, not this app:
      </p>
      <p className="text-xs font-mono text-text-muted break-all select-text">{target}</p>
      {confirming && (
        <div className="flex items-center justify-between gap-3 pt-1">
          <p className="text-xs text-warning">That app will stop receiving alerts. Replace them?</p>
          <div className="flex gap-2 shrink-0">
            <Button variant="ghost" onClick={onCancel}>
              Cancel
            </Button>
            <Button variant="primary" onClick={onConfirm}>
              Replace hooks
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}
