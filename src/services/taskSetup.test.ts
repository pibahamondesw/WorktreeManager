import { expect, it } from "vitest";
import { Task } from "../types";
import {
  beginSetupRun,
  clearTaskSetup,
  endSetupRun,
  getPreparingTasks,
  initializeTaskSetup,
} from "./taskSetup";

const task = (id: string): Task => ({
  id,
  workspaceId: "w1",
  branchName: id,
  createdAt: "2026-12-07T00:00:00Z",
  members: [],
});

it("lists the tasks preparing, keeping the same set until one starts or finishes", () => {
  initializeTaskSetup(task("t1"), []);
  const preparing = getPreparingTasks();
  expect([...preparing]).toEqual(["t1"]);

  beginSetupRun(task("t1"));
  expect(getPreparingTasks()).toBe(preparing);
  endSetupRun("t1");
  expect(getPreparingTasks()).toBe(preparing);
  endSetupRun("t1");
  expect(getPreparingTasks().has("t1")).toBe(false);

  beginSetupRun(task("t2"));
  expect([...getPreparingTasks()]).toEqual(["t2"]);
  clearTaskSetup("t2");
  expect(getPreparingTasks().size).toBe(0);
  clearTaskSetup("t1");
});
