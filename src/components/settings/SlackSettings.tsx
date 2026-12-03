import { FormEvent, useEffect, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import { SlackEventsOffNotice } from "../automations/SlackEventsOffNotice";
import { useSlackEventsOff } from "../../hooks/useSlackEventsOff";
import {
  removeSlackAppToken,
  removeSlackToken,
  saveSlackAppToken,
  saveSlackToken,
  slackAccount,
  slackAppCreationUrl,
  slackAppTokenSaved,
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
  const eventsOff = useSlackEventsOff();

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
    <div className="px-6 pt-3 pb-6 space-y-6">
      {eventsOff && <SlackEventsOffNotice />}
      <form onSubmit={handleSubmit} className="space-y-3">
        <p className="text-xs text-text-muted">
          Automations with Slack event triggers poll Slack with your user token. Create a Slack app
          for your workspace, install it, and paste its User OAuth Token. It is stored in Keychain
          and never shown again.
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
      <SlackAppTokenForm />
    </div>
  );
}

type AppTokenStatus = "loading" | "none" | "saved" | "unknown";

function SlackAppTokenForm() {
  const [status, setStatus] = useState<AppTokenStatus>("loading");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    slackAppTokenSaved().then(
      (saved) => setStatus(saved ? "saved" : "none"),
      (reason) => {
        setStatus("unknown");
        setError(String(reason));
      }
    );
  }, []);

  async function act(action: () => Promise<AppTokenStatus>) {
    setBusy(true);
    setError(null);
    try {
      setStatus(await action());
      setToken("");
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  }

  function handleSubmit(event: FormEvent) {
    event.preventDefault();
    void act(async () => {
      await saveSlackAppToken(token);
      return "saved";
    });
  }

  const saved = status === "saved" || status === "unknown";
  return (
    <form onSubmit={handleSubmit} className="space-y-3">
      <p className="text-xs text-text-muted">
        To fire within seconds, and on other people&apos;s reactions, turn on Enable Events in the
        app&apos;s Event Subscriptions, generate an App-Level Token with the connections:write scope
        in Basic Information, and paste it here. Polling still catches up on what happened while the
        app was closed.
      </p>
      <p className="text-xs text-text-muted">
        Subscribe the app only to message.im, message.mpim and reaction_added. If its Event
        Subscriptions list message.channels or message.groups, remove them under Subscribe to events
        on behalf of users: Slack turns off the events of an app that receives too many while
        WorktreeManager is closed. Channel messages and mentions are polled every minute.
      </p>
      <Input
        type="password"
        label="App-Level Token"
        autoComplete="off"
        value={token}
        onChange={(event) => setToken(event.target.value)}
        placeholder={saved ? "Saved; enter a new token to replace it" : "xapp-…"}
      />
      {error && <p className="text-xs text-danger select-text">{error}</p>}
      <div className="flex gap-2">
        <Button type="submit" disabled={busy || !token.trim()}>
          Save app token
        </Button>
        {saved && (
          <Button
            type="button"
            variant="danger"
            disabled={busy}
            onClick={() =>
              void act(async () => {
                await removeSlackAppToken();
                return "none";
              })
            }
          >
            Remove app token
          </Button>
        )}
      </div>
    </form>
  );
}
