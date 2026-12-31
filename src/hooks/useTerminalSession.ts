import { RefObject, useCallback, useEffect, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { AgentId } from "../types";
import {
  terminalAttach,
  terminalDetach,
  terminalOpen,
  terminalResize,
  terminalWrite,
  TerminalEvent,
  TerminalOpenResult,
  TerminalStatus,
} from "../services/terminal";
import { xtermThemeFromCss } from "../components/terminal/xtermTheme";
import { loadWebglRenderer } from "../components/terminal/webglRenderer";
import { THEME_CHANGE_EVENT } from "../themes";
import { TYPOGRAPHY_CHANGE_EVENT, terminalFont } from "../appearance";
import { openInTaskBrowser } from "../services/taskBrowser";
import { observeResize } from "../observeResize";

export type SessionStatus = { kind: "connecting" } | TerminalStatus;

interface TerminalSessionArgs {
  taskId: string;
  agent: AgentId;
  folders: string[];
  branchName: string;
}

type Connect = (
  cols: number,
  rows: number,
  onEvent: (event: TerminalEvent) => void
) => Promise<TerminalOpenResult>;

/**
 * Mounts an xterm instance into `containerRef` and attaches it to the task's agent PTY session,
 * starting it when needed. The PTY outlives this hook: unmounting only detaches the webview sink.
 */
export function useTerminalSession(
  containerRef: RefObject<HTMLDivElement | null>,
  { taskId, agent, folders, branchName }: TerminalSessionArgs
) {
  const foldersKey = folders.join("\n");
  const connect = useCallback<Connect>(
    (cols, rows, onEvent) =>
      terminalOpen({
        taskId,
        agent,
        folders: foldersKey.split("\n"),
        branchName,
        cols,
        rows,
        onEvent,
      }),
    [taskId, agent, foldersKey, branchName]
  );
  return useXterm(containerRef, taskId, agent, connect, "Could not start the terminal");
}

/** Attaches to a repository script's existing PTY session (`setup:<repoId>`) without starting it. */
export function useScriptSession(
  containerRef: RefObject<HTMLDivElement | null>,
  taskId: string,
  session: string,
  generation: number
) {
  const connect = useCallback<Connect>(
    (cols, rows, onEvent) =>
      terminalAttach(taskId, session, onEvent).then((result) => {
        void terminalResize(taskId, session, cols, rows);
        return result;
      }),
    // A new run replaces the PTY session, so `generation` forces a fresh attach.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [taskId, session, generation]
  );
  return useXterm(containerRef, taskId, session, connect, "No output yet");
}

function useXterm(
  containerRef: RefObject<HTMLDivElement | null>,
  taskId: string,
  session: string,
  connect: Connect,
  failure: string
) {
  const [status, setStatus] = useState<SessionStatus>({ kind: "connecting" });
  const [error, setError] = useState<string | null>(null);
  const [inputError, setInputError] = useState<string | null>(null);
  const [selection, setSelection] = useState("");
  const termRef = useRef<Terminal | null>(null);
  const attachRef = useRef<() => Promise<void>>(async () => undefined);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const term = new Terminal({
      theme: xtermThemeFromCss(),
      ...terminalFont(),
      cursorBlink: true,
      scrollback: 5000,
      allowProposedApi: true,
      linkHandler: { activate: (_event, url) => openInTaskBrowser(taskId, url) },
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    loadWebglRenderer(term);
    const safeFit = () => {
      if (el.clientWidth > 0 && el.clientHeight > 0) fit.fit();
    };
    safeFit();
    termRef.current = term;

    let disposed = false;
    let attached = false;
    let attachment: number | null = null;
    const pending: string[] = [];

    const attach = async () => {
      attached = false;
      pending.length = 0;
      setStatus({ kind: "connecting" });
      setError(null);
      try {
        const result = await connect(term.cols, term.rows, (event) => {
          if (disposed) return;
          if (event.type === "data") {
            if (attached) term.write(event.data);
            else pending.push(event.data);
          } else {
            setStatus({ kind: "exited", code: event.code });
          }
        });
        if (disposed) {
          void terminalDetach(taskId, session, result.attachment);
          return;
        }
        attachment = result.attachment;
        if (result.replay) term.write(result.replay);
        pending.forEach((chunk) => term.write(chunk));
        pending.length = 0;
        attached = true;
        setInputError(null);
        setStatus(result.status);
        term.focus();
      } catch (e) {
        if (disposed) return;
        setError(typeof e === "string" ? e : failure);
        setStatus({ kind: "exited", code: null });
      }
    };
    attachRef.current = attach;
    void attach();

    const send = async (data: string) => {
      try {
        await terminalWrite(taskId, session, data);
        if (!disposed) setInputError(null);
      } catch (e) {
        if (!disposed) setInputError(String(e));
      }
    };
    const input = term.onData((data) => void send(data));
    const selecting = term.onSelectionChange(() => setSelection(term.getSelection()));
    const followTheme = () => {
      term.options.theme = xtermThemeFromCss();
    };
    window.addEventListener(THEME_CHANGE_EVENT, followTheme);
    const refit = () => {
      safeFit();
      void terminalResize(taskId, session, term.cols, term.rows);
    };
    const followTypography = () => {
      Object.assign(term.options, terminalFont());
      refit();
    };
    window.addEventListener(TYPOGRAPHY_CHANGE_EVENT, followTypography);
    const stopObserving = observeResize(el, refit);

    return () => {
      disposed = true;
      stopObserving();
      window.removeEventListener(THEME_CHANGE_EVENT, followTheme);
      window.removeEventListener(TYPOGRAPHY_CHANGE_EVENT, followTypography);
      input.dispose();
      selecting.dispose();
      setSelection("");
      if (attachment !== null) void terminalDetach(taskId, session, attachment);
      term.dispose();
      termRef.current = null;
    };
  }, [containerRef, taskId, session, connect, failure]);

  const restart = useCallback(async () => {
    termRef.current?.reset();
    await attachRef.current();
  }, []);

  const focus = useCallback(() => termRef.current?.focus(), []);

  const paste = useCallback((text: string) => {
    termRef.current?.paste(text);
    termRef.current?.focus();
  }, []);

  const clearSelection = useCallback(() => termRef.current?.clearSelection(), []);

  return {
    status,
    error,
    inputError: status.kind === "running" ? inputError : null,
    restart,
    focus,
    paste,
    selection,
    clearSelection,
  };
}
