import {
  useShortcutActions,
  useShortcutLabels,
  dispatchShortcut,
  runShortcutAction,
} from "../../shortcuts/runtime";
import { ReactNode, useEffect, useRef, useState } from "react";
import { Button } from "../ui/Button";
import { AgentIcon, ChevronDownIcon, CloseIcon } from "../ui/Icons";
import {
  droppedImageAttachment,
  ImageAttachment,
  imageFiles,
  isImagePath,
  oversizedImages,
  readImage,
} from "./composerImages";
import {
  describeTextAttachment,
  isLargePaste,
  LARGE_PASTE_BYTES,
  PASTE_FILE_BYTES,
  TextAttachment,
  textAttachment,
  sendsAsFile,
  withTextAttachments,
} from "./composerPastes";
import { ChatQuote, QuoteLocation, quoteExcerpt, quoteOrigin, withQuotes } from "./chatQuotes";
import {
  ComposerReference,
  conversationReference,
  issueReference,
  linkedReferences,
  referenceLink,
  referenceLinks,
  SentReferenceContext,
  splitReferenceContext,
  withReference,
  withReferences,
} from "./composerReferences";
import { ImageViewer } from "./ImageViewer";
import { MenuOption, OptionMenu } from "./OptionMenu";
import { ComposerEditor, ComposerEditorHandle } from "./ComposerEditor";
import {
  insertCommand,
  insertMention,
  insertPaths,
  localCommand,
  withAsideCommand,
  menuTrigger,
  promptMemory,
  ComposerDraft,
  describeStashedDraft,
  StashedDraft,
  EMPTY_DRAFT,
  REVIEW_CHOICES,
  matchSlashCommands,
} from "./composerMenu";
import {
  acceptsImages,
  ChatImage,
  chatClipboardText,
  chatFileSearch,
  chatReadImage,
  ChatControls,
  ChatSetting,
  ChatStatus,
  CommandOption,
  effortsFor,
  FileMatch,
  QueuedEdit,
  ReviewTarget,
} from "../../services/chat";
import {
  AgentDescriptor,
  agentPresentation,
  describeAgent,
  chatAgents,
} from "../../services/agents";
import { useAgentCatalog } from "../../hooks/useAgentCatalog";
import { useFileDrop } from "../../hooks/useFileDrop";
import { IssueSearchState, useLinearIssueSearch } from "../../hooks/useLinearIssueSearch";
import { useLinear } from "../../contexts/useLinear";
import { useWorkspaceTasks } from "../../contexts/useWorkspaceTasks";
import { taskIdentifier, useConversationSearch } from "../../hooks/useConversationSearch";
import { AgentId } from "../../types";
import { bindingById, matches } from "../../shortcuts/catalog";
import { IS_WINDOWS } from "../../platform";

type Picker = "agent" | "model" | "effort" | "mode" | "review" | "drafts";

interface ComposerActions {
  send: (text: string, images: ChatImage[]) => Promise<void>;
  savePaste: (text: string) => Promise<string>;
  /** Runs a shell command in the chat's folder; the agent reads it with the next message. */
  runShell: (command: string) => Promise<void>;
  interrupt: () => Promise<void>;
  configure: (setting: ChatSetting) => Promise<void>;
  compact: (instructions?: string) => Promise<void>;
  review: (target: ReviewTarget) => Promise<void>;
  startFresh: () => Promise<void>;
  showUsage: () => void;
  showHooks: () => void;
  showMcp: () => void;
  switchAgent?: (agent: AgentId) => void;
  askAside?: (question: string) => void;
}

/** A queued message open in the composer; the draft returns when the edit ends. */
export interface QueuedMessageEdit {
  id: string;
  text: string;
  canSteer: boolean;
  keepText: (text: string) => void;
  finish: (edit: QueuedEdit) => Promise<void>;
}

/** Text for an empty composer, or added to the draft with `append`; a new key offers it again. */
export interface ComposerSeed {
  key: string;
  text: string;
  append?: boolean;
}

/** Quotes of the agent's replies, command output and script output, sent before the message. */
export interface ComposerQuotes {
  items: ChatQuote[];
  change: (update: (quotes: ChatQuote[]) => ChatQuote[]) => void;
  canShow: (quote: ChatQuote) => boolean;
  show: (location: QuoteLocation) => void;
}

interface ComposerProps {
  taskId: string;
  memoryKey: string;
  agent: AgentId;
  status: ChatStatus;
  controls: ChatControls;
  folders: string[];
  actions: ComposerActions;
  quotes: ComposerQuotes;
  queuedEdit?: QueuedMessageEdit;
  /** Fills an empty composer once per key, such as with a new conversation's first prompt. */
  seed?: ComposerSeed | null;
  onError: (message: string | null) => void;
}

const PICKER_LABEL: Record<Picker, string> = {
  agent: "Agent",
  model: "Model",
  effort: "Reasoning effort",
  mode: "Permissions",
  review: "Review",
  drafts: "Saved drafts",
};

const isPasteInlineShortcut = (event: KeyboardEvent) =>
  bindingById.get("chat.pasteInline")!.defaults.some((value) => matches(event, value));

const TRIGGER_LABEL = {
  slash: "Commands",
  mention: "Files",
  issue: "Linear issues",
  conversation: "Other tasks' conversations",
};

const ISSUE_SEARCH_EMPTY: Record<IssueSearchState, string> = {
  loading: "Searching Linear…",
  failed: "Couldn't load issues from Linear",
  done: "No matching issues",
};

const labelFor = (options: { id: string; label: string }[], id: string | null) =>
  options.find((option) => option.id === id)?.label ?? id;

export function Composer({
  taskId,
  memoryKey,
  agent,
  status,
  controls,
  folders,
  actions,
  quotes,
  queuedEdit,
  seed = null,
  onError,
}: ComposerProps) {
  const catalog = useAgentCatalog();
  const descriptor = describeAgent(agent, catalog);
  const agentLabel = descriptor.label;
  const tone = agentPresentation(agent).tone;
  const editorRef = useRef<ComposerEditorHandle>(null);
  const sendingRef = useRef(false);
  const [savedDraft] = useState(() => promptMemory.draft(memoryKey));
  const [text, setText] = useState(savedDraft.text);
  const [caret, setCaret] = useState(text.length);
  const [picker, setPicker] = useState<Picker | null>(null);
  const [dismissed, setDismissed] = useState<string | null>(null);
  const [active, setActive] = useState(0);
  const [browsed, setBrowsed] = useState(false);
  const [files, setFiles] = useState<FileMatch[]>([]);
  const [recall, setRecall] = useState<number | null>(null);
  const [images, setImages] = useState<ImageAttachment[]>(savedDraft.images);
  const [pastes, setPastes] = useState<TextAttachment[]>(savedDraft.pastes);
  const [previewedImageId, setPreviewedImageId] = useState<string | null>(null);
  const [stashed, setStashed] = useState<StashedDraft[]>(() => promptMemory.stashed(memoryKey));
  const [references, setReferences] = useState<ComposerReference[]>(savedDraft.references);
  const pasteInlineRef = useRef(false);
  const editId = queuedEdit?.id ?? null;
  const [shownEditId, setShownEditId] = useState<string | null>(null);
  const [setAside, setSetAside] = useState<ComposerDraft | null>(null);
  const [editedContext, setEditedContext] = useState<SentReferenceContext>({});
  const [offeredSeedKey, setOfferedSeedKey] = useState<string | null>(null);
  if (seed && seed.key !== offeredSeedKey) {
    setOfferedSeedKey(seed.key);
    const seeded = seed.append && text.trim() ? `${text.trimEnd()}\n\n${seed.text}` : seed.text;
    if ((seed.append || !text.trim()) && !queuedEdit) {
      setText(seeded);
      setCaret(seeded.length);
    }
  }
  if (editId !== shownEditId) {
    setShownEditId(editId);
    const edited = queuedEdit ? splitReferenceContext(queuedEdit.text) : null;
    setEditedContext(edited?.sent ?? {});
    const restored = edited ? { ...EMPTY_DRAFT, text: edited.text } : setAside;
    if (queuedEdit && !setAside) setSetAside({ text, images, pastes, references });
    if (!queuedEdit) setSetAside(null);
    if (restored) {
      setText(restored.text);
      setCaret(restored.text.length);
      setImages(restored.images);
      setPastes(restored.pastes);
      setReferences(restored.references);
    }
  }
  const dropTargetRef = useRef<HTMLDivElement>(null);
  const busy = status.kind === "busy";
  const ready = status.kind === "idle" || busy;
  const efforts = effortsFor(controls);
  const commandControls = actions.askAside
    ? { ...controls, commands: withAsideCommand(controls.commands) }
    : controls;
  const canAttach = ready && !queuedEdit && acceptsImages(controls);
  const attached = canAttach ? images : [];
  const previewedImage = attached.find((image) => image.id === previewedImageId);
  const canAttachText = ready && !queuedEdit;
  const attachedTexts = canAttachText ? pastes : [];
  const quoted = canAttachText ? quotes.items : [];
  const referenced = canAttachText ? linkedReferences(text, references) : [];
  const hasContext = Boolean(
    attached.length || attachedTexts.length || quoted.length || referenceLinks(text).length
  );
  const sendable = Boolean(text.trim() || hasContext);
  const shellCommand = queuedEdit || hasContext ? null : shellCommandOf(text);
  const linearConnected = useLinear() !== null;
  const otherTasks = useWorkspaceTasks().some((task) => task.id !== taskId);
  const trigger =
    picker || dismissed === text || shellCommand !== null
      ? null
      : menuTrigger(text, caret, {
          issues: linearConnected && canAttachText,
          conversations: otherTasks && canAttachText,
        });
  const mentionQuery = trigger?.kind === "mention" ? trigger.query : null;
  const issueSearch = useLinearIssueSearch(trigger?.kind === "issue" ? trigger.query : null);
  const conversationSearch = useConversationSearch(
    trigger?.kind === "conversation" ? trigger.query : null,
    taskId
  );
  const foldersKey = folders.join("\n");

  const keepEditText = queuedEdit?.keepText;
  useEffect(() => {
    if (keepEditText) keepEditText(text);
    else
      promptMemory.saveDraft(memoryKey, {
        text,
        images,
        pastes,
        references: linkedReferences(text, references),
      });
  }, [memoryKey, text, images, pastes, references, keepEditText]);

  useEffect(() => promptMemory.saveStashed(memoryKey, stashed), [memoryKey, stashed]);

  useEffect(() => {
    if (editId) requestAnimationFrame(() => editorRef.current?.focus());
  }, [editId]);

  useEffect(() => {
    if (ready && nothingFocused()) editorRef.current?.focus();
  }, [ready]);

  useEffect(() => {
    if (mentionQuery === null) return;
    let stale = false;
    const timer = setTimeout(() => {
      chatFileSearch(foldersKey.split("\n"), mentionQuery)
        .then((found) => !stale && setFiles(found))
        .catch(() => !stale && setFiles([]));
    }, 80);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [mentionQuery, foldersKey]);

  const slashCommands =
    trigger?.kind === "slash"
      ? matchSlashCommands(commandControls.commands, trigger.start, trigger.query)
      : [];
  const midMessageSlashWithoutMatches =
    trigger?.kind === "slash" && trigger.start > 0 && !slashCommands.length;

  const options: MenuOption[] = picker
    ? picker === "drafts"
      ? [...stashed].reverse().map(describeStashedDraft)
      : pickerOptions(picker, controls, efforts, agent, catalog)
    : trigger?.kind === "slash"
      ? slashCommands.map((command) => ({
          id: command.name,
          label: `/${command.name}`,
          hint: command.argumentHint,
          description: command.description,
        }))
      : trigger?.kind === "mention"
        ? files.map((file) => ({ id: file.path, label: file.name, description: file.path }))
        : trigger?.kind === "issue"
          ? issueSearch.issues.map((issue) => ({
              id: issue.id,
              label: issue.identifier,
              description: [issue.title, issue.stateName].filter(Boolean).join(" · "),
            }))
          : trigger?.kind === "conversation"
            ? conversationSearch.conversations.map((conversation) => ({
                id: conversation.id,
                label: taskIdentifier(conversation.task),
                description: [
                  conversation.title ??
                    (conversation.ordinal ? `chat ${conversation.ordinal}` : undefined),
                  conversation.task.linearIssueTitle,
                  describeAgent(conversation.agent, catalog).label,
                ]
                  .filter(Boolean)
                  .join(" · "),
              }))
            : [];
  const menuOpen = picker !== null || (trigger !== null && !midMessageSlashWithoutMatches);
  const activeIndex = Math.min(active, Math.max(0, options.length - 1));

  /**
   * `#` and `&` are common in prose (`PR #42`), so Enter only picks an option the user chose, or
   * one whose label starts with what follows the trigger; the menu highlights only that option.
   */
  const picksOnEnter = (option: MenuOption) =>
    (trigger?.kind !== "issue" && trigger?.kind !== "conversation") ||
    browsed ||
    option.label.toLowerCase().startsWith(trigger.query.toLowerCase());
  const enterPicks = !!options[activeIndex] && picksOnEnter(options[activeIndex]);

  const focus = (nextCaret?: number) =>
    requestAnimationFrame(() => editorRef.current?.focus(nextCaret));

  const showQuote = ({ rowKey, text }: ChatQuote) =>
    rowKey === undefined ? undefined : () => quotes.show({ rowKey, text });
  const quoteCount = quotes.items.length;
  const quoteCountRef = useRef(quoteCount);
  useEffect(() => {
    if (quoteCount > quoteCountRef.current) focus();
    quoteCountRef.current = quoteCount;
  }, [quoteCount]);

  const update = (next: string, nextCaret = next.length) => {
    setText(next);
    setCaret(nextCaret);
    setActive(0);
    setBrowsed(false);
    setRecall(null);
    focus(nextCaret);
  };

  const run = async (action: () => Promise<void>) => {
    onError(null);
    try {
      await action();
    } catch (e) {
      onError(String(e));
    }
  };

  const configure = (setting: "model" | "effort" | "mode", value: string) =>
    run(() => actions.configure({ kind: setting, value } as ChatSetting));

  const openPicker = (next: Picker) => {
    setPicker(next);
    setActive(0);
    setBrowsed(false);
    focus();
  };

  const runCommand = (command: CommandOption) => {
    const action = command.action;
    if (action.kind === "insert") return update(action.text);
    if (action.kind === "aside") return update(`/${command.name} `);
    update("");
    if (action.kind === "model" || action.kind === "effort") openPicker(action.kind);
    else if (action.kind === "mode") void configure("mode", action.mode);
    else if (action.kind === "compact") void run(() => actions.compact());
    else if (action.kind === "review") openPicker("review");
    else if (action.kind === "status") actions.showUsage();
    else if (action.kind === "hooks") actions.showHooks();
    else if (action.kind === "mcp") actions.showMcp();
    else void run(actions.startFresh);
  };

  const pickReview = (choice: string) => {
    if (choice === "uncommitted")
      return void run(() => actions.review({ type: "uncommittedChanges" }));
    update(`/review ${choice} `);
  };

  const draftIsEmpty = !text.trim() && !images.length && !pastes.length && !quotes.items.length;

  const stashDraft = () => {
    const draft = {
      id: crypto.randomUUID(),
      text,
      images,
      pastes,
      references: linkedReferences(text, references),
      quotes: quotes.items,
    };
    setStashed((current) => [...current, draft]);
    setImages([]);
    setPastes([]);
    setReferences([]);
    quotes.change(() => []);
    update("");
  };

  const restoreDraft = (id: string) => {
    const draft = stashed.find((entry) => entry.id === id);
    if (!draft) return;
    if (!draftIsEmpty) stashDraft();
    setStashed((current) => current.filter((entry) => entry.id !== id));
    setImages(draft.images);
    setPastes(draft.pastes);
    setReferences(draft.references);
    quotes.change(() => draft.quotes);
    update(draft.text);
  };

  const stashOrRestore = () => {
    if (queuedEdit) runShortcutAction("app.settings");
    else if (!draftIsEmpty) stashDraft();
    else if (stashed.length === 1) restoreDraft(stashed[0].id);
    else if (stashed.length > 1) openPicker("drafts");
    else runShortcutAction("app.settings");
  };

  const pick = (option: MenuOption) => {
    if (picker) {
      setPicker(null);
      if (picker === "review") pickReview(option.id);
      else if (picker === "drafts") restoreDraft(option.id);
      else if (picker === "agent") actions.switchAgent?.(option.id as AgentId);
      else {
        void configure(picker, option.id);
        focus();
      }
    } else if (trigger?.kind === "slash") {
      const command = slashCommands.find((c) => c.name === option.id);
      if (command?.action.kind === "insert" && trigger.start > 0) {
        const next = insertCommand(text, trigger.start, caret, command.action.text);
        update(next.text, next.caret);
      } else if (command) runCommand(command);
    } else if (trigger?.kind === "mention") {
      const next = insertMention(text, trigger.start, caret, option.id);
      update(next.text, next.caret);
    } else if (trigger?.kind === "issue") {
      const issue = issueSearch.issues.find((candidate) => candidate.id === option.id);
      if (issue) insertReference(trigger.start, issueReference(issue));
    } else if (trigger?.kind === "conversation") {
      const conversation = conversationSearch.conversations.find(
        (candidate) => candidate.id === option.id
      );
      if (conversation)
        insertReference(
          trigger.start,
          conversationReference(conversation, describeAgent(conversation.agent, catalog).label)
        );
    }
  };

  /** Replaces the typed trigger with the reference's link, which the editor shows as a chip. */
  const insertReference = (start: number, reference: ComposerReference) => {
    setReferences((current) => withReference(current, reference));
    const link = `${referenceLink(reference)} `;
    update(`${text.slice(0, start)}${link}${text.slice(caret)}`, start + link.length);
  };

  const attach = async (files: File[]) => {
    if (!canAttach || !files.length) return;
    const oversized = oversizedImages(files);
    if (oversized.length) {
      onError(`Images must be 10 MB or smaller: ${oversized.map((f) => f.name).join(", ")}`);
    }
    const accepted = files.filter((file) => !oversized.includes(file));
    try {
      const added = await Promise.all(accepted.map(readImage));
      setImages((current) => [...current, ...added]);
    } catch (e) {
      onError(String(e));
    }
  };

  const onPaste = (e: ClipboardEvent) => {
    const files = imageFiles(e.clipboardData?.files);
    if (canAttach && files.length) {
      e.preventDefault();
      return void attach(files);
    }
    const inline = pasteInlineRef.current;
    pasteInlineRef.current = false;
    const pasted = e.clipboardData?.getData("text/plain") ?? "";
    if (inline || !canAttachText || !isLargePaste(pasted)) return;
    e.preventDefault();
    setPastes((current) => [...current, textAttachment(pasted)]);
  };

  const pasteInline = async () => {
    try {
      editorRef.current?.insert(await chatClipboardText());
    } catch (e) {
      onError(String(e));
    }
  };

  const attachDroppedImages = async (paths: string[]) => {
    const results = await Promise.allSettled(paths.map(chatReadImage));
    const added = results.flatMap((r) => (r.status === "fulfilled" ? [r.value] : []));
    const failures = results.flatMap((r) => (r.status === "rejected" ? [String(r.reason)] : []));
    if (failures.length) onError(failures.join("\n"));
    if (added.length) setImages((current) => [...current, ...added.map(droppedImageAttachment)]);
  };

  const dropPaths = (paths: string[]) => {
    const imagePaths = canAttach ? paths.filter(isImagePath) : [];
    const mentioned = paths.filter((path) => !imagePaths.includes(path));
    if (mentioned.length) {
      const next = insertPaths(text, caret, mentioned);
      update(next.text, next.caret);
    } else focus();
    if (imagePaths.length) void attachDroppedImages(imagePaths);
  };

  const dragging = useFileDrop(dropTargetRef, dropPaths, ready);

  const finishEdit = async (edit: QueuedMessageEdit, change: QueuedEdit) => {
    if (sendingRef.current) return;
    sendingRef.current = true;
    onError(null);
    try {
      await edit.finish(change);
    } catch (e) {
      onError(String(e));
    } finally {
      sendingRef.current = false;
    }
  };
  const saveEdit = (steer: boolean) => {
    const message = text.trim();
    if (queuedEdit && message && ready)
      void finishEdit(queuedEdit, {
        text: withReferences(message, references, editedContext),
        steer,
      });
  };
  const cancelEdit = () => queuedEdit && void finishEdit(queuedEdit, {});

  const runShell = async (command: string) => {
    if (!command || sendingRef.current) return;
    sendingRef.current = true;
    onError(null);
    const draft = text;
    promptMemory.remember(memoryKey, text.trim());
    update("");
    try {
      await actions.runShell(command);
    } catch (e) {
      setText((current) => current || draft);
      onError(String(e));
    } finally {
      sendingRef.current = false;
    }
  };

  const submit = async () => {
    if (queuedEdit) return saveEdit(false);
    const message = text.trim();
    if (!sendable || !ready) return;
    if (shellCommand !== null) return runShell(shellCommand);
    const local = hasContext ? null : localCommand(message, commandControls);
    if (local) {
      update("");
      if (local.kind === "picker") openPicker(local.picker);
      else if (local.kind === "configure") void configure(local.setting, local.value);
      else if (local.kind === "compact") void run(() => actions.compact(local.instructions));
      else if (local.kind === "reviewPicker") openPicker("review");
      else if (local.kind === "review") void run(() => actions.review(local.target));
      else if (local.kind === "status") actions.showUsage();
      else if (local.kind === "hooks") actions.showHooks();
      else if (local.kind === "mcp") actions.showMcp();
      else if (local.kind === "aside") actions.askAside?.(local.question);
      else void run(actions.startFresh);
      return;
    }
    if (sendingRef.current) return;
    sendingRef.current = true;
    onError(null);
    const draft = { text, images, pastes, references };
    if (message) promptMemory.remember(memoryKey, message);
    setImages([]);
    setPastes([]);
    setReferences([]);
    quotes.change((current) => current.filter((quote) => !quoted.includes(quote)));
    update("");
    try {
      const sentTexts = await Promise.all(
        attachedTexts.map(async (paste) =>
          sendsAsFile(paste) ? { ...paste, path: await actions.savePaste(paste.text) } : paste
        )
      );
      await actions.send(
        withTextAttachments(withQuotes(withReferences(message, referenced), quoted), sentTexts),
        attached.map(({ mediaType, data }) => ({ mediaType, data }))
      );
    } catch (e) {
      setText((current) => current || draft.text);
      setImages((current) => (current.length ? current : draft.images));
      setPastes((current) => (current.length ? current : draft.pastes));
      setReferences((current) => (current.length ? current : draft.references));
      quotes.change((current) => (current.length ? current : quoted));
      onError(String(e));
    } finally {
      sendingRef.current = false;
    }
  };

  const recallHistory = (direction: -1 | 1) => {
    const entries = promptMemory.history(memoryKey);
    if (!entries.length) return false;
    const current = recall ?? entries.length;
    const next = Math.max(0, Math.min(entries.length, current + direction));
    const value = next === entries.length ? "" : entries[next];
    setText(value);
    setCaret(value.length);
    setRecall(next === entries.length ? null : next);
    focus(value.length);
    return true;
  };

  const shortcutLabel = useShortcutLabels();
  const [focused, setFocused] = useState(false);
  useShortcutActions(
    {
      "chat.agent": { handler: () => openPicker("agent"), enabled: !!actions.switchAgent },
      "chat.mode": { handler: () => openPicker("mode") },
      "chat.model": { handler: () => openPicker("model") },
      "chat.effort": { handler: () => openPicker("effort"), enabled: efforts.length > 0 },
      "chat.stash": { handler: stashOrRestore },
    },
    focused
  );
  const onKeyDown = (e: KeyboardEvent, caretAt: number) => {
    if (e.isComposing) return;
    pasteInlineRef.current = false;
    if (isPasteInlineShortcut(e)) {
      if (IS_WINDOWS) pasteInlineRef.current = true;
      else {
        e.preventDefault();
        void pasteInline();
      }
      return;
    }
    dispatchShortcut(e);
    if (e.defaultPrevented) return;
    if (menuOpen) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const step = e.key === "ArrowDown" ? 1 : -1;
        setActive((activeIndex + step + options.length) % Math.max(1, options.length));
        setBrowsed(true);
        return;
      }
      if ((e.key === "Enter" && !e.shiftKey) || e.key === "Tab") {
        if (options[activeIndex] && (e.key === "Tab" || enterPicks)) {
          e.preventDefault();
          pick(options[activeIndex]);
          return;
        }
      }
      if (picker && /^[1-9]$/.test(e.key) && options[Number(e.key) - 1]) {
        e.preventDefault();
        pick(options[Number(e.key) - 1]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setPicker(null);
        setDismissed(text);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void submit();
    } else if (e.key === "Escape") {
      e.preventDefault();
      if (queuedEdit) cancelEdit();
      else if (busy) void run(actions.interrupt);
      else editorRef.current?.blur();
    } else if (e.key === "ArrowUp" && caretAt === 0 && !e.shiftKey) {
      if (recallHistory(-1)) e.preventDefault();
    } else if (e.key === "ArrowDown" && recall !== null && !e.shiftKey) {
      if (recallHistory(1)) e.preventDefault();
    }
  };

  const placeholder = queuedEdit
    ? "Edit the queued message (Esc to cancel)"
    : status.kind === "starting"
      ? `Starting ${agentLabel}…`
      : busy
        ? `${agentLabel} is working — messages you send now run after this turn${descriptor.capabilities.steer ? " unless you steer them" : ""} (Esc to stop)`
        : `Message ${agentLabel} — / for commands, ! to run a shell command, @ for files${linearConnected ? ", # for Linear issues" : ""}${otherTasks ? ", & for other tasks' conversations" : ""}${canAttach ? ", paste images" : ""}`;

  return (
    <div
      data-shortcut-context="chat"
      onFocus={() => setFocused(true)}
      onBlur={(e) => setFocused(e.currentTarget.contains(e.relatedTarget))}
      className="max-w-3xl mx-auto flex flex-col gap-1.5"
    >
      <div className="relative">
        {menuOpen && (
          <OptionMenu
            label={picker ? PICKER_LABEL[picker] : TRIGGER_LABEL[trigger!.kind]}
            options={options}
            active={enterPicks ? activeIndex : -1}
            numbered={picker !== null}
            empty={
              trigger?.kind === "mention"
                ? "No matching files"
                : trigger?.kind === "issue"
                  ? ISSUE_SEARCH_EMPTY[issueSearch.state]
                  : trigger?.kind === "conversation"
                    ? conversationSearch.loading
                      ? "Loading conversations…"
                      : "No matching conversations"
                    : undefined
            }
            onHover={(index) => {
              setActive(index);
              setBrowsed(true);
            }}
            onPick={pick}
          />
        )}
        <div
          ref={dropTargetRef}
          className={`rounded-lg bg-bg-secondary border ${tone.focus} ${
            dragging ? "border-accent" : "border-border"
          }`}
        >
          {attached.length > 0 && (
            <ul aria-label="Attached images" className="flex flex-wrap gap-2 px-3 pt-2">
              {attached.map((image) => (
                <li key={image.id} className="relative group">
                  <button
                    type="button"
                    aria-label={`Preview ${image.name}`}
                    title={image.name}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => setPreviewedImageId(image.id)}
                    className="block rounded-md cursor-zoom-in"
                  >
                    <img
                      src={image.url}
                      alt={image.name}
                      className="h-14 w-14 rounded-md object-cover border border-border"
                    />
                  </button>
                  <button
                    type="button"
                    aria-label={`Remove ${image.name}`}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => setImages((current) => current.filter((i) => i.id !== image.id))}
                    className="absolute -top-1.5 -right-1.5 h-4 w-4 flex items-center justify-center rounded-full bg-bg-primary border border-border text-text-secondary hover:text-text-primary cursor-pointer"
                  >
                    <CloseIcon size={8} />
                  </button>
                </li>
              ))}
            </ul>
          )}
          {previewedImage && (
            <ImageViewer
              src={previewedImage.url}
              name={previewedImage.name}
              onClose={() => setPreviewedImageId(null)}
            />
          )}
          {attachedTexts.length > 0 && (
            <ul aria-label="Attached text" className="flex flex-wrap gap-2 px-3 pt-2">
              {attachedTexts.map((paste) => (
                <li
                  key={paste.id}
                  title={`Pastes of ${LARGE_PASTE_BYTES / 1024} KB or more attach as text, sent as a file from ${PASTE_FILE_BYTES / 1024} KB. ${shortcutLabel("chat.pasteInline")} pastes inline.`}
                  className="flex items-center gap-1.5 rounded-md border border-border pl-2 pr-1 py-1 text-xs text-text-secondary"
                >
                  {describeTextAttachment(paste)}
                  <button
                    type="button"
                    aria-label={`Remove ${describeTextAttachment(paste)}`}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => setPastes((current) => current.filter((p) => p.id !== paste.id))}
                    className="h-4 w-4 flex items-center justify-center rounded-full text-text-secondary hover:text-text-primary cursor-pointer"
                  >
                    <CloseIcon size={8} />
                  </button>
                </li>
              ))}
            </ul>
          )}
          {quoted.length > 0 && (
            <ul aria-label="Quotes" className="flex flex-wrap gap-2 px-3 pt-2">
              {quoted.map((quote) => (
                <QuoteChip
                  key={quote.id}
                  quote={quote}
                  canShow={quotes.canShow(quote)}
                  onShow={showQuote(quote)}
                  onRemove={() =>
                    quotes.change((current) => current.filter((q) => q.id !== quote.id))
                  }
                />
              ))}
            </ul>
          )}
          {queuedEdit && (
            <p className="px-3 pt-2 text-xs text-accent">
              Editing a queued message; it waits until you save it.
            </p>
          )}
          {shellCommand !== null && (
            <p className="px-3 pt-2 text-xs text-accent">
              Shell command: runs in {folderName(folders[0])}, and {agentLabel} reads its output
              with your next message.
            </p>
          )}
          <ComposerEditor
            ref={editorRef}
            label={queuedEdit ? "Queued message" : `Message ${agentLabel}`}
            value={text}
            onChange={(value, nextCaret) => {
              setText(value);
              setCaret(nextCaret);
              setActive(0);
              setBrowsed(false);
              setRecall(null);
              setDismissed(null);
            }}
            onSelect={setCaret}
            onBlur={() => setPicker(null)}
            onKeyDown={onKeyDown}
            onPaste={onPaste}
            disabled={!ready}
            placeholder={placeholder}
          />
          <div className="flex items-center gap-1 px-1.5 pb-1.5">
            {actions.switchAgent && (
              <Chip
                label="Agent"
                shortcut={shortcutLabel("chat.agent")}
                value={agentLabel}
                tone={tone}
                icon={<AgentIcon agent={agent} />}
                onClick={() => openPicker("agent")}
              />
            )}
            {controls.modes.length > 0 && (
              <Chip
                label="Permissions"
                shortcut={shortcutLabel("chat.mode")}
                value={labelFor(controls.modes, controls.mode) ?? "Mode"}
                highlighted={controls.mode === "plan"}
                onClick={() => openPicker("mode")}
              />
            )}
            {controls.models.length > 0 && (
              <Chip
                label="Model"
                shortcut={shortcutLabel("chat.model")}
                value={labelFor(controls.models, controls.model) ?? "Model"}
                onClick={() => openPicker("model")}
              />
            )}
            {efforts.length > 0 && (
              <Chip
                label="Reasoning effort"
                shortcut={shortcutLabel("chat.effort")}
                value={controls.effort ?? "effort"}
                onClick={() => openPicker("effort")}
              />
            )}
            {stashed.length > 0 && !queuedEdit && (
              <Chip
                label="Restore a saved draft"
                value={`${stashed.length} saved draft${stashed.length === 1 ? "" : "s"}`}
                onClick={() => openPicker("drafts")}
              />
            )}
            <span className="ml-auto flex items-center gap-2">
              {controls.context && (
                <button
                  type="button"
                  aria-label={`Context ${contextPercent(controls.context)}% used. Show plan usage and limits`}
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={actions.showUsage}
                  className="rounded-md px-1 cursor-pointer hover:bg-bg-hover"
                >
                  <ContextRing {...controls.context} />
                </button>
              )}
              {queuedEdit ? (
                <>
                  <Button
                    type="button"
                    variant="secondary"
                    className="h-7 px-3 text-xs"
                    onClick={cancelEdit}
                  >
                    Cancel
                  </Button>
                  {queuedEdit.canSteer && busy && (
                    <Button
                      type="button"
                      variant="secondary"
                      className="h-7 px-3 text-xs"
                      title="Save it and send it now, redirecting the turn in progress"
                      disabled={!text.trim()}
                      onClick={() => saveEdit(true)}
                    >
                      Steer
                    </Button>
                  )}
                  <Button
                    type="button"
                    className="h-7 px-3 text-xs"
                    title={busy ? "Save it to run after this turn" : "Save it and send it now"}
                    disabled={!text.trim() || !ready}
                    onClick={() => saveEdit(false)}
                  >
                    Save
                  </Button>
                </>
              ) : (
                <>
                  {busy && (
                    <Button
                      type="button"
                      variant="secondary"
                      className="h-7 px-3 text-xs"
                      onClick={() => void run(actions.interrupt)}
                    >
                      Stop
                    </Button>
                  )}
                  {(!busy || sendable) && (
                    <Button
                      type="button"
                      className="h-7 px-3 text-xs"
                      disabled={!sendable || !ready || shellCommand === ""}
                      onClick={() => void submit()}
                    >
                      {shellCommand === null ? "Send" : "Run command"}
                    </Button>
                  )}
                </>
              )}
            </span>
          </div>
        </div>
      </div>
    </div>
  );
}

/** The command a draft starting with `!` runs, or null for a message. */
function shellCommandOf(text: string): string | null {
  const draft = text.trimStart();
  return draft.startsWith("!") ? draft.slice(1).trim() : null;
}

const folderName = (folder?: string) =>
  folder?.split(/[\\/]/).filter(Boolean).at(-1) ?? "the task's folder";

const nothingFocused = () => !document.activeElement || document.activeElement === document.body;

function pickerOptions(
  picker: Exclude<Picker, "drafts">,
  controls: ChatControls,
  efforts: string[],
  agent: AgentId,
  catalog: AgentDescriptor[]
): MenuOption[] {
  if (picker === "review") return REVIEW_CHOICES;
  if (picker === "agent")
    return chatAgents(catalog, agent).map((id) => ({
      id,
      label: describeAgent(id, catalog).label,
      selected: id === agent,
    }));
  if (picker === "model")
    return controls.models.map((model) => ({
      id: model.id,
      label: model.label,
      description: model.description,
      selected: model.id === controls.model,
    }));
  if (picker === "effort")
    return efforts.map((effort) => ({
      id: effort,
      label: effort,
      selected: effort === controls.effort,
    }));
  return controls.modes.map((mode) => ({
    id: mode.id,
    label: mode.label,
    description: mode.description,
    selected: mode.id === controls.mode,
  }));
}

function QuoteChip({
  quote,
  canShow,
  onShow,
  onRemove,
}: {
  quote: ChatQuote;
  canShow: boolean;
  /** Absent when the quote comes from outside the conversation. */
  onShow?: () => void;
  onRemove: () => void;
}) {
  const excerpt = quoteExcerpt(quote);
  const origin = quoteOrigin(quote);
  const content = (
    <>
      {origin && <span className="font-mono text-text-muted">{origin} · </span>}
      {excerpt}
    </>
  );
  const quoteClass = "min-w-0 max-w-80 truncate border-l-2 border-accent pl-1.5 text-left";
  return (
    <li className="flex min-w-0 max-w-full items-center gap-1 rounded-md border border-border pl-1.5 pr-1 py-1 text-xs text-text-secondary">
      {onShow ? (
        <button
          type="button"
          aria-label={`Show “${excerpt}” in the conversation`}
          title={
            canShow
              ? "Show in the conversation"
              : "The quoted text is no longer in the conversation"
          }
          disabled={!canShow}
          onMouseDown={(e) => e.preventDefault()}
          onClick={onShow}
          className={`${quoteClass} enabled:cursor-pointer enabled:hover:text-text-primary`}
        >
          {content}
        </button>
      ) : (
        <span title={`From the output of the ${origin} script`} className={quoteClass}>
          {content}
        </span>
      )}
      <button
        type="button"
        aria-label={`Remove quote “${excerpt}”`}
        onMouseDown={(e) => e.preventDefault()}
        onClick={onRemove}
        className="h-4 w-4 shrink-0 flex items-center justify-center rounded-full text-text-secondary hover:text-text-primary cursor-pointer"
      >
        <CloseIcon size={8} />
      </button>
    </li>
  );
}

function Chip({
  label,
  value,
  shortcut,
  highlighted,
  tone,
  icon,
  onClick,
}: {
  label: string;
  value: string;
  shortcut?: string;
  highlighted?: boolean;
  tone?: { chip: string };
  icon?: ReactNode;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      aria-label={`${label}: ${value}`}
      title={shortcut ? `${label} (${shortcut})` : label}
      onMouseDown={(e) => e.preventDefault()}
      onClick={onClick}
      className={`h-6 flex items-center gap-1 px-2 rounded-md text-[0.6875rem] cursor-pointer transition-colors ${
        tone
          ? `${tone.chip} font-medium`
          : highlighted
            ? "bg-accent/15 text-accent-hover"
            : "text-text-secondary hover:text-text-primary hover:bg-bg-hover"
      }`}
    >
      {icon}
      <span className="max-w-[160px] truncate">{value}</span>
      <ChevronDownIcon className="opacity-50" />
    </button>
  );
}

const contextRatio = ({ used, max }: { used: number; max: number }) =>
  max > 0 ? Math.min(1, used / max) : 0;
const contextPercent = (context: { used: number; max: number }) =>
  Math.round(contextRatio(context) * 100);

function ContextRing({ used, max }: { used: number; max: number }) {
  const ratio = contextRatio({ used, max });
  const radius = 6;
  const circumference = 2 * Math.PI * radius;
  const tone = ratio > 0.85 ? "text-danger" : ratio > 0.6 ? "text-warning" : "text-text-muted";
  const percent = contextPercent({ used, max });
  return (
    <span
      title={`Context: ${used.toLocaleString()} of ${max.toLocaleString()} tokens (${percent}%). /compact frees space; click for plan usage.`}
      className={`flex items-center gap-1 text-[0.6875rem] ${tone}`}
    >
      <svg width="16" height="16" viewBox="0 0 16 16" className="-rotate-90">
        <circle
          cx="8"
          cy="8"
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeOpacity="0.25"
          strokeWidth="2"
        />
        <circle
          cx="8"
          cy="8"
          r={radius}
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeDasharray={circumference}
          strokeDashoffset={circumference * (1 - ratio)}
          className="transition-[stroke-dashoffset] duration-300 ease-enter motion-reduce:transition-none"
        />
      </svg>
      {percent}%
    </span>
  );
}
