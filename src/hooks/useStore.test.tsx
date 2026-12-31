// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { useStore } from "./useStore";
import { presetFor } from "../themes";
import { DEFAULT_STATE } from "../types";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn().mockResolvedValue(undefined) }));
vi.mock("../services/store", () => ({
  loadState: vi.fn(),
  restoreKeychainSecrets: vi.fn(),
  loadEditorApp: vi.fn().mockResolvedValue("cursor"),
  loadThemeId: vi.fn().mockResolvedValue("default"),
  loadCustomColors: vi.fn().mockResolvedValue(null),
  loadTypography: vi.fn().mockResolvedValue({
    ui: { family: "", size: 16 },
    chat: { family: "", size: 14 },
    code: { family: "Fira Code", size: 12 },
    terminal: { family: "", size: 12 },
  }),
  loadContrast: vi.fn().mockResolvedValue(120),
  loadSidebarCollapsed: vi.fn().mockResolvedValue(false),
  loadKeepRunningInBackground: vi.fn().mockResolvedValue(true),
  loadCompactIdleChats: vi.fn().mockResolvedValue(true),
  loadSuspendIdleChatsAfterMinutes: vi.fn().mockResolvedValue(60),
  loadCloneCheckouts: vi.fn().mockResolvedValue(true),
  loadAutoShelve: vi.fn().mockResolvedValue({ inactiveDays: 30, since: null }),
  loadAutoDeleteFinished: vi.fn().mockResolvedValue({ finishedDays: null, since: null }),
  loadAgentViews: vi.fn().mockResolvedValue({ claude: "chat", codex: "chat" }),
  persist: vi.fn().mockResolvedValue(undefined),
}));

import { loadAutoShelve, loadState, persist } from "../services/store";

const workspaces = [
  { id: "a", name: "A", repos: [] },
  { id: "b", name: "B", repos: [] },
];

beforeEach(() => {
  vi.mocked(loadState).mockResolvedValue({
    ...DEFAULT_STATE,
    setup: { ...DEFAULT_STATE.setup, isComplete: true },
    workspaces,
    selectedWorkspaceId: "a",
  });
});
afterEach(cleanup);

describe("useStore workspace switching", () => {
  it("starts with VS Code embedded and restores an existing editor preference", async () => {
    const { result } = renderHook(() => useStore());

    expect(result.current.editorApp).toBe("vscode-web");
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(result.current.editorApp).toBe("cursor");
  });

  it("publishes CLI changes to React only after persistence and restores them on load", async () => {
    const { result, unmount } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    let saved!: () => void;
    vi.mocked(persist).mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          saved = resolve;
        })
    );
    let writing!: Promise<void>;
    act(() => {
      writing = result.current.operations.change(() => ({
        tasks: [
          {
            id: "cli-task",
            workspaceId: "a",
            branchName: "feature",
            members: [],
            createdAt: "2026-09-11",
          },
        ],
      }));
    });
    await waitFor(() => expect(saved).toBeTypeOf("function"));
    expect(result.current.state.tasks).toEqual([]);
    await act(async () => {
      saved();
      await writing;
    });
    expect(result.current.selectedTasks[0].id).toBe("cli-task");
    vi.mocked(loadState).mockResolvedValue(result.current.state);
    unmount();
    const reloaded = renderHook(() => useStore());
    await waitFor(() => expect(reloaded.result.current.loading).toBe(false));
    expect(reloaded.result.current.selectedTasks[0].id).toBe("cli-task");
  });

  it("stops showing skeletons when returning to a loaded workspace before the other one finished", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));

    act(() => result.current.clearWorkspaceSwitching("a"));
    expect(result.current.workspaceSwitching).toBe(false);

    act(() => result.current.selectWorkspace("b"));
    expect(result.current.workspaceSwitching).toBe(true);

    act(() => result.current.selectWorkspace("a"));
    expect(result.current.workspaceSwitching).toBe(false);
  });
});

describe("useStore preferences", () => {
  it("starts counting inactivity on the first load after the update", async () => {
    vi.mocked(persist).mockClear();
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.autoShelve.since).not.toBeNull());
    expect(result.current.autoShelve.inactiveDays).toBe(30);
    expect(vi.mocked(persist).mock.calls.flat(2)).toContainEqual([
      "autoShelve",
      { inactiveDays: 30, since: result.current.autoShelve.since },
    ]);
  });

  it("keeps when inactivity started counting once it is saved", async () => {
    const since = "2026-11-01T00:00:00.000Z";
    vi.mocked(loadAutoShelve).mockResolvedValueOnce({ inactiveDays: 30, since });
    vi.mocked(persist).mockClear();
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    expect(result.current.autoShelve.since).toBe(since);
    expect(JSON.stringify(vi.mocked(persist).mock.calls)).not.toContain("autoShelve");
  });

  it("restarts the inactivity count when the number of days changes", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    const before = Date.now();
    await act(async () => result.current.updateAutoShelveInactiveDays(null));
    expect(result.current.autoShelve.inactiveDays).toBeNull();
    expect(Date.parse(result.current.autoShelve.since!)).toBeGreaterThanOrEqual(before);
  });

  it("starts counting time in Finished when the deletion rule changes", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    const before = Date.now();
    await act(async () => result.current.updateAutoDeleteFinishedDays(14));
    expect(result.current.autoDeleteFinished.finishedDays).toBe(14);
    expect(Date.parse(result.current.autoDeleteFinished.since!)).toBeGreaterThanOrEqual(before);
  });

  it("restores the sidebar and shows a banner when saving fails", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    vi.mocked(persist).mockRejectedValueOnce(new Error("disk full"));

    await act(async () => result.current.toggleSidebarCollapsed());

    expect(result.current.sidebarCollapsed).toBe(false);
    expect(result.current.persistError).toBe("Failed to save sidebar preference");
    act(() => result.current.dismissPersistError());
    expect(result.current.persistError).toBeNull();
  });

  it("saves the first custom theme and its seeded colors in one batch", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));

    await act(async () => result.current.updateThemeId("custom"));

    const colors = presetFor("default").colors;
    expect(persist).toHaveBeenLastCalledWith([
      ["themeId", "custom"],
      ["customTheme", colors],
    ]);
    expect(result.current.themeId).toBe("custom");
    expect(result.current.customColors).toEqual(colors);
    expect(document.documentElement.style.getPropertyValue("--color-accent")).toBe(colors.accent);
  });

  it("reflects consecutive color edits immediately while the first save is pending", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    await act(async () => result.current.updateThemeId("custom"));
    let finishSave!: () => void;
    vi.mocked(persist).mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          finishSave = resolve;
        })
    );
    const writes: Promise<boolean>[] = [];

    act(() => {
      writes.push(
        result.current.updateCustomColors({ ...result.current.customColors, accent: "#112233" })
      );
    });
    await waitFor(() => expect(finishSave).toBeTypeOf("function"));
    act(() => {
      writes.push(
        result.current.updateCustomColors({
          ...result.current.customColors,
          "bg-primary": "#223344",
        })
      );
    });
    expect(result.current.customColors?.["bg-primary"]).toBe("#223344");
    act(() => {
      writes.push(
        result.current.updateCustomColors({ ...result.current.customColors, success: "#334455" })
      );
    });
    expect(result.current.customColors?.success).toBe("#334455");

    await act(async () => {
      finishSave();
      await Promise.all(writes);
    });

    expect(result.current.customColors).toMatchObject({
      accent: "#112233",
      "bg-primary": "#223344",
      success: "#334455",
    });
    expect(persist).toHaveBeenLastCalledWith([["customTheme", result.current.customColors]]);
  });

  it("applies the saved typography and contrast, and saves changes to them", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    const root = document.documentElement.style;
    const colors = presetFor("default").colors;
    expect(root.getPropertyValue("--font-code")).toBe('"Fira Code", Menlo, Monaco, monospace');
    expect(root.getPropertyValue("--color-text-muted")).toBe(
      `color-mix(in srgb, ${colors["text-muted"]} 80%, ${colors["text-primary"]})`
    );

    const typography = { ...result.current.typography, chat: { family: "Inter", size: 16 } };
    await act(async () => result.current.updateTypography(typography));
    expect(persist).toHaveBeenLastCalledWith([["typography", typography]]);
    expect(root.getPropertyValue("--font-size-chat")).toBe("calc(16px * var(--ui-zoom))");

    await act(async () => result.current.updateContrast(100));
    expect(persist).toHaveBeenLastCalledWith([["contrast", 100]]);
    expect(root.getPropertyValue("--color-text-muted")).toBe(colors["text-muted"]);
  });

  it("restores the rendered theme and colors when the batch fails", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    await act(async () => result.current.updateThemeId("ocean"));
    vi.mocked(persist).mockRejectedValueOnce(new Error("disk full"));

    await act(async () => result.current.updateThemeId("custom"));

    expect(result.current.themeId).toBe("ocean");
    expect(result.current.customColors).toBeNull();
    expect(document.documentElement.style.getPropertyValue("--color-accent")).toBe(
      presetFor("ocean").colors.accent
    );
    expect(result.current.persistError).toBe("Failed to save theme preference");
  });
});

describe("useStore workspace order", () => {
  it("moves a workspace to another's place and ignores places that do not exist", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    const order = () => result.current.state.workspaces.map(({ id }) => id);

    act(() => result.current.reorderWorkspaces(0, 5));
    act(() => result.current.reorderWorkspaces(1, 0));
    await waitFor(() => expect(order()).toEqual(["b", "a"]));

    vi.mocked(persist).mockRejectedValueOnce(new Error("disk full"));
    act(() => result.current.reorderWorkspaces(1, 0));
    await waitFor(() => expect(result.current.persistError).toMatch("Could not save"));
    expect(order()).toEqual(["b", "a"]);
  });
});

describe("interface settings for the CLI", () => {
  it("read and change the same preferences as the settings screen", async () => {
    const { result } = renderHook(() => useStore());
    await waitFor(() => expect(result.current.loading).toBe(false));
    const settings = result.current.interfaceSettings;

    await act(async () => expect(await settings.updateContrast(110)).toBe(true));
    expect(result.current.contrast).toBe(110);
    expect(settings.interfacePreferences().contrast).toBe(110);

    vi.mocked(persist).mockRejectedValueOnce(new Error("disk full"));
    await act(async () => expect(await settings.updateContrast(90)).toBe(false));
    expect(settings.interfacePreferences().contrast).toBe(110);
  });
});
