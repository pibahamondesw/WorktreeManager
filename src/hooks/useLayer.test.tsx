// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { ReactNode, StrictMode, useRef } from "react";
import { forgetModalFocusReturn, LAYER_AREA, leaveModals, useLayer } from "./useLayer";
import { useEditorOcclusion } from "./useEditorOcclusion";

vi.mock("./useEditorOcclusion", () => ({ useEditorOcclusion: vi.fn() }));
afterEach(cleanup);

interface LayerProps {
  name: string;
  modal?: boolean;
  onClose?: () => void;
  canClose?: (close: () => void) => boolean;
  children?: ReactNode;
}

function Layer({ name, modal, onClose = () => {}, canClose, children }: LayerProps) {
  const ref = useRef<HTMLDivElement>(null);
  const requestClose = useLayer(ref, { onClose, modal, canClose });
  return (
    <div ref={ref} role="group" aria-label={name} aria-modal={modal} tabIndex={-1}>
      {children}
      <button onClick={requestClose}>Close {name}</button>
    </div>
  );
}

const Dialog = (props: LayerProps) => <Layer modal {...props} />;
const layer = (name: string) => screen.getByRole("group", { name });
const button = (name: string) => screen.getByRole("button", { name });
const escape = (target: Element = document.activeElement!, init = {}) =>
  fireEvent.keyDown(target, { key: "Escape", ...init });

describe("Escape", () => {
  it("only reaches the layer drawn on top, whatever opened last", () => {
    const [panel, lower, upper] = [vi.fn(), vi.fn(), vi.fn()];
    const layers = (withLower: boolean, withPanel: boolean) => (
      <>
        {withLower && <Dialog key="lower" name="Lower" onClose={lower} />}
        <Dialog key="upper" name="Upper" onClose={upper} />
        {withPanel && <Layer key="panel" name="Panel" onClose={panel} />}
      </>
    );
    const { rerender } = render(layers(false, false));
    rerender(layers(true, false));
    rerender(layers(true, true));

    expect(layer("Upper")).toHaveFocus();
    escape();
    expect(upper).toHaveBeenCalledOnce();
    expect(lower).not.toHaveBeenCalled();
    expect(panel).not.toHaveBeenCalled();
  });

  it("never reaches what is behind a modal, even when the focus is there", () => {
    const interrupt = vi.fn();
    const onClose = vi.fn();
    render(
      <>
        <textarea aria-label="Composer" onKeyDown={interrupt} />
        <Dialog name="Dialog" onClose={onClose} />
      </>
    );
    escape(screen.getByLabelText("Composer"));
    expect(onClose).toHaveBeenCalledOnce();
    expect(interrupt).not.toHaveBeenCalled();
  });

  it("closes the panel that has the focus when two are side by side", () => {
    const [left, right] = [vi.fn(), vi.fn()];
    render(
      <>
        <Layer name="Left" onClose={left} />
        <Layer name="Right" onClose={right} />
      </>
    );
    act(() => layer("Left").focus());
    escape();
    expect(left).toHaveBeenCalledOnce();
    expect(right).not.toHaveBeenCalled();
    act(() => layer("Left").blur());
    escape();
    expect(right).toHaveBeenCalledOnce();
  });

  it("skips a layer left open in a view that is hidden", () => {
    const [behind, shown] = [vi.fn(), vi.fn()];
    const view = (hidden: boolean) => (
      <>
        <Layer name="Shown" onClose={shown} />
        <div hidden={hidden}>
          <Layer name="Behind" onClose={behind} />
        </div>
      </>
    );
    const { rerender } = render(view(true));
    escape(document.body);
    expect(shown).toHaveBeenCalledOnce();
    expect(behind).not.toHaveBeenCalled();

    rerender(view(false));
    escape(document.body);
    expect(behind).toHaveBeenCalledOnce();
  });

  it("is left to a field that uses it, to compositions and to combinations", () => {
    const onClose = vi.fn();
    render(
      <Dialog name="Dialog" onClose={onClose}>
        <input aria-label="Draft" onKeyDown={(event) => event.preventDefault()} />
      </Dialog>
    );
    escape(screen.getByLabelText("Draft"));
    escape(layer("Dialog"), { isComposing: true });
    escape(layer("Dialog"), { metaKey: true });
    expect(onClose).not.toHaveBeenCalled();
  });
});

describe("focus", () => {
  const withOpener = (open: boolean, dialog: ReactNode) => (
    <>
      <button>Opener</button>
      {open && dialog}
    </>
  );

  function openFromButton(dialog: ReactNode) {
    const { rerender } = render(withOpener(false, dialog));
    button("Opener").focus();
    rerender(withOpener(true, dialog));
    return { close: () => rerender(withOpener(false, dialog)) };
  }

  it("moves to the layer and returns to its opener", () => {
    const { close } = openFromButton(<Dialog name="Dialog" />);
    expect(layer("Dialog")).toHaveFocus();
    expect(useEditorOcclusion).toHaveBeenLastCalledWith(true);
    close();
    expect(button("Opener")).toHaveFocus();
  });

  it("respects the field a dialog focuses, and still returns to the opener", () => {
    const { close } = openFromButton(
      <Dialog name="Dialog">
        <input autoFocus aria-label="Name" />
      </Dialog>
    );
    expect(screen.getByLabelText("Name")).toHaveFocus();
    close();
    expect(button("Opener")).toHaveFocus();
  });

  it("returns to the first opener when one dialog replaces another", () => {
    const { rerender } = render(withOpener(false, null), { wrapper: StrictMode });
    button("Opener").focus();
    rerender(withOpener(true, <Dialog key="palette" name="Palette" />));
    rerender(withOpener(true, <Dialog key="settings" name="Settings" />));
    expect(layer("Settings")).toHaveFocus();
    rerender(withOpener(false, null));
    expect(button("Opener")).toHaveFocus();
  });

  it("returns to what opened the menu when one of its items opened the dialog", () => {
    const dialog = (
      <Dialog key="dialog" name="Dialog">
        <input autoFocus aria-label="Date" />
      </Dialog>
    );
    const { rerender } = render(withOpener(false, null), { wrapper: StrictMode });
    button("Opener").focus();
    rerender(withOpener(true, <Layer key="menu" name="Menu" />));
    button("Close Menu").focus();
    rerender(withOpener(true, dialog));
    expect(screen.getByLabelText("Date")).toHaveFocus();
    rerender(withOpener(false, null));
    expect(button("Opener")).toHaveFocus();
  });

  it("stays where the user moved it before the layer closed", () => {
    const { close } = openFromButton(<Layer name="Panel" />);
    const elsewhere = document.body.appendChild(document.createElement("button"));
    elsewhere.focus();
    close();
    expect(elsewhere).toHaveFocus();
    elsewhere.remove();
  });

  it("does not return when the modal closed to show something else", () => {
    const { close } = openFromButton(<Dialog name="Dialog" />);
    forgetModalFocusReturn();
    close();
    expect(document.body).toHaveFocus();
  });

  it("goes back inside a modal when something behind takes it", () => {
    openFromButton(<Dialog name="Dialog" />);
    button("Close Dialog").focus();
    button("Opener").focus();
    expect(button("Close Dialog")).toHaveFocus();
    act(() => button("Close Dialog").blur());
    button("Opener").focus();
    expect(layer("Dialog")).toHaveFocus();
  });

  it("cycles with Tab inside a modal, skipping what cannot be used", () => {
    render(
      <Dialog name="Dialog">
        <button>First</button>
        <button disabled>Disabled</button>
        <div hidden>
          <button>Hidden</button>
        </div>
      </Dialog>
    );
    const tab = (shiftKey = false) =>
      fireEvent.keyDown(document.activeElement!, { key: "Tab", shiftKey });
    tab(true);
    expect(button("Close Dialog")).toHaveFocus();
    tab();
    expect(button("First")).toHaveFocus();
    expect(tab()).toBe(true);
    tab(true);
    expect(button("Close Dialog")).toHaveFocus();
  });

  it("reaches a page embedded in a modal with Tab", () => {
    render(
      <Dialog name="Dialog">
        <iframe title="Page" />
      </Dialog>
    );
    button("Close Dialog").focus();
    fireEvent.keyDown(button("Close Dialog"), { key: "Tab" });
    expect(screen.getByTitle("Page")).toHaveFocus();
  });

  it("moves to a panel beside another one, but not to one that opens covered", () => {
    const panes = (left: boolean, covered: boolean) => (
      <>
        <div {...LAYER_AREA}>{left && <Layer name="Left" />}</div>
        <div {...LAYER_AREA}>
          {covered && <Layer key="covered" name="Covered" />}
          <Layer key="right" name="Right" />
        </div>
      </>
    );
    const { rerender } = render(panes(false, false));
    rerender(panes(false, true));
    expect(layer("Right")).toHaveFocus();
    rerender(panes(true, true));
    expect(layer("Left")).toHaveFocus();
  });

  it("leaves Tab alone outside modals", () => {
    render(<Layer name="Panel" />);
    button("Close Panel").focus();
    expect(fireEvent.keyDown(button("Close Panel"), { key: "Tab" })).toBe(true);
  });
});

describe("asking before closing", () => {
  it("waits for the answer with Escape and with the close button", () => {
    const onClose = vi.fn();
    let confirm = () => {};
    const canClose = vi.fn((close: () => void) => {
      confirm = close;
      return false;
    });
    render(<Dialog name="Dialog" onClose={onClose} canClose={canClose} />);
    escape();
    fireEvent.click(button("Close Dialog"));
    expect(canClose).toHaveBeenCalledTimes(2);
    expect(onClose).not.toHaveBeenCalled();
    confirm();
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("leaves at once when no modal has something to lose", () => {
    const leave = vi.fn();
    render(
      <>
        <Dialog name="Dialog" canClose={() => true} />
        <Layer name="Panel" canClose={() => false} />
      </>
    );
    leaveModals(leave);
    expect(leave).toHaveBeenCalledOnce();
  });

  it("uncovers each modal that asks and leaves after the last answer", () => {
    const leave = vi.fn();
    const closed = vi.fn();
    const answers: Record<string, () => void> = {};
    const asks = (name: string) => (close: () => void) => {
      answers[name] = close;
      return false;
    };
    render(
      <>
        <Dialog name="Bottom" canClose={asks("bottom")} />
        <Dialog name="Middle" canClose={asks("middle")} />
        <Dialog name="Top" onClose={closed} />
      </>
    );
    leaveModals(leave);
    expect(closed).toHaveBeenCalledOnce();
    expect(answers.bottom).toBeUndefined();
    answers.middle();
    expect(leave).not.toHaveBeenCalled();
    answers.bottom();
    expect(leave).toHaveBeenCalledOnce();
  });
});
