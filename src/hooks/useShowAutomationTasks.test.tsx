// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { chooseShowAutomationTasks } from "../services/showAutomationTasks";
import { loadShowAutomationTasks, persist } from "../services/store";
import { useShowAutomationTasks } from "./useShowAutomationTasks";

vi.mock("../services/store", () => ({ loadShowAutomationTasks: vi.fn(), persist: vi.fn() }));

beforeEach(() => {
  vi.mocked(loadShowAutomationTasks).mockResolvedValue(false);
  vi.mocked(persist).mockReset().mockResolvedValue(undefined);
});
afterEach(cleanup);

it("follows and saves a choice made outside the list", async () => {
  const { result } = renderHook(() => useShowAutomationTasks());
  await waitFor(() => expect(result.current.show).toBe(false));
  await act(async () => expect(await chooseShowAutomationTasks(true)).toBe(true));
  expect(result.current.show).toBe(true);
  expect(persist).toHaveBeenCalledWith([["showAutomationTasks", true]]);
});

it("applies the user's choice even when it cannot be saved", async () => {
  vi.mocked(persist).mockRejectedValue(new Error("disk full"));
  const { result } = renderHook(() => useShowAutomationTasks());
  await waitFor(() => expect(result.current.show).toBe(false));
  await act(async () => expect(await chooseShowAutomationTasks(true)).toBe(false));
  expect(result.current.show).toBe(true);
  act(() => result.current.choose(false));
  expect(result.current.show).toBe(false);
  act(() => result.current.reveal());
  expect(result.current.show).toBe(true);
});
