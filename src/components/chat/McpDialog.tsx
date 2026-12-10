import { useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Modal } from "../ui/Modal";
import { Button } from "../ui/Button";
import {
  ChatSetting,
  McpAction,
  McpControls,
  McpServer,
  McpServerStatus,
} from "../../services/chat";

interface McpDialogProps {
  agentLabel: string;
  mcp: McpControls | undefined;
  onConfigure: (setting: ChatSetting) => Promise<void>;
  onClose: () => void;
}

const STATUS_LABEL: Record<McpServerStatus, string> = {
  connected: "Connected",
  pending: "Connecting",
  needsAuth: "Needs sign-in",
  failed: "Failed",
  disabled: "Disabled",
};

const isWebUrl = (url: string) => /^https?:\/\//i.test(url);

function serverActions(server: McpServer, reconnectsAll: boolean) {
  const actions: { action: McpAction; label: string }[] = [];
  if (server.status === "needsAuth") actions.push({ action: "signIn", label: "Sign in" });
  if (server.status === "failed" && !reconnectsAll)
    actions.push({ action: "reconnect", label: "Reconnect" });
  if (server.toggleable)
    actions.push(
      server.status === "disabled"
        ? { action: "enable", label: "Enable" }
        : { action: "disable", label: "Disable" }
    );
  return actions;
}

export function McpDialog({ agentLabel, mcp, onConfigure, onClose }: McpDialogProps) {
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState(false);
  const openedUrl = useRef(mcp?.signIn?.url ?? null);
  const run = async (setting: ChatSetting) => {
    setError(null);
    setPending(true);
    try {
      await onConfigure(setting);
    } catch (e) {
      setError(String(e));
    } finally {
      setPending(false);
    }
  };

  useEffect(() => {
    void onConfigure({ kind: "mcp" }).catch((e) => setError(String(e)));
  }, [onConfigure]);

  const signIn = mcp?.signIn;
  const signInUrl = signIn && isWebUrl(signIn.url) ? signIn.url : null;
  const openSignIn = (url: string) =>
    openUrl(url).catch((e) => setError(`Could not open the sign-in page: ${e}`));

  useEffect(() => {
    if (!signInUrl || openedUrl.current === signInUrl) return;
    openedUrl.current = signInUrl;
    void openSignIn(signInUrl);
  }, [signInUrl]);

  const loading = pending || mcp?.loading;
  const shownError = error || mcp?.error;

  return (
    <Modal open onClose={onClose} title={`${agentLabel} MCP servers`} wide>
      <div className="px-6 py-5 space-y-4">
        <p className="text-sm text-text-secondary">
          Changes are saved in {agentLabel}&apos;s own settings, like its /mcp command.
        </p>
        <div className="flex flex-wrap gap-2">
          <Button
            variant="secondary"
            disabled={Boolean(loading)}
            onClick={() => void run({ kind: "mcp" })}
          >
            Refresh
          </Button>
          {mcp?.reconnectsAll && (
            <Button
              variant="secondary"
              disabled={Boolean(loading)}
              onClick={() => void run({ kind: "mcpReconnectAll" })}
            >
              Reconnect all
            </Button>
          )}
        </div>
        {shownError && (
          <p role="alert" className="text-sm text-danger whitespace-pre-wrap select-text">
            {shownError}
          </p>
        )}
        {signIn && (
          <div className="rounded-lg border border-border p-3 space-y-2 text-sm">
            <p className="text-text-primary">
              {signInUrl
                ? `Finish signing in to ${signIn.server} in your browser, then refresh.`
                : `Opening the sign-in page for ${signIn.server}…`}
            </p>
            {signInUrl && (
              <>
                <p className="text-xs text-text-muted break-all select-text">{signInUrl}</p>
                <Button variant="secondary" onClick={() => void openSignIn(signInUrl)}>
                  Open sign-in page
                </Button>
              </>
            )}
          </div>
        )}
        {loading || (!mcp && !error) ? (
          <p role="status" className="text-sm text-text-muted">
            Loading MCP servers…
          </p>
        ) : mcp && mcp.servers.length === 0 && !shownError ? (
          <p className="text-sm text-text-muted">No MCP servers configured.</p>
        ) : null}
        {mcp?.servers.map((server) => {
          const actions = serverActions(server, mcp.reconnectsAll);
          return (
            <section
              key={server.name}
              aria-label={`${server.name} MCP server`}
              className="rounded-lg border border-border p-3 space-y-2"
            >
              <div className="flex flex-wrap items-center gap-2 text-sm">
                <span className="text-text-primary select-text">{server.name}</span>
                <span className="text-text-muted">
                  {STATUS_LABEL[server.status]}
                  {server.status === "connected" &&
                    ` · ${server.tools} ${server.tools === 1 ? "tool" : "tools"}`}
                  {server.source && ` · ${server.source}`}
                </span>
              </div>
              {server.error && (
                <p className="text-xs text-danger whitespace-pre-wrap break-all select-text">
                  {server.error}
                </p>
              )}
              {actions.length > 0 && (
                <div className="flex flex-wrap gap-2">
                  {actions.map(({ action, label }) => (
                    <Button
                      key={action}
                      variant={action === "signIn" ? undefined : "secondary"}
                      disabled={Boolean(loading)}
                      onClick={() =>
                        void run({ kind: "mcpServer", value: { server: server.name, action } })
                      }
                    >
                      {label}
                    </Button>
                  ))}
                </div>
              )}
            </section>
          );
        })}
      </div>
    </Modal>
  );
}
