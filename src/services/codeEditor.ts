import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { editorConfigurationDefaults } from "../editorTheme";
import { appliedThemeColors, THEME_CHANGE_EVENT } from "../themes";
import { TaskSurface } from "../types";
import { PresentationController } from "./nativePresentation";

export interface EditorRuntime {
  installed: boolean;
  ready: boolean;
  version: string;
  detail: string;
}

export interface EditorSession {
  taskId: string;
  generation: string;
  status: "starting" | "running" | "suspended" | "exited" | "closed";
  pid: number | null;
  error: string | null;
}

export const editorProbe = () => invoke<EditorRuntime>("vscode_probe");
export const editorInstall = () => invoke<EditorRuntime>("vscode_install");
export interface EditorInstallProgress {
  active: boolean;
  phase: string;
  message: string;
  downloaded: number;
  total: number | null;
  startedAt: number;
  logs: string[];
}
export const editorInstallStatus = () => invoke<EditorInstallProgress>("vscode_install_status");
export const editorOpen = (taskId: string, workspaceId: string, folders: string[]) =>
  invoke<EditorSession>("vscode_open", { taskId, workspaceId, folders });
export const editorClose = (taskId: string) => invoke<void>("vscode_close", { taskId });
export const editorList = () => invoke<EditorSession[]>("vscode_list");

/** Keeps the embedded editor's default theme on the app theme, now and after every change. */
export function followAppThemeInEditor(): () => void {
  const sync = () =>
    void invoke<void>("vscode_set_theme", {
      defaults: editorConfigurationDefaults(appliedThemeColors()),
    }).catch(() => {});
  sync();
  window.addEventListener(THEME_CHANGE_EVENT, sync);
  return () => window.removeEventListener(THEME_CHANGE_EVENT, sync);
}
export const onEditorSession = (callback: (session: EditorSession) => void) =>
  listen<EditorSession>("editor-session", (event) => callback(event.payload));

/** A task surface drawn by a backend webview over the task pane. */
export type EmbeddedSurfaceKind = Extract<TaskSurface["kind"], "editor">;

export const editorPresentation = new PresentationController<EmbeddedSurfaceKind>((state) =>
  invoke<void>("vscode_present", { ...state })
);
