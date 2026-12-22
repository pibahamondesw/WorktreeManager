type Listener = (taskId: string, tab: string) => void;

const listeners = new Set<Listener>();

/** Tells the panes showing a tab that its chat was replaced from outside them. */
export function requestChatReattach(taskId: string, tab: string) {
  listeners.forEach((listener) => listener(taskId, tab));
}

export function onChatReattach(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
