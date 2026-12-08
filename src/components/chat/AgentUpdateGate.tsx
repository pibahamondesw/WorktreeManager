import { ReactNode, useEffect, useState } from "react";
import { AgentId } from "../../types";
import {
  knownAgentUpdate,
  pendingAgentUpdate,
  settleAgentUpdate,
  ToolUpdate,
  updateTool,
} from "../../services/toolUpdates";
import { Button } from "../ui/Button";
import { SpinnerIcon } from "../ui/Icons";

type GateState =
  | { kind: "checking" }
  | { kind: "ready" }
  | { kind: "offer"; update: ToolUpdate; updating: boolean; error: string | null };

function gateState(update: ToolUpdate | null | undefined): GateState {
  if (update === undefined) return { kind: "checking" };
  return update ? { kind: "offer", update, updating: false, error: null } : { kind: "ready" };
}

/**
 * Offers to update an outdated agent before its chat starts, so the session loads the models
 * and options of the newest release. The chat starts once the user updates or declines; a chat
 * already `running` shows at once, since an update would not reach it.
 */
export function AgentUpdateGate({
  agent,
  label,
  running,
  children,
}: {
  agent: AgentId;
  label: string;
  running: boolean;
  children: ReactNode;
}) {
  const [state, setState] = useState<GateState>(() => gateState(knownAgentUpdate(agent)));

  useEffect(() => {
    let stale = false;
    void pendingAgentUpdate(agent).then((update) => {
      if (!stale)
        setState((current) => (current.kind === "checking" ? gateState(update) : current));
    });
    return () => {
      stale = true;
    };
  }, [agent]);

  useEffect(() => {
    if (running) setState({ kind: "ready" });
  }, [running]);

  if (state.kind === "ready" || running) return <>{children}</>;
  if (state.kind === "checking") {
    return (
      <div className="flex-1 flex items-center justify-center gap-2 text-xs text-text-muted">
        <SpinnerIcon size={14} /> Checking for {label} updates…
      </div>
    );
  }

  const { update, updating, error } = state;
  const proceed = () => {
    settleAgentUpdate(agent);
    setState({ kind: "ready" });
  };
  const install = async () => {
    setState({ ...state, updating: true, error: null });
    try {
      await updateTool(agent);
      proceed();
    } catch (e) {
      setState({ ...state, updating: false, error: String(e) });
    }
  };

  return (
    <div className="flex-1 flex items-center justify-center p-6">
      <div className="max-w-md space-y-3 text-center">
        <p className="text-sm text-text-primary">
          {label} {update.latest} is available
        </p>
        <p className="text-xs text-text-muted">
          You have {update.installed}. Update before the chat starts so it loads the newest models
          and options.
        </p>
        <p className="text-xs font-mono text-text-secondary select-text">{update.command}</p>
        {error && (
          <p className="text-xs text-danger select-text whitespace-pre-wrap break-words">{error}</p>
        )}
        <div className="flex justify-center gap-2">
          <Button onClick={() => void install()} loading={updating}>
            {updating ? `Updating ${label}…` : `Update ${label}`}
          </Button>
          <Button variant="secondary" onClick={proceed} disabled={updating}>
            {error ? "Continue without updating" : "Not now"}
          </Button>
        </div>
      </div>
    </div>
  );
}
