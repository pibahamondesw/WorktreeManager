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
      user_events: [
        "message.channels",
        "message.groups",
        "message.im",
        "message.mpim",
        "reaction_added",
      ],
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
