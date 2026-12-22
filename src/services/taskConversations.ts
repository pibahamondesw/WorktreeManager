import { AgentId } from "../types";
import { cachedAgentCatalog, chatAgents, describeAgent, loadAgentCatalog } from "./agents";
import { chatSessions, ChatSessionSummary } from "./chat";

export interface AgentSession extends ChatSessionSummary {
  agent: AgentId;
  canRename: boolean;
  canArchive: boolean;
}

export interface MergedSessions {
  sessions: AgentSession[];
  errors: string[];
}

/**
 * Every installed agent's conversations in this worktree, newest first; one agent failing hides
 * only its own.
 */
export async function loadSessions(
  taskId: string,
  agent: AgentId | null,
  folders: string[]
): Promise<MergedSessions> {
  const catalog = await loadAgentCatalog().catch(cachedAgentCatalog);
  const agents = chatAgents(catalog, agent);
  const results = await Promise.allSettled(agents.map((id) => chatSessions(taskId, id, folders)));
  const merged: MergedSessions = { sessions: [], errors: [] };
  results.forEach((result, index) => {
    const owner = agents[index];
    if (result.status === "rejected") {
      merged.errors.push(`${describeAgent(owner, catalog).label}: ${String(result.reason)}`);
      return;
    }
    const { canRename, canArchive } = result.value;
    for (const session of result.value.sessions)
      merged.sessions.push({
        ...session,
        current: session.current && owner === agent,
        agent: owner,
        canRename,
        canArchive,
      });
  });
  merged.sessions.sort((a, b) => b.updatedAt - a.updatedAt);
  return merged;
}
