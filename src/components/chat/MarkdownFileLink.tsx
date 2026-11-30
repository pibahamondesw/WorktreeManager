import {
  isValidElement,
  KeyboardEvent,
  MouseEvent,
  ReactNode,
  useCallback,
  useId,
  useRef,
  useState,
} from "react";
import { FileTypeIcon } from "../ui/Icons";
import { ContextMenu, MenuPosition } from "../ui/ContextMenu";
import { FileReference, fileLinkCopies, fileLinkLabel } from "./markdownDocument";

interface FileAction {
  label: string;
  run: () => Promise<void>;
}

function plainText(node: ReactNode): string {
  if (typeof node === "string") return node;
  if (Array.isArray(node)) return node.map(plainText).join("");
  if (isValidElement<{ children?: ReactNode }>(node)) return plainText(node.props.children);
  return "";
}

export function MarkdownFileLink({
  href,
  reference,
  folders,
  children,
  onOpen,
  editorAction,
}: {
  href?: string;
  children?: ReactNode;
  reference: FileReference;
  folders: string[];
  onOpen: () => void;
  editorAction?: FileAction;
}) {
  const [menuAt, setMenuAt] = useState<MenuPosition | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const linkRef = useRef<HTMLAnchorElement>(null);
  const menuId = useId();
  const dismissMenu = useCallback(() => setMenuAt(null), []);
  const closeMenu = () => {
    setMenuAt(null);
    linkRef.current?.focus();
  };
  const open = (event: MouseEvent<HTMLAnchorElement>) => {
    event.preventDefault();
    onOpen();
  };
  const showMenuBelowLink = () => {
    const rect = linkRef.current!.getBoundingClientRect();
    setMenuAt({ left: rect.left, top: rect.bottom + 4 });
  };
  const showMenuAtPointer = (event: MouseEvent<HTMLAnchorElement>) => {
    event.preventDefault();
    setMenuAt({ left: event.clientX, top: event.clientY });
  };
  const showMenuFromKeyboard = (event: KeyboardEvent<HTMLAnchorElement>) => {
    if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
    event.preventDefault();
    showMenuBelowLink();
  };
  const actions = fileLinkCopies(reference, folders).map(({ label, value }) => ({
    label,
    run: async () => {
      try {
        await navigator.clipboard.writeText(value);
      } catch {
        throw new Error("Could not copy the path");
      }
    },
  }));
  if (editorAction) actions.push(editorAction);

  const pick = async ({ run }: FileAction) => {
    closeMenu();
    setActionError(null);
    try {
      await run();
    } catch (error) {
      setActionError(error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <>
      <a
        ref={linkRef}
        href={href}
        title={reference.path}
        aria-haspopup="menu"
        aria-expanded={menuAt !== null}
        aria-controls={menuAt ? menuId : undefined}
        onClick={open}
        onAuxClick={(event) => {
          if (event.button === 1) open(event);
        }}
        onContextMenu={showMenuAtPointer}
        onKeyDown={showMenuFromKeyboard}
        className="chat-file-link"
      >
        <FileTypeIcon path={reference.path} className="shrink-0 text-text-muted" />
        <span className="truncate">{fileLinkLabel(reference, folders, plainText(children))}</span>
      </a>
      {menuAt && (
        <ContextMenu
          id={menuId}
          label="File path"
          position={menuAt}
          actions={actions}
          onPick={(action) => void pick(action)}
          onDismiss={dismissMenu}
          onClose={closeMenu}
        />
      )}
      {actionError && (
        <span role="alert" className="text-danger">
          {" "}
          {actionError}
        </span>
      )}
    </>
  );
}
