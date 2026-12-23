// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import "@testing-library/jest-dom/vitest";
import { JumpToLatest } from "./JumpToLatest";

afterEach(cleanup);

it("offers the way back only away from the bottom", () => {
  const onJump = vi.fn();
  const view = render(<JumpToLatest atBottom latestRow="1" onJump={onJump} />);
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  view.rerender(<JumpToLatest atBottom={false} latestRow="1" onJump={onJump} />);
  fireEvent.click(screen.getByRole("button", { name: "Jump to latest" }));
  expect(onJump).toHaveBeenCalledOnce();
});

it("tells when messages arrived while reading further up", () => {
  const view = render(<JumpToLatest atBottom latestRow="1" onJump={vi.fn()} />);
  view.rerender(<JumpToLatest atBottom={false} latestRow="2" onJump={vi.fn()} />);
  expect(screen.getByRole("button", { name: "New messages" })).toBeInTheDocument();
  view.rerender(<JumpToLatest atBottom latestRow="2" onJump={vi.fn()} />);
  view.rerender(<JumpToLatest atBottom={false} latestRow="2" onJump={vi.fn()} />);
  expect(screen.getByRole("button", { name: "Jump to latest" })).toBeInTheDocument();
});
