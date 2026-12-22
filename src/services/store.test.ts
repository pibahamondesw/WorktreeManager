import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from "vitest";
import { EDITOR_APPS } from "../types";
import { taskSurfaceFor } from "../embedded/taskSurface";

const STORE = "store.json";
const SIDECAR = "store.backup-preMultiRepo.json";

// In-memory stands-in for the two things loadState talks to. `files` holds the open store
// handles and `savedPaths` records which were actually flushed, so a test can tell an
// untouched sidecar from one created empty. `keychain` doubles as a fault injector: the
// readable/writable flags simulate a denied authorization prompt.
const { files, savedPaths, keychain, disk } = vi.hoisted(() => ({
  disk: { failNextSave: false },
  files: new Map<string, Map<string, unknown>>(),
  savedPaths: new Set<string>(),
  keychain: { value: null as string | null, readable: true, writable: true },
}));

vi.mock("@tauri-apps/plugin-store", () => ({
  load: async (path: string) => {
    if (!files.has(path)) files.set(path, new Map());
    const data = files.get(path)!;
    return {
      get: async (key: string) => data.get(key),
      set: async (key: string, value: unknown) => void data.set(key, value),
      delete: async (key: string) => data.delete(key),
      clear: async () => data.clear(),
      keys: async () => [...data.keys()],
      save: async () => {
        if (disk.failNextSave) {
          disk.failNextSave = false;
          throw new Error("disk full");
        }
        savedPaths.add(path);
      },
    };
  },
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "keychain_get") {
      if (!keychain.readable) throw new Error("authorization denied");
      return keychain.value;
    }
    if (cmd === "keychain_set") {
      if (!keychain.writable) throw new Error("authorization denied");
      keychain.value = args!.value as string;
      return undefined;
    }
    throw new Error(`unexpected command: ${cmd}`);
  },
}));

function seed(path: string, contents: Record<string, unknown>): void {
  files.set(path, new Map(Object.entries(contents)));
}

function read(path: string): Record<string, unknown> {
  return Object.fromEntries(files.get(path) ?? new Map<string, unknown>());
}

function storedSecrets(): unknown {
  return JSON.parse(keychain.value!);
}

/** Re-imports the module so its cached store handle and secrets are rebuilt per test. */
async function loadModule() {
  vi.resetModules();
  return await import("./store");
}

async function loadState() {
  return (await loadModule()).loadState();
}

const workspace = {
  id: "w1",
  name: "api",
  linearApiKey: "lin_live",
  linearOrgUrlKey: null,
  repos: [{ id: "r1", name: "api", localPath: "/a", worktreeBasePath: "/wt/a" }],
};

let loggedErrors: MockInstance<typeof console.error>;

beforeEach(() => {
  loggedErrors = vi.spyOn(console, "error").mockImplementation(() => {});
  disk.failNextSave = false;
  files.clear();
  savedPaths.clear();
  keychain.value = null;
  keychain.readable = true;
  keychain.writable = true;
});

afterEach(() => {
  loggedErrors.mockRestore();
});

describe("loadState v2 → v4 migration", () => {
  function seedV2(): void {
    seed(STORE, {
      schemaVersion: 2,
      setup: { linearApiKey: "lin_live", isComplete: true, githubToken: "github_pat_dead" },
      vault: { enabled: false, path: null },
      workspaces: [workspace],
      tasks: [],
      selectedWorkspaceId: "w1",
      // pre-multi-repo leftovers the migration is meant to clear
      repos: [{ id: "r1", name: "api", localPath: "/a", linearApiKey: "lin_stale" }],
      worktrees: [{ id: "wt1", repoId: "r1", path: "/wt/a/x" }],
      selectedRepoId: "r1",
    });
    seed(SIDECAR, {
      repos: [{ id: "r1", linearApiKey: "lin_stale" }],
      setup: { linearApiKey: "lin_live", githubToken: "github_pat_dead" },
    });
  }

  it("takes the orphaned GitHub token off disk", async () => {
    seedV2();

    await loadState();

    expect(JSON.stringify(read(STORE))).not.toContain("github_pat_dead");
  });

  it("keeps the orphaned GitHub token out of the returned state", async () => {
    seedV2();

    const state = await loadState();

    expect(state.setup).toEqual({ linearApiKey: "lin_live", isComplete: true });
  });

  it("deletes the pre-multi-repo keys and their stale Linear copies", async () => {
    seedV2();

    await loadState();

    const stored = read(STORE);
    expect(stored).not.toHaveProperty("repos");
    expect(stored).not.toHaveProperty("worktrees");
    expect(stored).not.toHaveProperty("selectedRepoId");
    expect(JSON.stringify(stored)).not.toContain("lin_stale");
  });

  it("empties the backup sidecar", async () => {
    seedV2();

    await loadState();

    expect(read(SIDECAR)).toEqual({});
  });

  it("leaves an absent sidecar absent rather than writing an empty one", async () => {
    seedV2();
    files.delete(SIDECAR);

    await loadState();

    expect(savedPaths.has(SIDECAR)).toBe(false);
  });

  it("moves every Linear key into the keychain and none is left in the file", async () => {
    seedV2();

    await loadState();

    expect(storedSecrets()).toEqual({ setup: "lin_live", workspaces: { w1: "lin_live" } });
    expect(JSON.stringify(read(STORE))).not.toContain("lin_live");
    expect(read(STORE).schemaVersion).toBe(4);
  });

  it("still hands the keys back to the app in memory", async () => {
    seedV2();

    const state = await loadState();

    expect(state.setup.linearApiKey).toBe("lin_live");
    expect(state.workspaces).toEqual([workspace]);
    expect(state.selectedWorkspaceId).toBe("w1");
  });
});

describe("loadState when the keychain refuses", () => {
  function seedV3(): void {
    seed(STORE, {
      schemaVersion: 3,
      setup: { linearApiKey: "lin_live", isComplete: true },
      vault: { enabled: false, path: null },
      workspaces: [workspace],
      tasks: [],
      selectedWorkspaceId: "w1",
    });
  }

  it("leaves the keys in the file rather than stranding them", async () => {
    seedV3();
    keychain.writable = false;

    await loadState();

    const stored = read(STORE);
    expect(JSON.stringify(stored)).toContain("lin_live");
    expect(stored.schemaVersion).toBe(3);
  });

  it("keeps the app usable while the move is deferred", async () => {
    seedV3();
    keychain.writable = false;

    const state = await loadState();

    expect(state.setup.linearApiKey).toBe("lin_live");
    expect(state.workspaces[0].linearApiKey).toBe("lin_live");
  });

  it("does not strip the file when the write cannot be verified", async () => {
    seedV3();
    keychain.readable = false; // write lands, read-back fails

    await loadState();

    expect(JSON.stringify(read(STORE))).toContain("lin_live");
    expect(read(STORE).schemaVersion).toBe(3);
  });
});

describe("loadState when the keychain refuses mid-migration", () => {
  function seedV2(): void {
    seed(STORE, {
      schemaVersion: 2,
      setup: { linearApiKey: "lin_live", isComplete: true, githubToken: "github_pat_dead" },
      vault: { enabled: false, path: null },
      workspaces: [workspace],
      tasks: [],
      selectedWorkspaceId: "w1",
      repos: [{ id: "r1", name: "api", localPath: "/a", linearApiKey: "lin_stale" }],
    });
  }

  it("comes up rather than failing the load outright", async () => {
    seedV2();
    keychain.writable = false;

    const state = await loadState();

    expect(state.setup.linearApiKey).toBe("lin_live");
    expect(state.workspaces[0].linearApiKey).toBe("lin_live");
  });

  it("leaves the version unbumped so the move retries next launch", async () => {
    seedV2();
    keychain.writable = false;

    await loadState();

    expect(read(STORE).schemaVersion).toBe(2);
  });
});

describe("persist when the keychain could not be read", () => {
  function seedV4(): void {
    seed(STORE, {
      schemaVersion: 4,
      setup: { linearApiKey: null, isComplete: true },
      vault: { enabled: false, path: null },
      workspaces: [{ ...workspace, linearApiKey: null }],
      tasks: [],
      selectedWorkspaceId: "w1",
    });
    keychain.value = JSON.stringify({ setup: "lin_live", workspaces: { w1: "lin_ws" } });
  }

  it("refuses the write rather than replacing keys it never saw", async () => {
    seedV4();
    keychain.readable = false;
    const store = await loadModule();
    await store.loadState();

    await expect(store.persist([["workspaces", []]])).rejects.toThrow(/refusing to overwrite/);
    expect(loggedErrors).toHaveBeenCalledWith(
      "[persist] failed for keys",
      ["workspaces"],
      expect.any(Error)
    );
  });

  it("leaves the stored bundle intact for the next authorized launch", async () => {
    seedV4();
    keychain.readable = false;
    const before = keychain.value;
    const store = await loadModule();
    await store.loadState();

    await store.persist([["workspaces", []]]).catch(() => {});

    expect(keychain.value).toBe(before);
  });

  it("still writes when the keychain is readable and merely empty", async () => {
    seedV4();
    keychain.value = null;
    const store = await loadModule();
    await store.loadState();

    await store.persist([["workspaces", []]]);

    expect(storedSecrets()).toEqual({ setup: null, workspaces: {} });
  });
});

describe("loadState on an already-migrated store", () => {
  function seedV4(): void {
    seed(STORE, {
      schemaVersion: 4,
      setup: { linearApiKey: null, isComplete: true },
      vault: { enabled: false, path: null },
      workspaces: [{ ...workspace, linearApiKey: null }],
      tasks: [],
      selectedWorkspaceId: "w1",
    });
    keychain.value = JSON.stringify({ setup: "lin_live", workspaces: { w1: "lin_ws" } });
  }

  it("does not rewrite the store", async () => {
    seedV4();

    await loadState();

    expect(savedPaths.has(STORE)).toBe(false);
  });

  it("restores the keys from the keychain", async () => {
    seedV4();

    const state = await loadState();

    expect(state.setup.linearApiKey).toBe("lin_live");
    expect(state.workspaces[0].linearApiKey).toBe("lin_ws");
  });

  it("writes the keychain only when a key changes", async () => {
    seedV4();
    const store = await loadModule();
    const { workspaces } = await store.loadState();
    keychain.writable = false;
    const renamed = workspaces.map((workspace) => ({ ...workspace, name: "renamed" }));
    await store.persist([["workspaces", renamed]]);
    expect(read(STORE).workspaces).toMatchObject([{ name: "renamed" }]);

    const rotated = workspaces.map((workspace) => ({ ...workspace, linearApiKey: "lin_new" }));
    await expect(store.persist([["workspaces", rotated]])).rejects.toThrow("authorization denied");
    keychain.writable = true;
    await store.persist([["workspaces", rotated]]);
    expect(storedSecrets()).toEqual({ setup: "lin_live", workspaces: { w1: "lin_new" } });
  });

  it("restores credentials on retry and allows subsequent saves", async () => {
    seedV4();
    keychain.readable = false;
    const store = await loadModule();
    const state = await store.loadState();
    await expect(store.restoreKeychainSecrets(() => state)).rejects.toThrow("authorization denied");
    keychain.readable = true;
    const restored = await store.restoreKeychainSecrets(() => ({
      ...state,
      workspaces: state.workspaces.map((workspace) => ({ ...workspace, name: "renamed" })),
    }));
    expect(restored.workspaces[0].name).toBe("renamed");
    expect(restored.workspaces[0].linearApiKey).toBe("lin_ws");
    await store.persist([["workspaces", restored.workspaces]]);
    expect(storedSecrets()).toMatchObject({ workspaces: { w1: "lin_ws" } });
  });

  it("comes up without keys, not broken, when the keychain cannot be read", async () => {
    seedV4();
    keychain.readable = false;

    const onKeychainError = vi.fn();
    const state = await (await loadModule()).loadState(onKeychainError);

    expect(onKeychainError).toHaveBeenCalledWith("Error: authorization denied");
    expect(state.setup.linearApiKey).toBeNull();
    expect(state.workspaces[0].linearApiKey).toBeNull();
    expect(state.workspaces[0].name).toBe("api");
    expect(savedPaths.has(STORE)).toBe(false);
  });
});

describe("loadState v0 → v4 migration", () => {
  function seedV0(): void {
    seed(STORE, {
      setup: { linearApiKey: "lin_live", isComplete: true, githubToken: "github_pat_dead" },
      repos: [{ id: "r1", name: "api", localPath: "/a", worktreeBasePath: "/wt/a" }],
      worktrees: [{ id: "wt1", repoId: "r1", branchName: "feat/x", path: "/wt/a/x" }],
      selectedRepoId: "r1",
    });
  }

  it("lands on v4 with the legacy keys already gone", async () => {
    seedV0();

    await loadState();

    const stored = read(STORE);
    expect(stored.schemaVersion).toBe(4);
    expect(stored).not.toHaveProperty("repos");
    expect(stored).not.toHaveProperty("worktrees");
    expect(stored).not.toHaveProperty("selectedRepoId");
  });

  it("carries the Linear key onto the migrated workspace and into the keychain", async () => {
    seedV0();

    const state = await loadState();

    expect(state.workspaces).toHaveLength(1);
    expect(state.workspaces[0].linearApiKey).toBe("lin_live");
    expect(state.setup).toEqual({ linearApiKey: "lin_live", isComplete: true });
    expect(storedSecrets()).toEqual({ setup: "lin_live", workspaces: { r1: "lin_live" } });
    expect(JSON.stringify(read(STORE))).not.toContain("lin_live");
  });

  it("writes a credential-free backup sidecar", async () => {
    seedV0();

    await loadState();

    const sidecar = read(SIDECAR);
    expect(sidecar.repos).toEqual([
      { id: "r1", name: "api", localPath: "/a", worktreeBasePath: "/wt/a" },
    ]);
    expect(sidecar.worktrees).toHaveLength(1);
    expect(JSON.stringify(sidecar)).not.toContain("lin_live");
    expect(JSON.stringify(sidecar)).not.toContain("github_pat_dead");
  });
});

describe("failed store writes", () => {
  it("restores cached values and credentials so a later save cannot flush a failed deletion", async () => {
    seed(STORE, {
      schemaVersion: 4,
      setup: { isComplete: true },
      workspaces: [{ ...workspace, linearApiKey: undefined }],
      tasks: [],
      vault: { enabled: false, path: null },
    });
    keychain.value = JSON.stringify({ setup: null, workspaces: { w1: "workspace-secret" } });
    const module = await loadModule();
    const original = await module.loadState();
    disk.failNextSave = true;
    await expect(
      module.persist([
        ["workspaces", []],
        ["selectedWorkspaceId", null],
      ])
    ).rejects.toThrow("disk full");
    expect(read(STORE).workspaces).toHaveLength(1);
    expect(storedSecrets()).toMatchObject({ workspaces: { w1: "workspace-secret" } });
    await module.persist([["themeId", "ocean"]]);
    expect(read(STORE).workspaces).toHaveLength(1);
    expect((await module.loadState()).workspaces[0].linearApiKey).toBe(
      original.workspaces[0].linearApiKey
    );
  });
});

describe("loadEditorApp", () => {
  it.each([undefined, null, "unknown-editor"])(
    "defaults to VS Code embedded when the saved editor is %s",
    async (editorApp) => {
      seed(STORE, { editorApp });

      expect(await (await loadModule()).loadEditorApp()).toBe("vscode-web");
    }
  );

  it.each([
    { editorApp: "vscode", expected: "vscode-web", kind: "editor" },
    { editorApp: "vscode-claude", expected: "vscode-web", kind: "editor" },
  ])("migrates $editorApp to an embedded task surface", async ({ editorApp, expected, kind }) => {
    seed(STORE, { editorApp });
    const module = await loadModule();

    const editor = await module.loadEditorApp();

    expect(editor).toBe(expected);
    expect(taskSurfaceFor(editor)).toEqual({ kind });
    expect(await module.loadEditorApp()).toBe(editor);
  });

  it.each(EDITOR_APPS)("preserves the saved $id editor", async ({ id }) => {
    seed(STORE, { editorApp: id });

    expect(await (await loadModule()).loadEditorApp()).toBe(id);
  });
});

describe("loadAgentViews", () => {
  it("keeps only valid remembered views, including agents outside the catalog", async () => {
    seed(STORE, { agentViews: { claude: "terminal", codex: "bogus", gemini: "terminal" } });
    expect(await (await loadModule()).loadAgentViews()).toEqual({
      claude: "terminal",
      gemini: "terminal",
    });
    seed(STORE, {});
    expect(await (await loadModule()).loadAgentViews()).toEqual({});
  });

  it.each(["opencode-web", "opencode"])(
    "moves the %s editor to the OpenCode agent in its remembered view",
    async (editorApp) => {
      seed(STORE, { editorApp, agentViews: { opencode: "terminal" } });
      const module = await loadModule();

      const editor = await module.loadEditorApp();

      expect(editor).toBe("opencode");
      expect(taskSurfaceFor(editor, await module.loadAgentViews())).toEqual({
        kind: "terminal",
        agent: "opencode",
      });
    }
  );

  it("maps the retired chat editor ids back to their agents", async () => {
    seed(STORE, { editorApp: "codex-chat" });
    expect(await (await loadModule()).loadEditorApp()).toBe("codex");
  });
});

describe("invalid persisted data", () => {
  it.each([
    { schemaVersion: 2, workspaces: [{ ...workspace, linearApiKey: { token: "secret" } }] },
    { schemaVersion: 2, workspaces: [workspace], tasks: [{ id: "t1" }] },
    { schemaVersion: 0, repos: [{ id: "r1", linearApiKey: 42 }] },
    { schemaVersion: 0, repos: [{ id: "r1" }], worktrees: [{ id: "t1", repoId: 42 }] },
  ])(
    "leaves disk and credentials untouched on validation failure: $schemaVersion",
    async (data) => {
      const contents = { setup: { linearApiKey: "lin_keep", isComplete: true }, ...data };
      seed(STORE, contents);
      seed(SIDECAR, { existing: "keep" });
      keychain.value = JSON.stringify({ setup: "keychain-keep", workspaces: {} });
      const secretsBeforeLoad = keychain.value;

      await expect(loadState()).rejects.toThrow();

      expect(read(STORE)).toEqual(contents);
      expect(read(SIDECAR)).toEqual({ existing: "keep" });
      expect(keychain.value).toBe(secretsBeforeLoad);
      expect(savedPaths.size).toBe(0);
    }
  );
});

describe("shortcut configuration", () => {
  it("loads missing overrides as defaults without persisting a catalog", async () => {
    seed(STORE, {
      schemaVersion: 4,
      setup: { isComplete: true },
      vault: { enabled: false, path: null },
      workspaces: [],
      tasks: [],
    });
    expect((await loadState()).shortcutOverrides).toEqual({});
    expect(read(STORE)).not.toHaveProperty("shortcutOverrides");
    expect(savedPaths.size).toBe(0);
  });
  it("retains disabled and unknown entries across reloads without rewriting malformed data", async () => {
    const raw = {
      "list.new": [],
      "future.binding": [{ key: "Y", modifiers: ["meta"] }],
      malformed: [{ key: "Cmd+K+R", modifiers: [] }],
    };
    seed(STORE, {
      schemaVersion: 4,
      setup: { isComplete: true },
      vault: { enabled: false, path: null },
      workspaces: [],
      tasks: [],
      shortcutOverrides: raw,
    });
    const first = await loadState();
    const second = await loadState();
    expect(first.shortcutOverrides).toEqual({
      "list.new": [],
      "future.binding": [{ key: "y", modifiers: ["meta"] }],
    });
    expect(second.shortcutOverrides).toEqual(first.shortcutOverrides);
    expect(read(STORE).shortcutOverrides).toEqual(raw);
    expect(savedPaths.size).toBe(0);
  });
});

describe("vault normalization on load", () => {
  it.each([
    {
      raw: { enabled: true, path: "/vault", extra: "discard" },
      expected: { enabled: true, path: "/vault" },
    },
    {
      raw: { enabled: false, path: "/old-vault" },
      expected: { enabled: false, path: "/old-vault" },
    },
    { raw: { enabled: "yes", path: 42 }, expected: { enabled: false, path: null } },
    { raw: [], expected: { enabled: false, path: null } },
    { raw: true, expected: { enabled: false, path: null } },
  ])("normalizes $raw without rewriting the migrated store", async ({ raw, expected }) => {
    seed(STORE, { schemaVersion: 4, workspaces: [], tasks: [], vault: raw });
    expect((await loadState()).vault).toEqual(expected);
    expect(read(STORE).vault).toEqual(raw);
    expect(savedPaths.size).toBe(0);
  });
});
