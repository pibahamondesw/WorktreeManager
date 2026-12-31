// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { IdleSuspensionSetting } from "./IdleSuspensionSetting";

afterEach(cleanup);

it("changes the idle minutes and turns suspending off", () => {
  const onChange = vi.fn();
  render(<IdleSuspensionSetting minutes={60} onChange={onChange} />);
  const minutes = screen.getByLabelText("Idle minutes");
  fireEvent.change(minutes, { target: { value: "15" } });
  fireEvent.blur(minutes);
  expect(onChange).toHaveBeenLastCalledWith(15);
  fireEvent.click(screen.getByRole("switch", { name: "Suspend chats idle for" }));
  expect(onChange).toHaveBeenLastCalledWith(null);
});
