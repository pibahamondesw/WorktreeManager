import { Ref, useEffect, useImperativeHandle, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  Annotation,
  Compartment,
  EditorState,
  Prec,
  RangeSetBuilder,
  Transaction,
} from "@codemirror/state";
import {
  Decoration,
  DecorationSet,
  EditorView,
  ViewPlugin,
  ViewUpdate,
  WidgetType,
  keymap,
  placeholder as placeholderText,
} from "@codemirror/view";
import { history, historyKeymap, standardKeymap } from "@codemirror/commands";
import { HighlightStyle, syntaxHighlighting, syntaxTree } from "@codemirror/language";
import { markdown } from "@codemirror/lang-markdown";
import { languages } from "@codemirror/language-data";
import { tags } from "@lezer/highlight";
import { referenceSpans } from "./composerReferences";
import { ReferenceChip } from "./ReferenceChip";

export interface ComposerEditorHandle {
  focus: (caret?: number) => void;
  blur: () => void;
  insert: (text: string) => void;
}

export interface ComposerEditorProps {
  ref?: Ref<ComposerEditorHandle>;
  label: string;
  value: string;
  placeholder: string;
  disabled: boolean;
  onChange: (value: string, caret: number) => void;
  onSelect: (caret: number) => void;
  onKeyDown: (event: KeyboardEvent, caret: number) => void;
  onPaste: (event: ClipboardEvent) => void;
  onBlur: () => void;
}

type EditorHandlers = Pick<
  ComposerEditorProps,
  "onChange" | "onSelect" | "onKeyDown" | "onPaste" | "onBlur"
>;

const externalValue = Annotation.define<boolean>();
const settings = new Compartment();

const settingsExtension = (label: string, placeholder: string, disabled: boolean) => [
  EditorView.editable.of(!disabled),
  EditorState.readOnly.of(disabled),
  placeholderText(placeholder),
  EditorView.contentAttributes.of({
    "aria-label": label,
    ...(disabled ? { "aria-disabled": "true" } : {}),
  }),
];

const highlightStyle = HighlightStyle.define([
  { tag: tags.keyword, color: "var(--syntax-keyword)" },
  {
    tag: [
      tags.function(tags.variableName),
      tags.function(tags.propertyName),
      tags.definition(tags.variableName),
    ],
    color: "var(--syntax-function)",
  },
  { tag: [tags.string, tags.special(tags.string), tags.regexp], color: "var(--syntax-string)" },
  {
    tag: [tags.number, tags.bool, tags.null, tags.atom, tags.constant(tags.variableName)],
    color: "var(--syntax-literal)",
  },
  { tag: [tags.typeName, tags.className, tags.namespace], color: "var(--syntax-type)" },
  { tag: [tags.propertyName, tags.attributeName], color: "var(--syntax-property)" },
  { tag: tags.comment, color: "var(--syntax-comment)", fontStyle: "italic" },
  {
    tag: [tags.punctuation, tags.operator, tags.processingInstruction, tags.labelName, tags.meta],
    color: "var(--syntax-punctuation)",
  },
  { tag: [tags.link, tags.url], color: "var(--color-accent-hover)" },
  { tag: tags.heading, fontWeight: "600" },
  { tag: tags.strong, fontWeight: "600" },
  { tag: tags.emphasis, fontStyle: "italic" },
  { tag: tags.monospace, fontFamily: "var(--font-code)", fontSize: "var(--font-size-code)" },
]);

const theme = EditorView.theme({
  "&": {
    maxHeight: "13.25rem",
    fontFamily: "var(--font-chat)",
    fontSize: "var(--font-size-chat)",
    color: "var(--color-text-primary)",
    backgroundColor: "transparent",
  },
  "&.cm-focused": { outline: "none" },
  ".cm-scroller": { overflow: "auto", fontFamily: "inherit", lineHeight: "1.43" },
  ".cm-content": {
    minHeight: "3.25rem",
    padding: "0.5rem 0.75rem 0.25rem",
    caretColor: "var(--color-text-primary)",
  },
  ".cm-line": { padding: "0" },
  ".cm-placeholder": { color: "var(--color-text-muted)", display: "inline" },
  ".cm-code-line": {
    padding: "0 0.75rem",
    fontFamily: "var(--font-code)",
    fontSize: "var(--font-size-code)",
    backgroundColor: "var(--color-bg-primary)",
  },
  ".cm-code-start": {
    paddingTop: "0.375rem",
    borderTopLeftRadius: "0.5rem",
    borderTopRightRadius: "0.5rem",
  },
  ".cm-code-end": {
    paddingBottom: "0.375rem",
    borderBottomLeftRadius: "0.5rem",
    borderBottomRightRadius: "0.5rem",
  },
  ".cm-before-code": { paddingBottom: "0.375rem" },
  ".cm-after-code": { paddingTop: "0.375rem" },
});

function codeBlockLines(state: EditorState) {
  const builder = new RangeSetBuilder<Decoration>();
  const addLineClass = (number: number, className: string) => {
    const { from } = state.doc.line(number);
    builder.add(from, from, Decoration.line({ class: className }));
  };
  let previousCodeEnd = 0;
  const addAfterPreviousCode = (nextCodeStart: number) => {
    const line = previousCodeEnd + 1;
    if (previousCodeEnd > 0 && line < nextCodeStart) addLineClass(line, "cm-after-code");
  };
  syntaxTree(state).iterate({
    enter: (node) => {
      if (node.name !== "FencedCode") return;
      const first = state.doc.lineAt(node.from).number;
      const last = state.doc.lineAt(node.to).number;
      addAfterPreviousCode(first);
      if (first - 1 > previousCodeEnd) addLineClass(first - 1, "cm-before-code");
      for (let number = first; number <= last; number++) {
        const classes = ["cm-code-line"];
        if (number === first) classes.push("cm-code-start");
        if (number === last) classes.push("cm-code-end");
        addLineClass(number, classes.join(" "));
      }
      previousCodeEnd = last;
      return false;
    },
  });
  addAfterPreviousCode(state.doc.lines + 1);
  return builder.finish();
}

/** Where the editor shows a reference chip, which React draws into its host element. */
interface ChipHost {
  id: number;
  label: string;
  url: string;
}

interface ChipRegistry {
  mount: (host: HTMLElement, chip: ChipHost) => void;
  unmount: (host: HTMLElement) => void;
}

let nextChipId = 0;

class ReferenceChipWidget extends WidgetType {
  readonly label: string;
  readonly url: string;
  readonly registry: ChipRegistry;
  constructor(label: string, url: string, registry: ChipRegistry) {
    super();
    this.label = label;
    this.url = url;
    this.registry = registry;
  }
  eq(other: ReferenceChipWidget) {
    return other.label === this.label && other.url === this.url;
  }
  toDOM() {
    const host = document.createElement("span");
    host.dataset.reference = this.url;
    this.registry.mount(host, { id: nextChipId++, label: this.label, url: this.url });
    return host;
  }
  destroy(host: HTMLElement) {
    this.registry.unmount(host);
  }
}

function referenceChips(state: EditorState, registry: ChipRegistry) {
  const builder = new RangeSetBuilder<Decoration>();
  for (const { from, to, label, url } of referenceSpans(state.doc.toString()))
    builder.add(
      from,
      to,
      Decoration.replace({ widget: new ReferenceChipWidget(label, url, registry) })
    );
  return builder.finish();
}

/** Reference links show as chips that the caret skips and Backspace removes whole. */
const referenceChipPlugin = (registry: ChipRegistry) =>
  ViewPlugin.fromClass(
    class {
      decorations: DecorationSet;
      constructor(view: EditorView) {
        this.decorations = referenceChips(view.state, registry);
      }
      update(update: ViewUpdate) {
        if (update.docChanged) this.decorations = referenceChips(update.state, registry);
      }
    },
    {
      decorations: (plugin) => plugin.decorations,
      provide: (plugin) =>
        EditorView.atomicRanges.of((view) => view.plugin(plugin)?.decorations ?? Decoration.none),
    }
  );

const codeBlocks = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;
    constructor(view: EditorView) {
      this.decorations = codeBlockLines(view.state);
    }
    update(update: ViewUpdate) {
      if (update.docChanged || syntaxTree(update.startState) !== syntaxTree(update.state))
        this.decorations = codeBlockLines(update.state);
    }
  },
  { decorations: (plugin) => plugin.decorations }
);

function createEditor(
  parent: HTMLElement,
  handlers: { current: EditorHandlers },
  chips: ChipRegistry
) {
  const caretOf = (view: EditorView) => view.state.selection.main.head;
  return new EditorView({
    parent,
    state: EditorState.create({
      extensions: [
        settings.of([]),
        Prec.highest(
          EditorView.domEventHandlers({
            keydown: (event, view) => {
              handlers.current.onKeyDown(event, caretOf(view));
              return event.defaultPrevented;
            },
            paste: (event) => {
              handlers.current.onPaste(event);
              return event.defaultPrevented;
            },
            blur: () => handlers.current.onBlur(),
          })
        ),
        keymap.of([...historyKeymap, ...standardKeymap]),
        history(),
        markdown({ codeLanguages: languages, addKeymap: false }),
        syntaxHighlighting(highlightStyle),
        codeBlocks,
        referenceChipPlugin(chips),
        theme,
        EditorView.lineWrapping,
        EditorView.updateListener.of((update) => {
          const caret = update.state.selection.main.head;
          const external = update.transactions.some((tr) => tr.annotation(externalValue));
          if (update.docChanged && !external)
            handlers.current.onChange(update.state.doc.toString(), caret);
          else if (update.selectionSet) handlers.current.onSelect(caret);
        }),
      ],
    }),
  });
}

export function ComposerEditor({
  ref,
  label,
  value,
  placeholder,
  disabled,
  ...handlers
}: ComposerEditorProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const handlersRef = useRef<EditorHandlers>(handlers);
  const [chipHosts, setChipHosts] = useState<ReadonlyMap<HTMLElement, ChipHost>>(new Map());

  useLayoutEffect(() => {
    handlersRef.current = handlers;
  });

  useEffect(() => {
    const view = createEditor(hostRef.current!, handlersRef, {
      mount: (host, chip) =>
        queueMicrotask(() => setChipHosts((current) => new Map(current).set(host, chip))),
      unmount: (host) =>
        queueMicrotask(() =>
          setChipHosts((current) => {
            const next = new Map(current);
            next.delete(host);
            return next;
          })
        ),
    });
    viewRef.current = view;
    return () => {
      view.destroy();
      viewRef.current = null;
    };
  }, []);

  useEffect(() => {
    viewRef.current?.dispatch({
      effects: settings.reconfigure(settingsExtension(label, placeholder, disabled)),
    });
  }, [label, placeholder, disabled]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view || view.state.doc.toString() === value) return;
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: value },
      selection: { anchor: value.length },
      annotations: [externalValue.of(true), Transaction.addToHistory.of(false)],
    });
  }, [value]);

  useImperativeHandle(
    ref,
    () => ({
      focus: (caret) => {
        const view = viewRef.current;
        if (!view) return;
        view.focus();
        if (caret !== undefined)
          view.dispatch({ selection: { anchor: Math.min(caret, view.state.doc.length) } });
      },
      blur: () => viewRef.current?.contentDOM.blur(),
      insert: (text) => {
        const view = viewRef.current;
        if (view) view.dispatch(view.state.replaceSelection(text), { scrollIntoView: true });
      },
    }),
    []
  );

  return (
    <>
      <div ref={hostRef} className={`select-text ${disabled ? "opacity-50" : ""}`} />
      {[...chipHosts].map(([host, chip]) =>
        createPortal(<ReferenceChip url={chip.url}>{chip.label}</ReferenceChip>, host, chip.id)
      )}
    </>
  );
}
