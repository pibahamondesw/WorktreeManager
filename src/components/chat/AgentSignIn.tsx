import { useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Button } from "../ui/Button";
import { chatSignIn } from "../../services/chat";
import type { AgentId } from "../../types";

interface Props {
  agent: AgentId;
  agentLabel: string;
  folders: string[];
  onSignedIn: () => void;
}

/** Signs a signed-out agent in from its failed chat, then hands the chat back to restart. */
export function AgentSignIn({ agent, agentLabel, folders, onSignedIn }: Props) {
  const [signingIn, setSigningIn] = useState(false);
  const [page, setPage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const openPage = (url: string) =>
    openUrl(url).catch((e) => setError(`Could not open the sign-in page: ${e}`));

  const signIn = async () => {
    setSigningIn(true);
    setPage(null);
    setError(null);
    try {
      await chatSignIn(agent, folders, (url) => {
        setPage(url);
        void openPage(url);
      });
      if (mounted.current) onSignedIn();
    } catch (e) {
      if (mounted.current) setError(String(e));
    } finally {
      if (mounted.current) setSigningIn(false);
    }
  };

  return (
    <div className="flex flex-col items-center gap-2 max-w-md text-center">
      <Button onClick={() => void signIn()} disabled={signingIn} className="h-8 text-xs">
        Sign in to {agentLabel}
      </Button>
      {signingIn && (
        <p className="text-xs text-text-secondary">
          {page
            ? `Finish signing in to ${agentLabel} in your browser.`
            : `Opening the sign-in page for ${agentLabel}…`}
        </p>
      )}
      {signingIn && page && (
        <>
          <p className="text-xs text-text-muted break-all select-text">{page}</p>
          <Button variant="secondary" onClick={() => void openPage(page)} className="h-8 text-xs">
            Open sign-in page
          </Button>
        </>
      )}
      {error && (
        <p role="alert" className="text-xs text-danger select-text whitespace-pre-wrap">
          {error}
        </p>
      )}
    </div>
  );
}
