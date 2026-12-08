import { invoke } from "@tauri-apps/api/core";
import { AgentId } from "../types";
import { AgentDescriptor } from "./agents";

export interface ToolUpdate {
  name: string;
  installed: string | null;
  latest: string | null;
  /** The command that updates the tool, when the app knows how it was installed. */
  command: string | null;
  available: boolean;
}

export const checkToolUpdates = (clis: string[]) =>
  invoke<ToolUpdate[]>("tool_updates_check", { clis });

const running = new Map<string, Promise<ToolUpdate>>();
const agentChecks = new Map<AgentId, Promise<ToolUpdate | null>>();
const settledAgents = new Set<AgentId>();
const checkedAgents = new Map<AgentId, ToolUpdate | null>();

/** Concurrent requests for one tool share a single run of its update command. */
export function updateTool(name: string): Promise<ToolUpdate> {
  const pending =
    running.get(name) ??
    invoke<ToolUpdate>("tool_update", { name })
      .then((update) => {
        settledAgents.add(name);
        return update;
      })
      .finally(() => running.delete(name));
  running.set(name, pending);
  return pending;
}

/**
 * The update a chat should offer before its agent starts, checked once per app run. Settled once
 * the user updates or declines, and an update check that fails never holds a chat back.
 */
export function pendingAgentUpdate(agent: AgentId): Promise<ToolUpdate | null> {
  if (settledAgents.has(agent)) return Promise.resolve(null);
  let check = agentChecks.get(agent);
  if (!check) {
    check = checkToolUpdates([agent])
      .then((updates) => updates?.find((update) => update.available && update.command) ?? null)
      .catch(() => null)
      .then((update) => {
        checkedAgents.set(agent, update);
        return update;
      });
    agentChecks.set(agent, check);
  }
  return check.then((update) => (settledAgents.has(agent) ? null : update));
}

/** The offer once known without waiting: `undefined` while the agent's check hasn't finished. */
export function knownAgentUpdate(agent: AgentId): ToolUpdate | null | undefined {
  if (settledAgents.has(agent)) return null;
  return checkedAgents.get(agent);
}

/** Starts the checks of the agents that can chat, so opening a chat rarely waits on one. */
export function prefetchAgentUpdates(catalog: AgentDescriptor[]) {
  catalog
    .filter((agent) => agent.installed && agent.capabilities.headless)
    .forEach((agent) => void pendingAgentUpdate(agent.id));
}

export const settleAgentUpdate = (agent: AgentId) => settledAgents.add(agent);

export function resetAgentUpdatesForTests() {
  agentChecks.clear();
  settledAgents.clear();
  checkedAgents.clear();
  running.clear();
}
