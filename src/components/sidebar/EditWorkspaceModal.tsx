import { useState, useEffect } from "react";
import { homeDir } from "@tauri-apps/api/path";
import { Modal } from "../ui/Modal";
import { Input } from "../ui/Input";
import { Button } from "../ui/Button";
import { isAbsolutePath } from "../../platform";
import { Workspace, WorkspaceRepo } from "../../types";
import { WorkspaceRepoEditor } from "./WorkspaceRepoEditor";
import { SavedLinearKeySelect } from "./SavedLinearKeySelect";
import { LinearKeyField } from "./LinearKeyField";
import { useLinearKeyValidation } from "../../hooks/useLinearKeyValidation";
import { normalizeRepoScripts } from "../../utils";
import { FirstPromptTemplateField } from "../settings/FirstPromptTemplateField";
import { firstPromptProblem } from "../../services/firstPrompt";

interface EditWorkspaceModalProps {
  open: boolean;
  workspaces?: Workspace[];
  defaultLinearApiKey?: string | null;
  onClose: () => void;
  workspace: Workspace;
  onSave: (
    workspaceId: string,
    updates: Partial<
      Pick<Workspace, "name" | "linearApiKey" | "linearOrgUrlKey" | "repos" | "firstPromptTemplate">
    >
  ) => void | Promise<unknown>;
  onRequestDelete: () => void;
}

export function EditWorkspaceModal({
  open,
  workspaces = [],
  defaultLinearApiKey,
  onClose,
  workspace,
  onSave,
  onRequestDelete,
}: EditWorkspaceModalProps) {
  const [name, setName] = useState("");
  const [repos, setRepos] = useState<WorkspaceRepo[]>([]);
  const [firstPromptTemplate, setFirstPromptTemplate] = useState("");
  const [home, setHome] = useState("");
  const [error, setError] = useState<string | null>(null);
  const linear = useLinearKeyValidation();

  useEffect(() => {
    homeDir()
      .then(setHome)
      .catch(() => setError("Could not find the home directory"));
  }, []);

  useEffect(() => {
    if (!open) {
      setName("");
      setRepos([]);
      setFirstPromptTemplate("");
      setError(null);
      linear.reset();
      return;
    }
    setName(workspace.name);
    setRepos(workspace.repos);
    setFirstPromptTemplate(workspace.firstPromptTemplate ?? "");
    if (workspace.linearApiKey) {
      linear.setLinearKey(workspace.linearApiKey);
      void linear.runValidation(workspace.linearApiKey);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const handleSave = async () => {
    setError(null);
    if (!name.trim()) {
      setError("Workspace name is required");
      return;
    }
    if (repos.length === 0) {
      setError("Add at least one repository");
      return;
    }
    for (const r of repos) {
      if (!isAbsolutePath(r.localPath)) {
        setError(`${r.name || "A repo"}: local path must be absolute`);
        return;
      }
      if (!r.worktreeBasePath.trim()) {
        setError(`${r.name || "A repo"}: worktree base path is required`);
        return;
      }
    }
    if (
      linear.linearKey.trim() &&
      !linear.linearValid &&
      linear.linearKey.trim() !== workspace.linearApiKey?.trim()
    ) {
      setError("Validate the Linear API key before saving");
      return;
    }
    const templateProblem = firstPromptProblem(firstPromptTemplate);
    if (templateProblem) {
      setError(templateProblem);
      return;
    }
    const newLinearKey = linear.linearKey.trim() || null;
    try {
      await onSave(workspace.id, {
        name: name.trim(),
        repos: repos.map(({ scripts, ...r }) => {
          const overrides = normalizeRepoScripts(scripts);
          return {
            ...r,
            name: r.name.trim(),
            worktreeBasePath: r.worktreeBasePath.trim(),
            ...(overrides ? { scripts: overrides } : {}),
          };
        }),
        linearApiKey: newLinearKey,
        linearOrgUrlKey: newLinearKey
          ? linear.linearValid
            ? linear.linearOrgUrlKey
            : workspace.linearOrgUrlKey
          : null,
        firstPromptTemplate: firstPromptTemplate.trim() ? firstPromptTemplate : undefined,
      });
      onClose();
    } catch (error) {
      setError(error instanceof Error ? error.message : "Could not save workspace");
    }
  };

  return (
    <Modal open={open} onClose={onClose} title={`Edit ${workspace.name}`}>
      <div className="p-6 space-y-4">
        <Input label="Workspace name" value={name} onChange={(e) => setName(e.target.value)} />

        <WorkspaceRepoEditor repos={repos} onChange={setRepos} home={home} />

        <SavedLinearKeySelect
          workspaces={workspaces}
          defaultLinearApiKey={defaultLinearApiKey}
          value={linear.linearKey}
          onChange={(key) => {
            linear.setLinearKey(key);
            if (key) void linear.runValidation(key);
          }}
        />

        <LinearKeyField
          label="Linear API key"
          linearKey={linear.linearKey}
          linearValid={linear.linearValid}
          linearUser={linear.linearUser}
          linearValidating={linear.linearValidating}
          linearError={linear.linearError}
          onChange={linear.setLinearKey}
          onValidate={() => void linear.runValidation(linear.linearKey)}
        />

        <FirstPromptTemplateField
          label="First prompt template (replaces the global one)"
          value={firstPromptTemplate}
          onChange={setFirstPromptTemplate}
        />

        {error && (
          <p className="text-sm text-danger select-text whitespace-pre-wrap wrap-break-word">
            {error}
          </p>
        )}

        <div className="flex justify-end gap-3 pt-2">
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button onClick={() => void handleSave()}>Save</Button>
        </div>

        <div className="flex items-center justify-between gap-4 pt-4 border-t border-border">
          <div className="min-w-0">
            <p className="text-sm font-medium text-text-primary">Remove workspace</p>
            <p className="text-xs text-text-muted">
              Removes it from the app. You choose what happens to its worktrees.
            </p>
          </div>
          <Button variant="danger" onClick={onRequestDelete} className="flex-shrink-0">
            Remove
          </Button>
        </div>
      </div>
    </Modal>
  );
}
