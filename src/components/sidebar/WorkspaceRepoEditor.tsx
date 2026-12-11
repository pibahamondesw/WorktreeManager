import { useRef, useState } from "react";
import { v4 as uuid } from "uuid";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { Button } from "../ui/Button";
import { CloseIcon } from "../ui/Icons";
import { useFileDrop } from "../../hooks/useFileDrop";
import { joinPath } from "../../platform";
import { WorkspaceRepo } from "../../types";
import { sortByName } from "../../utils";
import { RepoScriptsEditor } from "./RepoScriptsEditor";

interface WorkspaceRepoEditorProps {
  repos: WorkspaceRepo[];
  onChange: (repos: WorkspaceRepo[]) => void;
  home: string;
}

/** Default worktree base for a repo: ~/Documents/.worktreemanager/worktrees/<slug>. */
function computeDefaultWorktreeBase(home: string, name: string): string {
  if (!home || !name.trim()) return "";
  const slug = name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/(^-|-$)/g, "");
  return joinPath(home, "Documents", ".worktreemanager", "worktrees", slug);
}

function normalizePath(path: string): string {
  return path.replace(/[\\/]+$/, "");
}

/** Alphabetical display order, recomputed only when repos are added or removed so renaming doesn't move the row being edited. */
function useAlphabeticalOrder(repos: WorkspaceRepo[]): WorkspaceRepo[] {
  const membership = repos
    .map((r) => r.id)
    .sort()
    .join("\n");
  const [order, setOrder] = useState({ membership, ids: alphabeticalIds(repos) });
  if (order.membership !== membership) setOrder({ membership, ids: alphabeticalIds(repos) });
  const byId = new Map(repos.map((r) => [r.id, r]));
  return order.ids.flatMap((id) => byId.get(id) ?? []);
}

function alphabeticalIds(repos: WorkspaceRepo[]): string[] {
  return sortByName(repos, (r) => r.name).map((r) => r.id);
}

/** Editor for a workspace's peer member repos (add via Browse or drop, name, worktree base). */
export function WorkspaceRepoEditor({ repos, onChange, home }: WorkspaceRepoEditorProps) {
  const [duplicateWarning, setDuplicateWarning] = useState<string | null>(null);
  const dropRef = useRef<HTMLDivElement>(null);
  const displayedRepos = useAlphabeticalOrder(repos);

  /** Adds each folder not already in the workspace; whether it is a repo is checked on save. */
  const addPaths = (selected: string[]) => {
    setDuplicateWarning(null);
    const added: WorkspaceRepo[] = [];
    const duplicates: string[] = [];
    for (const raw of selected) {
      const path = normalizePath(raw);
      const existing = [...repos, ...added].find((r) => normalizePath(r.localPath) === path);
      if (existing) {
        duplicates.push(existing.name);
        continue;
      }
      const parts = path.split(/[\\/]/);
      const folderName = parts[parts.length - 1] || parts[parts.length - 2] || "repo";
      added.push({
        id: uuid(),
        name: folderName,
        localPath: path,
        worktreeBasePath: computeDefaultWorktreeBase(home, folderName),
      });
    }
    if (duplicates.length > 0)
      setDuplicateWarning(
        duplicates.length === 1
          ? `"${duplicates[0]}" is already in this workspace.`
          : `Already in this workspace: ${duplicates.map((name) => `"${name}"`).join(", ")}.`
      );
    if (added.length > 0) onChange([...repos, ...added]);
  };

  const addRepo = async () => {
    setDuplicateWarning(null);
    const selected = await openDialog({
      directory: true,
      multiple: false,
      title: "Select repo directory",
    });
    if (!selected) return;
    addPaths([selected as string]);
  };

  const dropping = useFileDrop(dropRef, addPaths);

  const update = (id: string, patch: Partial<WorkspaceRepo>) =>
    onChange(repos.map((r) => (r.id === id ? { ...r, ...patch } : r)));

  const remove = (id: string) => onChange(repos.filter((r) => r.id !== id));

  return (
    <div
      ref={dropRef}
      className={`flex flex-col gap-2 rounded-lg transition-colors ${
        dropping ? "outline-2 outline-dashed outline-offset-4 outline-accent bg-accent/5" : ""
      }`}
    >
      <p className="text-sm font-medium text-text-secondary">Repositories</p>
      {repos.length === 0 && (
        <p className="text-xs text-text-muted">
          Add one or more repos — they open together as one workspace. You can also drop repo
          folders here.
        </p>
      )}
      <div className="flex flex-col gap-3">
        {displayedRepos.map((r) => (
          <div key={r.id} className="rounded-lg border border-border bg-bg-tertiary p-3 space-y-2">
            <div className="flex items-center gap-2">
              <input
                className="flex-1 rounded-md border border-border bg-bg-secondary px-2 py-1 text-sm text-text-primary outline-none focus:border-accent"
                value={r.name}
                placeholder="Repo name"
                onChange={(e) => update(r.id, { name: e.target.value })}
              />
              <button
                onClick={() => remove(r.id)}
                className="w-6 h-6 flex items-center justify-center rounded text-text-muted hover:text-danger transition-colors cursor-pointer flex-shrink-0"
                title="Remove repo"
              >
                <CloseIcon size={12} />
              </button>
            </div>
            <p className="text-xs text-text-muted font-mono truncate" title={r.localPath}>
              {r.localPath}
            </p>
            <input
              className="w-full rounded-md border border-border bg-bg-secondary px-2 py-1 text-xs text-text-primary outline-none focus:border-accent font-mono"
              value={r.worktreeBasePath}
              placeholder="Worktree base path"
              onChange={(e) => update(r.id, { worktreeBasePath: e.target.value })}
            />
            <RepoScriptsEditor repo={r} onChange={(scripts) => update(r.id, { scripts })} />
          </div>
        ))}
      </div>
      {duplicateWarning && (
        <p role="alert" className="text-xs text-warning">
          {duplicateWarning}
        </p>
      )}
      <Button
        variant="secondary"
        onClick={() => {
          void addRepo().catch(() => setDuplicateWarning("Could not open the directory picker"));
        }}
        className="self-start"
      >
        + Add repo
      </Button>
    </div>
  );
}
