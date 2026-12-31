// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { AppState, DEFAULT_STATE } from "../types";
import { presetFor } from "../themes";
import { AgentAlertSettings, DEFAULT_AGENT_ALERTS } from "./agentActivity";
import { dispatchCliBridge } from "./cliBridge";
import { SettingsBridge } from "./cliSettings";
import { OperationError, Operations } from "./operations";
import { defaultInterfacePreferences, InterfacePreferences } from "./preferences";
import { persist } from "./store";
import { enableVault } from "./vault";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn().mockResolvedValue(undefined) }));
vi.mock("./store", () => ({
  persist: vi.fn(),
  loadShowAutomationTasks: vi.fn().mockResolvedValue(true),
}));
vi.mock("./vault", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./vault")>()),
  enableVault: vi.fn(),
}));

let state: AppState;
let preferences: InterfacePreferences;
let settings: SettingsBridge;
let alerts: AgentAlertSettings;
let operations: Operations;

const change = (patch: Partial<InterfacePreferences>) => {
  preferences = { ...preferences, ...patch };
  return Promise.resolve(true);
};

beforeEach(() => {
  localStorage.clear();
  vi.mocked(persist).mockReset().mockResolvedValue(undefined);
  vi.mocked(enableVault).mockReset().mockResolvedValue({ enabled: true, path: "/vault" });
  state = { ...DEFAULT_STATE, shortcutOverrides: undefined };
  preferences = defaultInterfacePreferences();
  alerts = DEFAULT_AGENT_ALERTS;
  operations = new Operations(
    () => state,
    (next) => {
      state = next;
    },
    () => "cursor"
  );
  settings = {
    interfacePreferences: () => preferences,
    updateEditorApp: (editorApp) => change({ editorApp }),
    updateThemeId: (themeId) => change({ themeId }),
    updateCustomColors: (customTheme) => change({ customTheme }),
    updateTypography: (typography) => change({ typography }),
    updateContrast: (contrast) => change({ contrast }),
    updateKeepRunningInBackground: (keepRunningInBackground) => change({ keepRunningInBackground }),
    updateCompactIdleChats: (compactIdleChats) => change({ compactIdleChats }),
    updateSuspendIdleChatsAfterMinutes: (suspendIdleChatsAfterMinutes) =>
      change({ suspendIdleChatsAfterMinutes }),
    updateCloneCheckouts: (cloneCheckouts) => change({ cloneCheckouts }),
    updateAutoShelveInactiveDays: (inactiveDays) =>
      change({ autoShelve: { inactiveDays, since: null } }),
    updateAutoDeleteFinishedDays: (finishedDays) =>
      change({ autoDeleteFinished: { finishedDays, since: null } }),
    updateVault: (vault) => operations.updateVault(vault),
    currentAlerts: () => alerts,
    updateAlerts: (next) => {
      alerts = next;
      return Promise.resolve(true);
    },
  };
});

const call = (method: string, params: Record<string, unknown> = {}, app = { settings }) =>
  dispatchCliBridge(
    operations,
    { id: "r1", version: 1, method: `settings.${method}`, params },
    undefined,
    undefined,
    false,
    undefined,
    app
  );
const set = (key: string, value: unknown, reassign?: boolean) =>
  call("set", { key, value, ...(reassign ? { reassign } : {}) });
const saved = (key: string, value: unknown) => ({ ok: true, data: { key, value } });
const failure = (code: string) => ({ ok: false, error: { code } });

describe("settings", () => {
  it("lists every setting with its value and what it accepts", async () => {
    const listed = await call("list");
    if (!("data" in listed)) throw new Error("The settings were not listed");
    const entries = listed.data as { key: string; value: unknown; accepts: string }[];
    expect(entries.map(({ key }) => key)).toContain("shortcuts");
    expect(entries.every(({ value, accepts }) => value !== undefined && accepts)).toBe(true);
    expect(entries.find(({ key }) => key === "theme")?.value).toBe(preferences.themeId);
  });

  it.each([
    ["editor", "cursor", "cursor"],
    ["theme", "custom", "custom"],
    ["contrast", "120", 120],
    ["keepRunningInBackground", "false", false],
    ["compactIdleChats", "false", false],
    ["suspendIdleChatsAfterMinutes", "15", 15],
    ["suspendIdleChatsAfterMinutes", "null", null],
    ["cloneCheckouts", "false", false],
    ["finishedAfterInactiveDays", "null", null],
    ["deleteFinishedAfterDays", "7", 7],
    ["toolVisibility", "zen", "zen"],
    ["firstPromptTemplate", "Work on {issue.identifier}", "Work on {issue.identifier}"],
  ])("sets %s", async (key, raw, value) => {
    expect(await set(key, raw)).toMatchObject(saved(key, value));
    expect(await call("get", { key })).toMatchObject(saved(key, value));
  });

  it.each([
    ["editor", "notepad"],
    ["theme", "missing"],
    ["contrast", "500"],
    ["contrast", "high"],
    ["keepRunningInBackground", "yes"],
    ["deleteFinishedAfterDays", "0"],
    ["suspendIdleChatsAfterMinutes", "0.5"],
    ["customColors", '{"accent":"red"}'],
    ["customColors", '{"unknown":"#112233"}'],
    ["typography", '{"code":{"size":90}}'],
    ["typography", '{"title":{"size":12}}'],
    ["typography", "13"],
    ["agentAlerts", '{"sounds":{"done":"Missing"}}'],
    ["taskTags", '{"github":{"mode":"some"}}'],
    ["taskTags", '{"github":{"mode":"matching","pattern":"["}}'],
    ["firstPromptTemplate", "{unknown}"],
    ["shortcuts", "{}"],
    ["shortcuts", "[]"],
    ["theme", 3],
  ])("refuses %s %s", async (key, raw) => {
    expect(await set(key, raw)).toMatchObject(failure("invalid_params"));
  });

  it("changes only the given fields of an object", async () => {
    await set("typography", '{"code":{"size":13}}');
    expect(preferences.typography).toEqual({
      ...defaultInterfacePreferences().typography,
      code: { family: "", size: 13 },
    });
    await set("agentAlerts", '{"sounds":{"done":null}}');
    expect(alerts).toEqual({
      ...DEFAULT_AGENT_ALERTS,
      sounds: { ...DEFAULT_AGENT_ALERTS.sounds, done: null },
    });
    await set("customColors", '{"accent":"#112233"}');
    expect(preferences.customTheme).toEqual({
      ...presetFor(preferences.themeId).colors,
      accent: "#112233",
    });
    expect(await set("taskTags", '{"github":{"mode":"all"}}')).toMatchObject(
      saved("taskTags", {
        linear: { mode: "none", pattern: "" },
        github: { mode: "all", pattern: "" },
      })
    );
  });

  it("enables the vault as the app does and keeps its path when disabling it", async () => {
    expect(await set("vault", "true")).toMatchObject(saved("vault", true));
    expect(await set("vault", "false")).toMatchObject(saved("vault", false));
    expect(state.vault).toEqual({ enabled: false, path: "/vault" });
    vi.mocked(enableVault).mockRejectedValue("disk full");
    expect(await set("vault", "true")).toMatchObject(failure("vault_failed"));
  });

  it("changes, reassigns and resets shortcuts", async () => {
    const list = await call("get", { key: "shortcuts" });
    if (!("data" in list)) throw new Error("The shortcuts were not read");
    const initial = (list.data as { value: Record<string, unknown[]> }).value;
    const taken = '{"app.sidebar":[{"key":"p","modifiers":[]}]}';

    expect(await set("shortcuts", taken)).toMatchObject(failure("shortcut_refused"));
    expect(await set("shortcuts", taken, true)).toMatchObject({
      ok: true,
      data: { value: { "app.sidebar": [{ key: "p" }], "app.workspace.add": [] } },
    });
    expect(await set("shortcuts", "null")).toMatchObject(saved("shortcuts", initial));
    expect(await set("shortcuts", '{"missing":null}')).toMatchObject(failure("not_found"));
    vi.spyOn(operations, "updateShortcut").mockRejectedValueOnce(
      new OperationError("save_failed", "disk full")
    );
    expect(await set("shortcuts", taken, true)).toMatchObject(failure("save_failed"));
    vi.spyOn(operations, "updateShortcut").mockRejectedValueOnce("native menu");
    expect(await set("shortcuts", taken, true)).toMatchObject(failure("shortcut_refused"));
  });

  it("reports unknown settings, misplaced options, failed saves and an app still loading", async () => {
    expect(await call("get", { key: "linearApiKey" })).toMatchObject(failure("not_found"));
    expect(await set("theme", "system", true)).toMatchObject(failure("invalid_params"));
    vi.mocked(persist).mockRejectedValue(new Error("disk full"));
    expect(await set("showAutomationTasks", "false")).toMatchObject(failure("save_failed"));
    const setItem = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("storage unavailable");
    });
    expect(await set("toolVisibility", "zen")).toMatchObject(failure("save_failed"));
    expect(await set("taskTags", '{"github":{"mode":"all"}}')).toMatchObject(
      failure("save_failed")
    );
    setItem.mockRestore();
    expect(await call("list", {}, {} as { settings: SettingsBridge })).toMatchObject(
      failure("app_not_ready")
    );
  });
});
