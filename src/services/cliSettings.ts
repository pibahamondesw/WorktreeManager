import { chooseShowAutomationTasks } from "./showAutomationTasks";
import { loadShowAutomationTasks } from "./store";
import { enableVault } from "./vault";
import { Operations, OperationError } from "./operations";
import { AgentAlertSettings, normalizeAgentAlerts } from "./agentActivity";
import { InterfacePreferences, normalizers } from "./preferences";
import {
  normalizeTaskTagSettings,
  readTaskTagSettings,
  saveTaskTagSettings,
  tagPattern,
  TaskTagSettings,
} from "./taskTags";
import {
  readToolVisibility,
  saveToolVisibility,
} from "../components/chat/toolVisibilityPreference";
import { TOOL_VISIBILITY_OPTIONS } from "../components/chat/toolVisibility";
import { CONTRAST_LIMITS, FONT_SIZE_LIMITS, normalizeContrast, Typography } from "../appearance";
import { bindings, effectiveBindings, Shortcut } from "../shortcuts/catalog";
import { EDITOR_APPS, EditorApp, VaultConfig } from "../types";
import { CUSTOM_THEME_ID, presetFor, SYSTEM_THEME_ID, THEME_COLOR_TOKENS, themes } from "../themes";

type Saved = Promise<boolean>;

/** The interface preferences and the setters the settings screen uses; each resolves to whether it saved. */
export interface InterfaceSettings {
  interfacePreferences: () => InterfacePreferences;
  updateEditorApp: (editor: EditorApp) => Saved;
  updateThemeId: (id: string) => Saved;
  updateCustomColors: (colors: Record<string, string>) => Saved;
  updateTypography: (typography: Typography) => Saved;
  updateContrast: (contrast: number) => Saved;
  updateKeepRunningInBackground: (keepRunning: boolean) => Saved;
  updateCompactIdleChats: (compact: boolean) => Saved;
  updateSuspendIdleChatsAfterMinutes: (minutes: number | null) => Saved;
  updateCloneCheckouts: (clone: boolean) => Saved;
  updateAutoShelveInactiveDays: (days: number | null) => Saved;
  updateAutoDeleteFinishedDays: (days: number | null) => Saved;
}

export interface SettingsBridge extends InterfaceSettings {
  updateVault: (vault: VaultConfig) => Promise<void>;
  currentAlerts: () => AgentAlertSettings;
  updateAlerts: (alerts: AgentAlertSettings) => Saved;
}

interface SettingContext {
  operations: Operations;
  app: SettingsBridge;
  reassign: boolean;
}

interface Setting {
  accepts: string;
  read: (context: SettingContext) => unknown;
  /** Resolves to false when the change applies but could not be saved. */
  write: (raw: string, context: SettingContext) => Promise<boolean | void>;
}

const invalid = (accepts: string) => new OperationError("invalid_params", `Provide ${accepts}.`);

function json(raw: string, accepts: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    throw invalid(accepts);
  }
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);

function merged(current: unknown, patch: unknown): unknown {
  if (!isRecord(current) || !isRecord(patch)) return patch;
  const result = { ...current };
  for (const [key, value] of Object.entries(patch)) result[key] = merged(current[key], value);
  return result;
}

function sameValue(a: unknown, b: unknown): boolean {
  if (!isRecord(a) || !isRecord(b)) return a === b;
  const keys = Object.keys(a);
  return (
    keys.length === Object.keys(b).length &&
    keys.every((key) => Object.hasOwn(b, key) && sameValue(a[key], b[key]))
  );
}

/** Normalizing silently replaces what it does not understand, so a value it changes is refused. */
function strict<T>(value: unknown, normalize: (raw: unknown) => T, accepts: string): T {
  const normalized = normalize(value);
  if (!sameValue(value, normalized)) throw invalid(accepts);
  return normalized;
}

function patched<T>(raw: string, current: T, normalize: (raw: unknown) => T, accepts: string): T {
  const patch = json(raw, accepts);
  if (!isRecord(patch)) throw invalid(accepts);
  return strict(merged(current, patch), normalize, accepts);
}

function choice(
  options: string[],
  read: Setting["read"],
  write: (value: string, context: SettingContext) => Promise<boolean | void>
): Setting {
  const accepts = `one of ${options.join(", ")}`;
  return {
    accepts,
    read,
    write: async (raw, context) => {
      const value = raw.trim();
      if (!options.includes(value)) throw invalid(accepts);
      return write(value, context);
    },
  };
}

function toggle(
  read: Setting["read"],
  write: (value: boolean, context: SettingContext) => Promise<boolean | void>
): Setting {
  return choice(["true", "false"], read, (value, context) => write(value === "true", context));
}

function countOrOff(
  unit: string,
  read: Setting["read"],
  write: (value: number | null, context: SettingContext) => Saved
): Setting {
  const accepts = `a positive number of ${unit}, or null to turn it off`;
  return {
    accepts,
    read,
    write: async (raw, context) => {
      const value = json(raw, accepts);
      if (
        value !== null &&
        !(typeof value === "number" && Number.isSafeInteger(value) && value > 0)
      )
        throw invalid(accepts);
      return write(value, context);
    },
  };
}

const HEX_COLOR = /^#[0-9a-f]{6}$/i;
const COLOR_KEYS = THEME_COLOR_TOKENS.map((token) => token.key);

const customColors = ({ app }: SettingContext) => {
  const { customTheme, themeId } = app.interfacePreferences();
  return customTheme ?? presetFor(themeId).colors;
};

const COLORS_ACCEPT = `an object of #rrggbb colors by ${COLOR_KEYS.join(", ")}; it applies while the theme is custom`;
const FONTS_ACCEPT = `an object with family and size for ${Object.entries(FONT_SIZE_LIMITS)
  .map(([area, { min, max }]) => `${area} (${min}-${max})`)
  .join(", ")}; an empty family is the default font`;
const ALERTS_ACCEPT =
  'an object like {"sounds":{"done":"Ping","waiting":null},"notifications":{"done":true}}, with macOS system sounds or null';
const TAGS_ACCEPT =
  'an object like {"github":{"mode":"matching","pattern":"^risk:"}} for linear and github, with mode none, all or matching and a regular expression';
const CONTRAST_ACCEPT = `a whole number from ${CONTRAST_LIMITS.min} to ${CONTRAST_LIMITS.max}`;
const SHORTCUTS_ACCEPT =
  'an object with one action, like {"action":[{"key":"k","modifiers":["meta"]}]}, with null for its defaults, or null for every default; --reassign takes the keys from the action using them';

const editableBindings = bindings.filter((binding) => binding.editable);

async function writeShortcuts(raw: string, { operations, reassign }: SettingContext) {
  const value = json(raw, SHORTCUTS_ACCEPT);
  if (value === null) return operations.resetShortcuts();
  const entries = isRecord(value) ? Object.entries(value) : [];
  if (entries.length !== 1) throw invalid(SHORTCUTS_ACCEPT);
  const [id, shortcuts] = entries[0];
  if (!editableBindings.some((binding) => binding.id === id))
    throw new OperationError("not_found", `No editable shortcut is called ${id}.`);
  await operations
    .updateShortcut(id, shortcuts as Shortcut[] | null, reassign)
    .catch((error: unknown) => {
      if (error instanceof OperationError) throw error;
      const reason = error instanceof Error ? error.message : String(error);
      throw new OperationError("shortcut_refused", reason);
    });
}

function vaultFailure(error: unknown): never {
  throw new OperationError("vault_failed", String(error));
}

const SETTINGS: Record<string, Setting> = {
  editor: choice(
    EDITOR_APPS.map((editor) => editor.id),
    ({ app }) => app.interfacePreferences().editorApp,
    (value, { app }) => app.updateEditorApp(value as EditorApp)
  ),
  theme: choice(
    [SYSTEM_THEME_ID, CUSTOM_THEME_ID, ...themes.map((theme) => theme.id)],
    ({ app }) => app.interfacePreferences().themeId,
    (value, { app }) => app.updateThemeId(value)
  ),
  customColors: {
    accepts: COLORS_ACCEPT,
    read: customColors,
    write: async (raw, context) => {
      const patch = json(raw, COLORS_ACCEPT);
      const valid =
        isRecord(patch) &&
        Object.entries(patch).every(
          ([key, color]) =>
            COLOR_KEYS.includes(key) && typeof color === "string" && HEX_COLOR.test(color)
        );
      if (!valid) throw invalid(COLORS_ACCEPT);
      return context.app.updateCustomColors({
        ...customColors(context),
        ...(patch as Record<string, string>),
      });
    },
  },
  contrast: {
    accepts: CONTRAST_ACCEPT,
    read: ({ app }) => app.interfacePreferences().contrast,
    write: async (raw, { app }) =>
      app.updateContrast(strict(json(raw, CONTRAST_ACCEPT), normalizeContrast, CONTRAST_ACCEPT)),
  },
  typography: {
    accepts: FONTS_ACCEPT,
    read: ({ app }) => app.interfacePreferences().typography,
    write: async (raw, { app }) =>
      app.updateTypography(
        patched(raw, app.interfacePreferences().typography, normalizers.typography, FONTS_ACCEPT)
      ),
  },
  keepRunningInBackground: toggle(
    ({ app }) => app.interfacePreferences().keepRunningInBackground,
    (value, { app }) => app.updateKeepRunningInBackground(value)
  ),
  compactIdleChats: toggle(
    ({ app }) => app.interfacePreferences().compactIdleChats,
    (value, { app }) => app.updateCompactIdleChats(value)
  ),
  suspendIdleChatsAfterMinutes: countOrOff(
    "minutes",
    ({ app }) => app.interfacePreferences().suspendIdleChatsAfterMinutes,
    (value, { app }) => app.updateSuspendIdleChatsAfterMinutes(value)
  ),
  cloneCheckouts: toggle(
    ({ app }) => app.interfacePreferences().cloneCheckouts,
    (value, { app }) => app.updateCloneCheckouts(value)
  ),
  finishedAfterInactiveDays: countOrOff(
    "days",
    ({ app }) => app.interfacePreferences().autoShelve.inactiveDays,
    (value, { app }) => app.updateAutoShelveInactiveDays(value)
  ),
  deleteFinishedAfterDays: countOrOff(
    "days",
    ({ app }) => app.interfacePreferences().autoDeleteFinished.finishedDays,
    (value, { app }) => app.updateAutoDeleteFinishedDays(value)
  ),
  agentAlerts: {
    accepts: ALERTS_ACCEPT,
    read: ({ app }) => app.currentAlerts(),
    write: async (raw, { app }) =>
      app.updateAlerts(patched(raw, app.currentAlerts(), normalizeAgentAlerts, ALERTS_ACCEPT)),
  },
  showAutomationTasks: toggle(() => loadShowAutomationTasks(), chooseShowAutomationTasks),
  toolVisibility: choice(
    TOOL_VISIBILITY_OPTIONS.map((option) => option.id),
    readToolVisibility,
    async (value) => saveToolVisibility(value as (typeof TOOL_VISIBILITY_OPTIONS)[number]["id"])
  ),
  taskTags: {
    accepts: TAGS_ACCEPT,
    read: readTaskTagSettings,
    write: async (raw) => {
      const settings: TaskTagSettings = patched(
        raw,
        readTaskTagSettings(),
        normalizeTaskTagSettings,
        TAGS_ACCEPT
      );
      if ([settings.linear, settings.github].some(({ pattern }) => tagPattern(pattern) === null))
        throw invalid(TAGS_ACCEPT);
      return saveTaskTagSettings(settings);
    },
  },
  firstPromptTemplate: {
    accepts: "the text new conversations start with, empty for none",
    read: ({ operations }) => operations.getState().firstPromptTemplate ?? "",
    write: (raw, { operations }) => operations.updateFirstPromptTemplate(raw),
  },
  vault: toggle(
    ({ operations }) => operations.getState().vault.enabled,
    async (enabled, { operations, app }) => {
      const { path } = operations.getState().vault;
      await app.updateVault(
        enabled ? await enableVault(path).catch(vaultFailure) : { enabled: false, path }
      );
    }
  ),
  shortcuts: {
    accepts: SHORTCUTS_ACCEPT,
    read: ({ operations }) => {
      const overrides = operations.getState().shortcutOverrides ?? {};
      return Object.fromEntries(
        editableBindings.map((binding) => [binding.id, effectiveBindings(binding, overrides)])
      );
    },
    write: writeShortcuts,
  },
};

function settingContext(
  operations: Operations,
  app: SettingsBridge | undefined,
  reassign = false
): SettingContext {
  if (!app) throw new OperationError("app_not_ready", "The settings are still loading.");
  return { operations, app, reassign };
}

function settingNamed(key: string): Setting {
  if (!Object.hasOwn(SETTINGS, key))
    throw new OperationError(
      "not_found",
      `No setting is called ${key}. There are ${Object.keys(SETTINGS).join(", ")}.`
    );
  return SETTINGS[key];
}

export function listSettings(operations: Operations, app: SettingsBridge | undefined) {
  const context = settingContext(operations, app);
  return Promise.all(
    Object.entries(SETTINGS).map(async ([key, { accepts, read }]) => ({
      key,
      value: await read(context),
      accepts,
    }))
  );
}

export async function readSetting(
  operations: Operations,
  app: SettingsBridge | undefined,
  key: string
) {
  return { key, value: await settingNamed(key).read(settingContext(operations, app)) };
}

export async function writeSetting(
  operations: Operations,
  app: SettingsBridge | undefined,
  { key, value, reassign }: { key: string; value: unknown; reassign: boolean }
) {
  const context = settingContext(operations, app, reassign);
  const setting = settingNamed(key);
  if (typeof value !== "string") throw invalid(setting.accepts);
  if (reassign && key !== "shortcuts")
    throw new OperationError("invalid_params", "--reassign only applies to shortcuts.");
  if ((await setting.write(value, context)) === false)
    throw new OperationError(
      "save_failed",
      "The setting could not be saved. Check the app and retry explicitly."
    );
  return readSetting(operations, app, key);
}
