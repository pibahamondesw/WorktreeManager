import { invoke } from "@tauri-apps/api/core";

export interface SlackAccount {
  url: string;
  team: string;
  user: string;
  userId: string;
}

/** `null` when no token is saved. */
export const slackAccount = () => invoke<SlackAccount | null>("slack_account");

/** Slack checks the token before it is saved. */
export const saveSlackToken = (value: string) =>
  invoke<SlackAccount>("slack_token_save", { value });

export const removeSlackToken = () => invoke<void>("slack_token_remove");

export const slackAppTokenSaved = () => invoke<boolean>("slack_app_token_saved");

/** Slack checks the token opens a socket before it is saved. */
export const saveSlackAppToken = (value: string) => invoke<void>("slack_app_token_save", { value });

export const removeSlackAppToken = () => invoke<void>("slack_app_token_remove");

export const slackEventsOff = () => invoke<boolean>("slack_events_off");

/** Emitted with whether Slack turned off the app's events each time that changes. */
export const SLACK_EVENTS_OFF_EVENT = "slack-events-off";

/**
 * Events the socket brings. Slack turns off the events of an app that receives over 1,000 an hour
 * while most deliveries fail, as they do while the app is closed, so channel messages and mentions
 * are polled instead.
 */
const SLACK_USER_EVENTS = ["message.im", "message.mpim", "reaction_added"];

/**
 * User scopes only, no bot: the token sees what its owner sees. Slack leaves Enable Events off in
 * Event Subscriptions whatever the manifest says, so the owner turns it on for the socket.
 */
const SLACK_APP_MANIFEST = {
  display_information: {
    name: "WorktreeManager",
    description: "Starts WorktreeManager automations from your Slack activity.",
  },
  oauth_config: {
    scopes: {
      user: [
        "channels:history",
        "channels:read",
        "groups:history",
        "groups:read",
        "im:history",
        "im:read",
        "mpim:history",
        "mpim:read",
        "reactions:read",
        "search:read",
        "users:read",
      ],
    },
  },
  settings: {
    event_subscriptions: {
      user_events: SLACK_USER_EVENTS,
    },
    org_deploy_enabled: false,
    socket_mode_enabled: true,
    token_rotation_enabled: false,
  },
};

export const slackAppCreationUrl = () =>
  `https://api.slack.com/apps?new_app=1&manifest_json=${encodeURIComponent(
    JSON.stringify(SLACK_APP_MANIFEST)
  )}`;
