// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { SlackSettings } from "./SlackSettings";

const invoke = vi.hoisted(() => vi.fn());
const openUrl = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl }));
vi.mock("@tauri-apps/api/event", () => ({ listen: () => Promise.resolve(() => undefined) }));

afterEach(() => {
  cleanup();
  vi.resetAllMocks();
});

const account = { url: "https://acme.slack.com/", team: "Acme", user: "ada", userId: "U1" };

function answer(
  saved: typeof account | null | Error,
  save: Error | null = null,
  appTokenSaved: boolean | Error = false,
  eventsOff = false
) {
  invoke.mockImplementation((command: string) => {
    if (command === "slack_events_off") return Promise.resolve(eventsOff);
    if (command === "slack_account")
      return saved instanceof Error ? Promise.reject(saved) : Promise.resolve(saved);
    if (command === "slack_app_token_saved")
      return appTokenSaved instanceof Error
        ? Promise.reject(appTokenSaved)
        : Promise.resolve(appTokenSaved);
    if (save) return Promise.reject(save);
    return Promise.resolve(command === "slack_token_save" ? account : undefined);
  });
}

interface Manifest {
  oauth_config: { scopes: { user: string[]; bot?: string[] } };
  settings: { socket_mode_enabled: boolean; event_subscriptions: { user_events: string[] } };
}

const tokenField = () => screen.getByLabelText("User OAuth Token");
const appTokenField = () => screen.getByLabelText("App-Level Token");

describe("SlackSettings", () => {
  it("saves a token Slack accepts and shows whose it is", async () => {
    answer(null);
    render(<SlackSettings />);
    await waitFor(() => expect(tokenField()).toHaveAttribute("placeholder", "xoxp-…"));
    expect(screen.getByRole("button", { name: "Save token" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Remove token" })).not.toBeInTheDocument();

    fireEvent.change(tokenField(), { target: { value: "xoxp-token" } });
    fireEvent.click(screen.getByRole("button", { name: "Save token" }));

    expect(await screen.findByText("Connected to Acme as ada")).toBeVisible();
    expect(invoke).toHaveBeenCalledWith("slack_token_save", { value: "xoxp-token" });
    expect(tokenField()).toHaveValue("");
    expect(tokenField()).toHaveAttribute("type", "password");
    expect(screen.getByRole("button", { name: "Remove token" })).toBeInTheDocument();
  });

  it("removes a saved token", async () => {
    answer(account);
    render(<SlackSettings />);
    expect(await screen.findByText("Connected to Acme as ada")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "Remove token" }));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("slack_token_remove"));
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Remove token" })).not.toBeInTheDocument()
    );
    expect(screen.queryByText("Connected to Acme as ada")).not.toBeInTheDocument();
  });

  it("opens Slack with the app manifest", async () => {
    answer(null);
    openUrl.mockResolvedValue(undefined);
    render(<SlackSettings />);
    fireEvent.click(screen.getByRole("button", { name: "Create Slack app" }));
    const url = new URL(String(openUrl.mock.calls[0][0]));
    expect(url.origin + url.pathname).toBe("https://api.slack.com/apps");
    const manifest = JSON.parse(url.searchParams.get("manifest_json")!) as Manifest;
    expect(manifest.oauth_config.scopes.user).toContain("reactions:read");
    expect(manifest.oauth_config.scopes.bot).toBeUndefined();
    expect(manifest.settings.socket_mode_enabled).toBe(true);
    expect(manifest.settings.event_subscriptions.user_events).toEqual([
      "message.im",
      "message.mpim",
      "reaction_added",
    ]);

    openUrl.mockRejectedValue(new Error("no browser"));
    fireEvent.click(screen.getByRole("button", { name: "Create Slack app" }));
    expect(await screen.findByText("Error: no browser")).toBeVisible();
  });

  it("says when Slack turned the app's events off", async () => {
    answer(account, null, true, true);
    render(<SlackSettings />);
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Slack turned off your Slack app's events"
    );

    cleanup();
    answer(account, null, true, false);
    render(<SlackSettings />);
    expect(await screen.findByText("Connected to Acme as ada")).toBeVisible();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("shows why Slack or Keychain refused, keeping removal at hand", async () => {
    answer(new Error("Slack answered auth.test: token_revoked"));
    render(<SlackSettings />);
    expect(await screen.findByText("Error: Slack answered auth.test: token_revoked")).toBeVisible();
    expect(screen.getByRole("button", { name: "Remove token" })).toBeInTheDocument();
    expect(tokenField()).toHaveAttribute("placeholder", "Saved; enter a new token to replace it");

    cleanup();
    answer(null, new Error("Paste the User OAuth Token, which starts with xoxp-"));
    render(<SlackSettings />);
    fireEvent.change(tokenField(), { target: { value: "xoxb-bot" } });
    fireEvent.click(screen.getByRole("button", { name: "Save token" }));
    expect(
      await screen.findByText("Error: Paste the User OAuth Token, which starts with xoxp-")
    ).toBeVisible();
    expect(tokenField()).toHaveValue("xoxb-bot");
  });

  it("saves and removes the app-level token apart from the user token", async () => {
    answer(account);
    render(<SlackSettings />);
    await waitFor(() => expect(appTokenField()).toHaveAttribute("placeholder", "xapp-…"));
    expect(screen.getByRole("button", { name: "Save app token" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Remove app token" })).not.toBeInTheDocument();

    fireEvent.change(appTokenField(), { target: { value: "xapp-token" } });
    fireEvent.click(screen.getByRole("button", { name: "Save app token" }));

    await waitFor(() =>
      expect(appTokenField()).toHaveAttribute(
        "placeholder",
        "Saved; enter a new token to replace it"
      )
    );
    expect(invoke).toHaveBeenCalledWith("slack_app_token_save", { value: "xapp-token" });
    expect(appTokenField()).toHaveValue("");
    expect(appTokenField()).toHaveAttribute("type", "password");
    expect(screen.getByText("Connected to Acme as ada")).toBeVisible();

    fireEvent.click(screen.getByRole("button", { name: "Remove app token" }));
    await waitFor(() => expect(invoke).toHaveBeenCalledWith("slack_app_token_remove"));
    await waitFor(() => expect(appTokenField()).toHaveAttribute("placeholder", "xapp-…"));
    expect(screen.getByRole("button", { name: "Remove token" })).toBeInTheDocument();
  });

  it("shows why the app-level token was refused, keeping removal at hand", async () => {
    answer(null, null, new Error("Failed to read from keychain: denied"));
    render(<SlackSettings />);
    expect(await screen.findByText("Error: Failed to read from keychain: denied")).toBeVisible();
    expect(screen.getByRole("button", { name: "Remove app token" })).toBeInTheDocument();

    cleanup();
    answer(null, new Error("Slack answered apps.connections.open: invalid_auth"));
    render(<SlackSettings />);
    fireEvent.change(appTokenField(), { target: { value: "xapp-token" } });
    fireEvent.click(screen.getByRole("button", { name: "Save app token" }));
    expect(
      await screen.findByText("Error: Slack answered apps.connections.open: invalid_auth")
    ).toBeVisible();
    expect(appTokenField()).toHaveValue("xapp-token");
  });
});
