import { VaultAgent, VAULT_AGENT_LABELS } from "../../services/vault";
import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { IS_WINDOWS } from "../../platform";
import { Modal } from "../ui/Modal";
import { EditorInstallation } from "../editor/EditorInstallation";
import { Button } from "../ui/Button";
import { Badge } from "../ui/Badge";
import { CopyButton } from "../ui/CopyButton";
import { CopyIcon, ExternalLinkIcon, SpinnerIcon } from "../ui/Icons";
import { CheckSeverity, CheckStatus, DependencyCheck, DoctorReport } from "../../services/doctor";
import { checkToolUpdates, ToolUpdate, updateTool } from "../../services/toolUpdates";

interface DoctorModalProps {
  open: boolean;
  onClose: () => void;
  report: DoctorReport | null;
  running: boolean;
  onRecheck: () => void;
  onRepairVaultAgents: (agent: VaultAgent) => Promise<void>;
}

const STATUS_LABELS: Record<CheckStatus, string> = {
  ok: "OK",
  manual: "Configured manually",
  missing: "Not installed",
  broken: "Not working",
  unknown: "Not checked",
};

const BADGE_VARIANTS: Record<CheckSeverity, "success" | "warning" | "danger"> = {
  ok: "success",
  warning: "warning",
  error: "danger",
};

const DOT_COLORS: Record<CheckSeverity, string> = {
  ok: "bg-success",
  warning: "bg-warning",
  error: "bg-danger",
};

/**
 * Per-dependency health, with the command that installs whatever is missing. Advisory only —
 * the app works (or fails) exactly the same whether this is open or not.
 */
export function DoctorModal({
  open,
  onClose,
  report,
  running,
  onRecheck,
  onRepairVaultAgents,
}: DoctorModalProps) {
  return (
    <Modal open={open} onClose={onClose} title="Dependencies" wide>
      <DependencySettings
        open={open}
        report={report}
        running={running}
        onRecheck={onRecheck}
        onRepairVaultAgents={onRepairVaultAgents}
      />
    </Modal>
  );
}

export function DependencySettings({
  open,
  report,
  running,
  onRecheck,
  onRepairVaultAgents,
}: Omit<DoctorModalProps, "onClose">) {
  const [repairing, setRepairing] = useState<VaultAgent | null>(null);
  const [repairError, setRepairError] = useState<{ agent: VaultAgent; message: string } | null>(
    null
  );

  const repairAgent = async (agent: VaultAgent) => {
    setRepairing(agent);
    setRepairError(null);
    try {
      await onRepairVaultAgents(agent);
    } catch (error) {
      setRepairError({ agent, message: error instanceof Error ? error.message : String(error) });
    } finally {
      setRepairing(null);
    }
  };

  const updates = useToolUpdates(report, onRecheck);

  return (
    <>
      <div className="px-6 py-4 border-b border-border flex items-center justify-between gap-4">
        <p className="text-xs text-text-muted">{summary(report, running)}</p>
        <div className="flex items-center gap-2 flex-shrink-0">
          <Button
            variant="secondary"
            onClick={() => void updates.check()}
            disabled={!report || running || updates.busy}
            loading={updates.checking}
          >
            {updates.checking ? "Checking for updates…" : "Check for updates"}
          </Button>
          <Button
            variant="secondary"
            onClick={onRecheck}
            disabled={running || repairing !== null || updates.busy}
            loading={running}
          >
            {running ? "Checking…" : "Re-check"}
          </Button>
        </div>
      </div>
      {updates.error && (
        <p className="px-6 py-2 border-b border-border text-xs text-danger select-text">
          {updates.error}
        </p>
      )}

      {!report ? (
        <div className="px-6 py-10 flex items-center justify-center">
          <SpinnerIcon size={20} className="text-text-muted" />
        </div>
      ) : (
        <div>
          {report.checks.map((check) => (
            <div
              key={check.id}
              className="px-6 py-3 border-b border-border last:border-b-0 flex gap-3"
            >
              <span
                className={`mt-1.5 w-2 h-2 rounded-full flex-shrink-0 ${DOT_COLORS[check.severity]}`}
              />
              <div className="min-w-0 flex-1 space-y-1">
                <div className="flex items-center gap-2 flex-wrap">
                  <span className="text-sm text-text-primary">{check.label}</span>
                  <Badge variant={BADGE_VARIANTS[check.severity]}>
                    {STATUS_LABELS[check.status]}
                  </Badge>
                </div>
                <p className="text-xs text-text-muted">
                  {check.scope === "repository" && "Optional for repositories. "}
                  {check.reason}
                </p>
                {check.detail && (
                  <p className="text-xs text-text-secondary font-mono select-text break-all">
                    {check.detail}
                  </p>
                )}
                {updates.results.has(check.id) && (
                  <UpdateStatus
                    update={updates.results.get(check.id)!}
                    label={check.label}
                    updating={updates.updating === check.id}
                    disabled={updates.busy || running}
                    error={updates.failures.get(check.id) ?? null}
                    onUpdate={() => void updates.update(check.id)}
                  />
                )}
                {check.severity !== "ok" &&
                  (check.repair ? (
                    <div className="space-y-2 pt-1">
                      <Button
                        variant="secondary"
                        onClick={() => void repairAgent(check.repair!)}
                        disabled={repairing !== null || running}
                        loading={repairing === check.repair}
                      >
                        {repairing === check.repair
                          ? "Repairing…"
                          : `Repair ${VAULT_AGENT_LABELS[check.repair]} setup`}
                      </Button>
                      {repairError?.agent === check.repair && (
                        <p className="text-xs text-danger select-text">{repairError.message}</p>
                      )}
                    </div>
                  ) : check.id === "embedded-editor" ? (
                    open && <EditorInstallation onReady={onRecheck} />
                  ) : (
                    <Remedy check={check} />
                  ))}
              </div>
            </div>
          ))}
        </div>
      )}

      <div className="px-6 py-4 border-t border-border">
        <p className="text-xs text-text-muted">
          {IS_WINDOWS ? (
            <>
              Tools are looked up the same way the app launches them — through Git Bash with your
              current PATH and ~/.bash_profile — so a tool installed with winget shows up on
              Re-check without restarting the app.
            </>
          ) : (
            <>
              Launched from Finder, the app starts with a minimal PATH, so tools are looked up the
              same way its editor and Claude launchers do — through your login shell profiles. A
              tool installed only in an interactive-shell-specific path may not be found here.
            </>
          )}
        </p>
      </div>
    </>
  );
}

const cliName = (checkId: string) => checkId.slice("cli:".length);

/** Update checks for the installed CLIs the report lists, keyed by check id. */
function useToolUpdates(report: DoctorReport | null, onUpdated: () => void) {
  const [results, setResults] = useState<Map<string, ToolUpdate>>(new Map());
  const [failures, setFailures] = useState<Map<string, string>>(new Map());
  const [checking, setChecking] = useState(false);
  const [updating, setUpdating] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const check = async () => {
    const ids = (report?.checks ?? [])
      .filter((c) => c.id.startsWith("cli:") && c.status === "ok")
      .map((c) => c.id);
    setChecking(true);
    setError(null);
    setFailures(new Map());
    try {
      const found = await checkToolUpdates(ids.map(cliName));
      setResults(new Map(found.map((update) => [`cli:${update.name}`, update])));
    } catch (e) {
      setError(String(e));
    } finally {
      setChecking(false);
    }
  };

  const update = async (checkId: string) => {
    setUpdating(checkId);
    setFailures((current) => withoutKey(current, checkId));
    try {
      const updated = await updateTool(cliName(checkId));
      setResults((current) => new Map(current).set(checkId, updated));
      onUpdated();
    } catch (e) {
      setFailures((current) => new Map(current).set(checkId, String(e)));
    } finally {
      setUpdating(null);
    }
  };

  return {
    results,
    failures,
    checking,
    updating,
    error,
    busy: checking || updating !== null,
    check,
    update,
  };
}

function withoutKey<V>(map: Map<string, V>, key: string): Map<string, V> {
  const next = new Map(map);
  next.delete(key);
  return next;
}

function UpdateStatus({
  update,
  label,
  updating,
  disabled,
  error,
  onUpdate,
}: {
  update: ToolUpdate;
  label: string;
  updating: boolean;
  disabled: boolean;
  error: string | null;
  onUpdate: () => void;
}) {
  if (!update.available) {
    return <p className="text-xs text-text-muted">{upToDateNote(update)}</p>;
  }
  return (
    <div className="space-y-2 pt-1">
      <p className="text-xs text-warning">
        Update available: {update.installed} → {update.latest}
      </p>
      <div className="flex items-center gap-2">
        <Button variant="secondary" onClick={onUpdate} disabled={disabled} loading={updating}>
          {updating ? `Updating ${label}…` : `Update ${label}`}
        </Button>
        <span className="text-xs font-mono text-text-secondary select-text">{update.command}</span>
      </div>
      {error && <p className="text-xs text-danger select-text whitespace-pre-wrap">{error}</p>}
    </div>
  );
}

function upToDateNote(update: ToolUpdate): string {
  if (!update.command)
    return "Can't check for updates: installed outside Homebrew or a package manager.";
  if (!update.latest) return "Could not read the latest version.";
  return "Up to date";
}

function Remedy({ check }: { check: DependencyCheck }) {
  if (!check.install && !check.url) return null;

  return (
    <div className="flex items-center gap-2 pt-1">
      {check.install && (
        <CopyButton
          value={check.install}
          className="min-w-0 flex items-center gap-2 rounded-lg bg-bg-tertiary border border-border px-2.5 py-1.5 hover:bg-bg-hover transition-colors cursor-pointer"
          title="Copy install command"
        >
          <span className="text-xs font-mono text-text-primary truncate">{check.install}</span>
          <span className="flex items-center gap-1 text-xs text-text-muted flex-shrink-0">
            <CopyIcon /> Copy
          </span>
        </CopyButton>
      )}
      {check.url && (
        <button
          onClick={() => void openUrl(check.url!).catch(() => undefined)}
          className="flex items-center gap-1 text-xs text-accent hover:underline cursor-pointer flex-shrink-0"
        >
          Docs <ExternalLinkIcon />
        </button>
      )}
    </div>
  );
}

function summary(report: DoctorReport | null, running: boolean): string {
  if (!report) return running ? "Checking your machine…" : "Not checked yet.";
  const suggestions = report.checks.filter(
    (check) => check.scope === "repository" && check.severity !== "ok"
  ).length;
  if (report.errors === 0 && report.warnings === 0 && suggestions === 0) {
    return "Everything this setup needs is installed.";
  }
  const parts = [
    suggestions > 0 ? `${suggestions} optional repo ${plural(suggestions, "suggestion")}` : null,
    report.errors > 0 ? `${report.errors} ${plural(report.errors, "problem")}` : null,
    report.warnings > 0 ? `${report.warnings} ${plural(report.warnings, "note")}` : null,
  ].filter((p): p is string => p !== null);
  return `${parts.join(", ")}. Nothing here blocks the app.`;
}

function plural(count: number, word: string): string {
  return count === 1 ? word : `${word}s`;
}
