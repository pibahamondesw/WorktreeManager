import { createContext } from "react";

/** Opens a web link beside the task it was clicked in; null outside a task. */
export const LinkBrowserContext = createContext<((url: string) => void) | null>(null);
