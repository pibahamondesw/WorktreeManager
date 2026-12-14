import { useEffect, useRef, useState } from "react";
import { useWorkspaceTasks } from "../contexts/useWorkspaceTasks";
import { ChatTab, chatTabs } from "../services/chat";
import { conversationKey, loadTitles } from "./useChatTabs";
import { AgentId, Task } from "../types";

const MAX_TASKS = 8;

export interface TaskConversation {
  id: string;
  task: Task;
  agent: AgentId;
  conversationId: string;
  /** The title the task's tab shows; absent until the agent names the conversation. */
  title?: string;
  /** Position among the task's conversations, when it has several. */
  ordinal: number | null;
}

interface TaskTabs {
  tabs: ChatTab[];
  titles: Record<string, string>;
}

async function loadTaskTabs(task: Task): Promise<TaskTabs> {
  const folders = task.members.map((member) => member.path);
  const tabs = await chatTabs(task.id, task.agent ?? null, folders).catch((): ChatTab[] => []);
  const agents = [...new Set(tabs.filter((tab) => tab.conversationId).map((tab) => tab.agent))];
  const { titles } = await loadTitles(task.id, agents, folders);
  return { tabs, titles };
}

export const taskIdentifier = (task: Task) => task.linearIssueIdentifier ?? task.branchName;

const recency = (task: Task) => task.lastActiveAt ?? task.createdAt;

function matchTasks(tasks: Task[], query: string) {
  const term = query.trim().toLowerCase();
  return tasks
    .filter((task) =>
      [task.linearIssueIdentifier, task.linearIssueTitle, task.branchName].some((field) =>
        field?.toLowerCase().includes(term)
      )
    )
    .sort((a, b) => recency(b).localeCompare(recency(a)))
    .slice(0, MAX_TASKS);
}

function conversationsOf(task: Task, { tabs, titles }: TaskTabs): TaskConversation[] {
  const started = tabs.filter((tab) => tab.conversationId);
  return started.map((tab, index) => ({
    id: `${task.id}:${tab.agent}:${tab.conversationId}`,
    task,
    agent: tab.agent,
    conversationId: tab.conversationId!,
    title: titles[conversationKey(tab.agent, tab.conversationId!)],
    ordinal: started.length > 1 ? index + 1 : null,
  }));
}

/** The open conversations of the workspace's other tasks matching a query, most recent tasks first. */
export function useConversationSearch(query: string | null, currentTaskId: string) {
  const tasks = useWorkspaceTasks();
  const [tabsByTask, setTabsByTask] = useState<Record<string, TaskTabs>>({});
  const requested = useRef(new Set<string>());
  const searching = query !== null;
  const matching = searching
    ? matchTasks(
        tasks.filter((task) => task.id !== currentTaskId),
        query
      )
    : [];
  const missing = matching.filter((task) => !tabsByTask[task.id]);

  useEffect(() => {
    if (searching || !requested.current.size) return;
    requested.current = new Set();
    setTabsByTask({});
  }, [searching]);

  useEffect(() => {
    for (const task of missing) {
      if (requested.current.has(task.id)) continue;
      const batch = requested.current;
      batch.add(task.id);
      void loadTaskTabs(task).then(
        (loaded) =>
          batch === requested.current &&
          setTabsByTask((current) => ({ ...current, [task.id]: loaded }))
      );
    }
  });

  const conversations = matching.flatMap((task) =>
    conversationsOf(task, tabsByTask[task.id] ?? { tabs: [], titles: {} })
  );
  return { conversations, loading: missing.length > 0 };
}
