import { sessionRegistry } from "../embedded/sessionTransports";
import { closeTaskBrowser } from "./taskBrowser";

export function closeTaskSessions(taskId: string) {
  closeTaskBrowser(taskId);
  return sessionRegistry.closeAll(taskId);
}
