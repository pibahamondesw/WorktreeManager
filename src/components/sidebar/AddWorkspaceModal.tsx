import { useState, useEffect } from "react";
import { v4 as uuid } from "uuid";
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

interface AddWorkspaceModalProps {
  open: boolean;
  workspaces?: Workspace[];
  onClose: () => void;
  onAdd: (workspace: Workspace) => void | Promise<unknown>;
  defaultLinearApiKey?: string | null;
}

export function AddWorkspaceModal({
  open,
  workspaces = [],
  onClose,
  onAdd,
  defaultLinearApiKey,
}: AddWorkspaceModalProps) {
  const [name, setName] = useState("");
  const [repos, setRepos] = useState<WorkspaceRepo[]>([]);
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
      setError(null);
      linear.reset();
      return;
    }
    if (defaultLinearApiKey) {
      linear.setLinearKey(defaultLinearApiKey);
      void linear.runValidation(defaultLinearApiKey);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const suggestedName = repos.length === 1 ? repos[0].name.trim() : "";

  const handleSubmit = async () => {
    setError(null);
    const finalName = name.trim() || suggestedName;
    if (!finalName) {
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
    if (linear.linearKey.trim() && !linear.linearValid) {
      setError("Validate the Linear API key before saving");
      return;
    }
    try {
      await onAdd({
        id: uuid(),
        name: finalName,
        repos: repos.map((r) => ({
          ...r,
          name: r.name.trim(),
          worktreeBasePath: r.worktreeBasePath.trim(),
        })),
        linearApiKey: linear.linearValid ? linear.linearKey.trim() : null,
        linearOrgUrlKey: linear.linearValid ? linear.linearOrgUrlKey : null,
      });
    } catch (error) {
      setError(error instanceof Error ? error.message : "Could not save workspace");
    }
  };

  return (
    <Modal open={open} onClose={onClose} title="Add workspace">
      <div className="p-6 space-y-4">
        <Input
          label="Workspace name"
          placeholder={suggestedName || "e.g. Payments"}
          value={name}
          onChange={(e) => setName(e.target.value)}
        />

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
          linearKey={linear.linearKey}
          linearValid={linear.linearValid}
          linearUser={linear.linearUser}
          linearValidating={linear.linearValidating}
          linearError={linear.linearError}
          onChange={linear.setLinearKey}
          onValidate={() => void linear.runValidation(linear.linearKey)}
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
          <Button onClick={() => void handleSubmit()}>Add workspace</Button>
        </div>
      </div>
    </Modal>
  );
}
