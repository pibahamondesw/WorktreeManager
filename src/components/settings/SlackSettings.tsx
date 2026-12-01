import { FormEvent, useEffect, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import {
  removeSlackToken,
  saveSlackToken,
  slackAccount,
  slackAppCreationUrl,
  SlackAccount,
} from "../../services/slack";

type Connection =
  | { status: "loading" | "none" | "unknown" }
  | { status: "connected"; account: SlackAccount };

export function SlackSettings() {
  const [connection, setConnection] = useState<Connection>({ status: "loading" });
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    slackAccount().then(
      (account) => setConnection(account ? { status: "connected", account } : { status: "none" }),
      (reason) => {
        setConnection({ status: "unknown" });
        setError(String(reason));
      }
    );
  }, []);

  async function act(action: () => Promise<Connection>) {
    setBusy(true);
    setError(null);
    try {
      setConnection(await action());
      setToken("");
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  function handleSubmit(event: FormEvent) {
    event.preventDefault();
    void act(async () => ({ status: "connected", account: await saveSlackToken(token) }));
  }

  function createApp() {
    openUrl(slackAppCreationUrl()).catch((reason) => setError(String(reason)));
  }

  const saved = connection.status === "connected" || connection.status === "unknown";
  return (
    <form onSubmit={handleSubmit} className="px-6 pt-3 pb-6 space-y-3">
      <p className="text-xs text-text-muted">
        Automations with Slack event triggers poll Slack with your user token. Create a Slack app
        for your workspace, install it, and paste its User OAuth Token. It is stored in Keychain and
        never shown again.
      </p>
      <Button type="button" variant="secondary" onClick={createApp}>
        Create Slack app
      </Button>
      {connection.status === "connected" && (
        <p className="text-xs text-text-secondary select-text">
          Connected to {connection.account.team} as {connection.account.user}
        </p>
      )}
      <Input
        type="password"
        label="User OAuth Token"
        autoComplete="off"
        value={token}
        onChange={(event) => setToken(event.target.value)}
        placeholder={saved ? "Saved; enter a new token to replace it" : "xoxp-…"}
      />
      {error && <p className="text-xs text-danger select-text">{error}</p>}
      <div className="flex gap-2">
        <Button type="submit" disabled={busy || !token.trim()}>
          Save token
        </Button>
        {saved && (
          <Button
            type="button"
            variant="danger"
            disabled={busy}
            onClick={() =>
              void act(async () => {
                await removeSlackToken();
                return { status: "none" };
              })
            }
          >
            Remove token
          </Button>
        )}
      </div>
    </form>
  );
}
