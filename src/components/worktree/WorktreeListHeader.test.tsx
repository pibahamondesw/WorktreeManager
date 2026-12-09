// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { HistoryLocation, WorktreeListHeader } from "./WorktreeListHeader";
import { ProjectFilter } from "../ui/ProjectFilter";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn().mockResolvedValue(false) }));

function renderHeader(
  sidebarCollapsed: boolean,
  history = { canGoBack: false, canGoForward: false },
  locationsToward: (direction: -1 | 1) => HistoryLocation[] = () => []
) {
  const onGoToLocation = vi.fn();
  const onExpandSidebar = vi.fn();
  const onGoBack = vi.fn();
  const onGoForward = vi.fn();
  const onOpenRecentlyViewed = vi.fn();
  render(
    <WorktreeListHeader
      workspaceName="Payments"
      taskCount={2}
      repoCount={1}
      projectFilter={<ProjectFilter tasks={[]} value="" onChange={vi.fn()} />}
      editorApp="cursor"
      onEditorChange={vi.fn()}
      onRefresh={vi.fn()}
      refreshing={false}
      onNewTask={vi.fn()}
      onOpenSearch={vi.fn()}
      sidebarCollapsed={sidebarCollapsed}
      onExpandSidebar={onExpandSidebar}
      canGoBack={history.canGoBack}
      canGoForward={history.canGoForward}
      onGoBack={onGoBack}
      onGoForward={onGoForward}
      locationsToward={locationsToward}
      onGoToLocation={onGoToLocation}
      onOpenRecentlyViewed={onOpenRecentlyViewed}
    />
  );
  return { onExpandSidebar, onGoBack, onGoForward, onOpenRecentlyViewed, onGoToLocation };
}

afterEach(cleanup);

it("places the project filter immediately to the left of the editor picker", () => {
  renderHeader(false);
  const filter = screen.getByRole("combobox", { name: "Linear project" });
  const editor = screen.getByTitle("Select default editor");

  expect(filter.nextElementSibling).toContainElement(editor);
});

describe("WorktreeListHeader sidebar toggle", () => {
  it("hides the expand button while the sidebar is visible", () => {
    renderHeader(false);
    expect(screen.queryByTitle("Expand sidebar ([)")).not.toBeInTheDocument();
  });

  it("expands the sidebar when the button is clicked", () => {
    const { onExpandSidebar } = renderHeader(true);
    fireEvent.click(screen.getByTitle("Expand sidebar ([)"));
    expect(onExpandSidebar).toHaveBeenCalledOnce();
  });

  it("places a separator between the expand button and history controls", () => {
    renderHeader(true);
    const expandButton = screen.getByTitle("Expand sidebar ([)");
    const separator = screen.getByRole("separator");
    const backButton = screen.getByTitle("Previous location (⌘←)");

    expect(expandButton.compareDocumentPosition(separator)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    expect(separator.compareDocumentPosition(backButton)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });
});

describe("WorktreeListHeader history controls", () => {
  it("disables both buttons when there is nowhere to go", () => {
    renderHeader(false);
    expect(screen.getByTitle("Previous location (⌘←)")).toBeDisabled();
    expect(screen.getByTitle("Next location (⌘→)")).toBeDisabled();
  });

  it("navigates when a direction is available", () => {
    const { onGoBack, onGoForward } = renderHeader(false, { canGoBack: true, canGoForward: true });
    fireEvent.click(screen.getByTitle("Previous location (⌘←)"));
    fireEvent.click(screen.getByTitle("Next location (⌘→)"));
    expect(onGoBack).toHaveBeenCalledOnce();
    expect(onGoForward).toHaveBeenCalledOnce();
  });

  it("opens recently viewed even when there is nowhere to go", () => {
    const { onOpenRecentlyViewed } = renderHeader(false);
    fireEvent.click(screen.getByRole("button", { name: "Recently viewed (⌘Y)" }));
    expect(onOpenRecentlyViewed).toHaveBeenCalledOnce();
  });

  it("lists the locations in each direction on right click and goes to the picked one", () => {
    const location = (label: string, index: number): HistoryLocation => ({
      label,
      index,
      entry: { kind: "workspace", workspaceId: label, at: "" },
    });
    const picked = location("ABC-1 Fix login", 2);
    const locationsToward = (direction: -1 | 1) =>
      direction === -1 ? [picked, location("Payments", 0)] : [location("ABC-2 Later", 4)];
    const { onGoToLocation } = renderHeader(
      false,
      { canGoBack: true, canGoForward: true },
      locationsToward
    );

    fireEvent.contextMenu(screen.getByTitle("Next location (⌘→)"));
    expect(screen.getByRole("menu", { name: "Next locations" })).toHaveTextContent("ABC-2 Later");

    fireEvent.contextMenu(screen.getByTitle("Previous location (⌘←)"));
    const menu = screen.getByRole("menu", { name: "Previous locations" });
    expect([...menu.querySelectorAll('[role="menuitem"]')].map((item) => item.textContent)).toEqual(
      ["ABC-1 Fix login", "Payments"]
    );
    fireEvent.click(screen.getByRole("menuitem", { name: "ABC-1 Fix login" }));
    expect(onGoToLocation).toHaveBeenCalledExactlyOnceWith(2, picked.entry);
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("opens no menu when there is nowhere to go", () => {
    renderHeader(false);
    fireEvent.contextMenu(screen.getByTitle("Previous location (⌘←)"));
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });
});
