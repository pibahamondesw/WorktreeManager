// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { useState } from "react";
import { InlineConfirmation } from "./InlineConfirmation";

afterEach(cleanup);

const button = (name: string) => screen.getByRole("button", { name });
const confirmation = () => screen.queryByRole("alertdialog", { name: "Delete file" });

interface AskingProps {
  busy?: boolean;
  error?: string | null;
  onConfirm?: () => void;
}

function Asking({ onConfirm = () => {}, ...state }: AskingProps) {
  const [asking, setAsking] = useState(false);
  return (
    <>
      <button hidden={asking} onClick={() => setAsking(true)}>
        Open
      </button>
      {asking && (
        <InlineConfirmation
          label="Delete file"
          confirmLabel="Delete"
          onConfirm={onConfirm}
          onCancel={() => setAsking(false)}
          {...state}
        >
          Delete it for good?
        </InlineConfirmation>
      )}
    </>
  );
}

function ask(props: AskingProps = {}) {
  const view = render(<Asking {...props} />);
  button("Open").focus();
  fireEvent.click(button("Open"));
  return (next: AskingProps) => view.rerender(<Asking {...props} {...next} />);
}

it("announces the question and focuses the answer that changes nothing", () => {
  const onConfirm = vi.fn();
  ask({ onConfirm });
  expect(confirmation()).toHaveAccessibleDescription("Delete it for good?");
  expect(button("Cancel")).toHaveFocus();
  fireEvent.click(button("Delete"));
  expect(onConfirm).toHaveBeenCalledOnce();
});

it.each<[string, () => void]>([
  ["its button", () => fireEvent.click(button("Cancel"))],
  ["Escape", () => fireEvent.keyDown(document.activeElement!, { key: "Escape" })],
])("returns the focus to what opened it when canceled with %s", (_, cancel) => {
  ask();
  cancel();
  expect(confirmation()).not.toBeInTheDocument();
  expect(button("Open")).toHaveFocus();
});

it("keeps the focus and cannot be dismissed while it works, then shows what failed", () => {
  const update = ask();
  button("Delete").focus();
  update({ busy: true });
  expect(confirmation()).toHaveFocus();
  expect(button("Cancel")).toBeDisabled();
  expect(button("Delete")).toBeDisabled();
  fireEvent.keyDown(confirmation()!, { key: "Escape" });
  expect(confirmation()).toBeInTheDocument();

  update({ busy: false, error: "Disk unavailable" });
  expect(screen.getByRole("alert")).toHaveTextContent("Disk unavailable");
  expect(screen.getByRole("alert")).toHaveClass("select-text");
  expect(confirmation()).toHaveFocus();
  expect(button("Delete")).toBeEnabled();
});
