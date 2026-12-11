// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { useState } from "react";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { WorkspaceRepo } from "../../types";
import { WorkspaceRepoEditor } from "./WorkspaceRepoEditor";

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: () => Promise.resolve(() => undefined) }),
}));

afterEach(cleanup);

const web: WorkspaceRepo = { id: "web", name: "web", localPath: "/web", worktreeBasePath: "/w" };
const api: WorkspaceRepo = { id: "api", name: "api", localPath: "/api", worktreeBasePath: "/a" };

function renderEditor(initial: WorkspaceRepo[]) {
  const onChange = vi.fn();
  function Editor() {
    const [repos, setRepos] = useState(initial);
    return (
      <WorkspaceRepoEditor
        repos={repos}
        home="/Users/me"
        onChange={(next) => {
          onChange(next);
          setRepos(next);
        }}
      />
    );
  }
  render(<Editor />);
  return onChange;
}

const displayedNames = () =>
  screen.getAllByPlaceholderText("Repo name").map((input) => (input as HTMLInputElement).value);

it("lists repos alphabetically while keeping the workspace's order", () => {
  const onChange = renderEditor([web, api]);
  expect(displayedNames()).toEqual(["api", "web"]);
  fireEvent.change(screen.getByDisplayValue("/w"), { target: { value: "/w2" } });
  expect(onChange).toHaveBeenLastCalledWith([{ ...web, worktreeBasePath: "/w2" }, api]);
});

it("keeps a renamed repo in place while editing", () => {
  renderEditor([web, api]);
  fireEvent.change(screen.getByDisplayValue("api"), { target: { value: "zeta" } });
  expect(displayedNames()).toEqual(["zeta", "web"]);
});

it("re-sorts when a repo is removed", () => {
  const billing = { ...api, id: "billing", name: "billing", localPath: "/billing" };
  renderEditor([web, api, billing]);
  fireEvent.change(screen.getByDisplayValue("api"), { target: { value: "zeta" } });
  fireEvent.click(screen.getAllByTitle("Remove repo")[1]);
  expect(displayedNames()).toEqual(["web", "zeta"]);
});
