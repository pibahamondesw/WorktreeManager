// @vitest-environment jsdom
import "@testing-library/jest-dom/vitest";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { usePopoverTrigger } from "../../hooks/usePopoverTrigger";
import { editorPresentation } from "../../services/codeEditor";
import { Menu, MenuItem } from "./Menu";
import { Popover } from "./Popover";
import { PlacementPreference } from "./popoverPlacement";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn().mockResolvedValue(undefined) }));

const onPick = vi.fn<(name?: string) => void>();
const onCardClick = vi.fn();

function TaskMenu({ checked }: { checked?: string }) {
  const { isOpen, trigger, popover } = usePopoverTrigger("menu");
  return (
    <div onClick={onCardClick}>
      <button {...trigger}>Actions</button>
      <button>Elsewhere</button>
      <div data-testid="other-list" />
      {isOpen && (
        <Menu {...popover} aria-label="Actions">
          {["One", "Two", "Three"].map((name) => (
            <MenuItem
              key={name}
              checked={checked === undefined ? undefined : checked === name}
              disabled={name === "Two" && !checked}
              onPick={() => onPick(name)}
            >
              {name}
            </MenuItem>
          ))}
        </Menu>
      )}
    </div>
  );
}

function Details({
  controls = true,
  ...preference
}: Partial<PlacementPreference> & { controls?: boolean }) {
  const { isOpen, trigger, popover } = usePopoverTrigger("dialog");
  return (
    <>
      <button {...trigger}>Details</button>
      {isOpen && (
        <Popover {...popover} {...preference} aria-label="Details">
          {controls && (
            <>
              <button>First</button>
              <button>Last</button>
            </>
          )}
        </Popover>
      )}
    </>
  );
}

const button = (name: string) => screen.getByRole("button", { name });
const item = (name: string) => screen.getByRole("menuitem", { name });
const press = (key: string, init = {}) =>
  fireEvent.keyDown(document.activeElement!, { key, ...init });
const open = (name: string) => fireEvent.click(button(name));

function placeElements(anchor: DOMRect, size: { width: number; height: number }) {
  vi.spyOn(HTMLButtonElement.prototype, "getBoundingClientRect").mockReturnValue(anchor);
  vi.spyOn(HTMLElement.prototype, "offsetWidth", "get").mockReturnValue(size.width);
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockReturnValue(size.height);
}

beforeEach(() => {
  onPick.mockReset();
  onCardClick.mockReset();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("announces the menu and goes through its enabled items with the keyboard", () => {
  render(<TaskMenu />);
  expect(button("Actions")).toHaveAttribute("aria-haspopup", "menu");
  open("Actions");
  expect(button("Actions")).toHaveAttribute("aria-controls", screen.getByRole("menu").id);
  expect(item("One")).toHaveFocus();
  press("ArrowDown");
  expect(item("Three")).toHaveFocus();
  press("ArrowDown");
  expect(item("One")).toHaveFocus();
  press("ArrowUp");
  expect(item("Three")).toHaveFocus();
  press("Home");
  expect(item("One")).toHaveFocus();
  press("End");
  expect(item("Three")).toHaveFocus();
});

it("keeps the navigation keys from the shortcuts behind and leaves the rest alone", () => {
  render(<TaskMenu />);
  open("Actions");
  const shortcut = vi.fn();
  window.addEventListener("keydown", shortcut);
  press("ArrowDown");
  expect(shortcut).not.toHaveBeenCalled();
  press("b");
  expect(shortcut).toHaveBeenCalledOnce();
  window.removeEventListener("keydown", shortcut);
});

it("starts on the chosen value when the items are choices", () => {
  render(<TaskMenu checked="Two" />);
  open("Actions");
  expect(screen.getByRole("menuitemradio", { name: "Two", checked: true })).toHaveFocus();
});

it("closes on pick, gives the focus back and does not click what is behind", () => {
  render(<TaskMenu />);
  open("Actions");
  fireEvent.click(screen.getByRole("menu"));
  expect(screen.getByRole("menu")).toBeInTheDocument();
  fireEvent.click(item("One"));
  expect(onPick).toHaveBeenCalledExactlyOnceWith("One");
  expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  expect(button("Actions")).toHaveFocus();
  expect(onCardClick).not.toHaveBeenCalled();
});

it.each(["Escape", "Tab"])("closes with %s and gives the focus back", (key) => {
  render(<TaskMenu />);
  open("Actions");
  press(key);
  expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  expect(button("Actions")).toHaveFocus();
});

it.each([
  ["its trigger is clicked again", () => open("Actions")],
  ["something else is pressed", () => fireEvent.pointerDown(button("Elsewhere"))],
  ["the focus goes elsewhere", () => button("Elsewhere").focus()],
  ["its trigger scrolls away", () => fireEvent.scroll(document)],
  ["the window changes size", () => fireEvent(window, new Event("resize"))],
])("closes when %s", async (_, leave) => {
  render(<TaskMenu />);
  open("Actions");
  leave();
  await vi.waitFor(() => expect(screen.queryByRole("menu")).not.toBeInTheDocument());
});

it("keeps the focus in the menu while its trigger is pressed", () => {
  render(<TaskMenu />);
  open("Actions");
  expect(fireEvent.mouseDown(button("Actions"))).toBe(false);
});

it("stays open while its own content or an unrelated list scrolls", () => {
  render(<TaskMenu />);
  open("Actions");
  fireEvent.pointerDown(button("Actions"));
  fireEvent.scroll(screen.getByRole("menu"));
  fireEvent.scroll(screen.getByTestId("other-list"));
  expect(screen.getByRole("menu")).toBeInTheDocument();
});

it("hides the native editor only while it is over it", () => {
  const suppress = vi.spyOn(editorPresentation, "suppress");
  const editor = editorPresentation.attach(
    "task",
    "editor",
    { x: 500, y: 0, width: 500, height: 700 },
    vi.fn()
  );
  const area = vi.spyOn(HTMLDivElement.prototype, "getBoundingClientRect");
  render(<TaskMenu />);
  area.mockReturnValue(new DOMRect(10, 10, 100, 100));
  open("Actions");
  expect(suppress).not.toHaveBeenCalled();
  press("Escape");
  area.mockReturnValue(new DOMRect(450, 10, 100, 100));
  open("Actions");
  expect(suppress).toHaveBeenCalled();
  editor.release();
});

it("keeps Tab inside a popover", () => {
  render(<Details />);
  open("Details");
  expect(screen.getByRole("dialog")).toHaveFocus();
  press("Tab", { shiftKey: true });
  expect(button("Last")).toHaveFocus();
  press("Tab");
  expect(button("First")).toHaveFocus();
});

it("keeps the focus on a popover that has no controls yet", () => {
  render(<Details controls={false} />);
  open("Details");
  expect(press("Tab")).toBe(false);
  expect(screen.getByRole("dialog")).toHaveFocus();
});

it.each<[string, Partial<PlacementPreference>, number, Record<string, string>]>([
  ["below", {}, 100, { left: "300px", top: "126px" }],
  ["aligned to its end", { align: "end" }, 100, { left: "120px", top: "126px" }],
  ["above", { side: "above" }, 600, { left: "300px", bottom: "174px" }],
  ["above when there is no room below", {}, 700, { left: "300px", bottom: "74px" }],
  ["below when there is no room above", { side: "above" }, 20, { left: "300px", top: "46px" }],
])("opens %s", (_, preference, anchorTop, style) => {
  placeElements(new DOMRect(300, anchorTop, 20, 20), { width: 200, height: 180 });
  render(<Details {...preference} />);
  open("Details");
  expect(screen.getByRole("dialog")).toHaveStyle(style);
});

it("stays inside the window when opened at a point near its corner", () => {
  placeElements(new DOMRect(), { width: 200, height: 180 });
  render(
    <Menu
      aria-label="Corner"
      anchor={{ left: window.innerWidth, top: window.innerHeight }}
      onClose={vi.fn()}
    >
      <MenuItem onPick={() => onPick()}>One</MenuItem>
    </Menu>
  );
  expect(screen.getByRole("menu")).toHaveStyle({
    left: `${window.innerWidth - 208}px`,
    top: `${window.innerHeight - 188}px`,
  });
});
