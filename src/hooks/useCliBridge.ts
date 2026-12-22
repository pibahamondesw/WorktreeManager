import { useEffect, useRef } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Operations } from "../services/operations";
import { AppBridge, CliBridgeRequest, dispatchCliBridge } from "../services/cliBridge";
import { AgentEvent } from "../services/agentActivity";
import { AttentionBridge } from "../services/attention";

export function useCliBridge(
  operations: Operations | undefined,
  ready: boolean,
  onAgentEvent?: (event: AgentEvent) => { taskId: string | null },
  attention?: AttentionBridge,
  app?: AppBridge
) {
  const onAgentEventRef = useRef(onAgentEvent);
  const attentionRef = useRef(attention);
  const appRef = useRef(app);
  useEffect(() => {
    onAgentEventRef.current = onAgentEvent;
    attentionRef.current = attention;
    appRef.current = app;
  }, [onAgentEvent, attention, app]);

  useEffect(() => {
    if (!operations || !ready) return;
    let disposed = false;
    const session = crypto.randomUUID();
    const channel = new Channel<{ token: string; request: CliBridgeRequest; engine?: boolean }>();
    channel.onmessage = ({ token, request, engine }) => {
      if (disposed) return;
      void dispatchCliBridge(
        operations,
        request,
        (message) => {
          void invoke("cli_bridge_progress", { session, token, message }).catch(() => {});
        },
        onAgentEventRef.current && ((event) => onAgentEventRef.current!(event)),
        engine === true,
        attentionRef.current,
        appRef.current
      )
        .then((response) => invoke("cli_bridge_complete", { session, token, response }))
        .catch(() => {});
    };
    void invoke("cli_bridge_register", { session, channel })
      .then(() => {
        if (disposed) void invoke("cli_bridge_unregister", { session }).catch(() => {});
      })
      .catch(() => {});
    return () => {
      disposed = true;
      void invoke("cli_bridge_unregister", { session }).catch(() => {});
    };
  }, [operations, ready]);
}
