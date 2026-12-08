// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { AutoDeleteFinishedSetting } from "./AutoDeleteFinishedSetting";

afterEach(cleanup);

it("turns deletion on with the shown days and off again", () => {
  const onChange = vi.fn();
  const view = render(<AutoDeleteFinishedSetting finishedDays={null} onChange={onChange} />);
  const toggle = screen.getByRole("checkbox", { name: /Delete tasks in Finished for/ });
  expect(screen.getByLabelText("Days in Finished")).toBeDisabled();
  fireEvent.click(toggle);
  expect(onChange).toHaveBeenLastCalledWith(30);
  view.rerender(<AutoDeleteFinishedSetting finishedDays={30} onChange={onChange} />);
  fireEvent.click(toggle);
  expect(onChange).toHaveBeenLastCalledWith(null);
});
