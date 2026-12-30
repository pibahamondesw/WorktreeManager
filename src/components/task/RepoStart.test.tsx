// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { RepoStartButtons, RepoStartProgress, StartControls } from "./RepoStart";
import { clearRepoStarts, updateRepoStart } from "../../services/repoStart";
import { ChatQuote } from "../chat/chatQuotes";

vi.mock("./ScriptOutput", () => ({
  ScriptOutput: ({ session, onQuote }: { session: string; onQuote?: (text: string) => void }) => (
    <button onClick={() => onQuote?.("listening")}>{session}</button>
  ),
}));

const api = { repoId: "r1", repoName: "api" };

function controlsFor(repos = [{ ...api, status: null }]) {
  return {
    list: vi.fn<StartControls["list"]>().mockResolvedValue(repos),
    start: vi.fn<StartControls["start"]>().mockResolvedValue(undefined),
    stop: vi.fn<StartControls["stop"]>().mockResolvedValue(undefined),
    stopAll: vi.fn<StartControls["stopAll"]>().mockResolvedValue(undefined),
  };
}

afterEach(() => {
  cleanup();
  clearRepoStarts("t1");
});

describe("RepoStartButtons", () => {
  const show = (controls: StartControls, repoCount = 1) => {
    const onError = vi.fn();
    render(
      <RepoStartButtons taskId="t1" repoCount={repoCount} controls={controls} onError={onError} />
    );
    return onError;
  };

  it("selects a variant without launching it and hides the selector during a run", async () => {
    const controls = controlsFor();
    controls.list.mockResolvedValue([{ ...api, status: null, variants: ["Local", "Snapshot"] }]);
    show(controls);
    const select = await screen.findByRole("combobox", { name: "Start variant for api" });
    expect(select).toHaveValue("Local");
    const button = screen.getByRole("button", { name: "Start Local" });
    expect(button).toHaveTextContent(/^Local$/);
    expect(button).toHaveAttribute("title", "Start Local");
    fireEvent.change(select, { target: { value: "Snapshot" } });
    expect(controls.start).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Start Snapshot" }));
    expect(controls.start).toHaveBeenCalledWith("t1", "r1", { variant: "Snapshot" });
    act(() => updateRepoStart("t1", { ...api, status: "running", run: 1, variant: "Snapshot" }));
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Stop Snapshot" })).toHaveAttribute(
      "title",
      "Stop Snapshot"
    );
    expect(button).toHaveTextContent(/^Snapshot$/);
  });

  it("turns Start into Stop while the script runs", async () => {
    const controls = controlsFor();
    show(controls);
    fireEvent.click(await screen.findByRole("button", { name: "Start api" }));
    expect(controls.start).toHaveBeenCalledExactlyOnceWith("t1", "r1", { variant: undefined });
    act(() => updateRepoStart("t1", { ...api, status: "running", run: 1 }));
    fireEvent.click(screen.getByRole("button", { name: "Stop api" }));
    expect(controls.stop).toHaveBeenCalledExactlyOnceWith("t1", "r1");
    act(() => updateRepoStart("t1", { ...api, status: "stopping", run: 1 }));
    expect(screen.getByRole("button", { name: "Stop api" })).toBeDisabled();
  });

  it("names the repository when the task has several and reports failures", async () => {
    const controls = controlsFor();
    controls.start.mockRejectedValueOnce(new Error("Setup is running")).mockRejectedValue("busy");
    const onError = show(controls, 2);
    const button = await screen.findByRole("button", { name: "Start api" });
    expect(button).toHaveTextContent(/^api$/);
    fireEvent.click(button);
    await waitFor(() => expect(onError).toHaveBeenLastCalledWith("Setup is running"));
    fireEvent.click(button);
    await waitFor(() => expect(onError).toHaveBeenLastCalledWith("busy"));
  });

  it("shows no button without a start script and reads the config again on focus", async () => {
    const controls = controlsFor([]);
    show(controls);
    await waitFor(() => expect(controls.list).toHaveBeenCalledTimes(1));
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    controls.list.mockResolvedValue([{ ...api, status: null }]);
    fireEvent.focus(window);
    expect(await screen.findByRole("button", { name: "Start api" })).toBeInTheDocument();
    controls.list.mockRejectedValue(new Error("deleting"));
    fireEvent.focus(window);
    await waitFor(() => expect(controls.list).toHaveBeenCalledTimes(3));
    expect(screen.getByRole("button", { name: "Start api" })).toBeInTheDocument();
  });
});

describe("RepoStartProgress", () => {
  it("shows the script to review and approves exactly that content", async () => {
    const controls = controlsFor();
    controls.start.mockRejectedValueOnce(new Error("Try again")).mockRejectedValueOnce("busy");
    updateRepoStart("t1", {
      ...api,
      status: "waiting",
      run: 0,
      script: "pnpm dev",
      reviewed: "hash",
      variant: "Local",
    });
    render(<RepoStartProgress taskId="t1" controls={controls} />);
    expect(screen.getByText("pnpm dev")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Approve and start" }));
    expect(controls.start).toHaveBeenCalledExactlyOnceWith("t1", "r1", {
      reviewed: "hash",
      variant: "Local",
    });
    expect(await screen.findByRole("alert")).toHaveTextContent("Try again");
    fireEvent.click(screen.getByRole("button", { name: "Approve and start" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("busy"));
  });

  it("offers the output, quotes it and can be dismissed only once it ends", () => {
    const onQuote = vi.fn<(quote: ChatQuote) => void>();
    updateRepoStart("t1", { ...api, status: "running", run: 1 });
    render(<RepoStartProgress taskId="t1" controls={controlsFor()} onQuote={onQuote} />);
    expect(screen.queryByRole("button", { name: /Dismiss/ })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Output" }));
    fireEvent.click(screen.getByRole("button", { name: "start:r1" }));
    expect(onQuote).toHaveBeenCalledOnce();
    act(() =>
      updateRepoStart("t1", { ...api, status: "error", run: 1, message: "Exited with code 1." })
    );
    expect(screen.getByText("Exited with code 1.")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss api start script" }));
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });
});
