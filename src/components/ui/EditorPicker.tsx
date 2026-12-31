import { useState, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { CheckIcon, ChevronDownIcon } from "./Icons";
import { Menu, MenuItem } from "./Menu";
import { usePopoverTrigger } from "../../hooks/usePopoverTrigger";
import { IS_WINDOWS } from "../../platform";
import { EditorApp, EDITOR_APPS } from "../../types";

interface EditorPickerProps {
  value: EditorApp;
  onChange: (editor: EditorApp) => void;
}

export function EditorPicker({ value, onChange }: EditorPickerProps) {
  const { isOpen, trigger, popover } = usePopoverTrigger("menu");
  const [installedMap, setInstalledMap] = useState<Record<string, boolean>>({});

  useEffect(() => {
    EDITOR_APPS.forEach(({ id }) => {
      invoke<boolean>("check_app_installed", { editor: id })
        .then((installed) => setInstalledMap((prev) => ({ ...prev, [id]: installed })))
        .catch(() => setInstalledMap((prev) => ({ ...prev, [id]: false })));
    });
  }, []);

  const current = EDITOR_APPS.find((e) => e.id === value) ?? EDITOR_APPS[0];

  return (
    <>
      <button
        {...trigger}
        className="flex items-center gap-1.5 h-8 px-2.5 rounded-lg text-xs text-text-secondary hover:text-text-primary hover:bg-bg-hover border border-transparent hover:border-border transition-colors cursor-pointer"
        title="Select default editor"
      >
        <EditorIcon editor={value} size={14} />
        <span className="max-w-[100px] truncate">{current.label}</span>
        <ChevronDownIcon className="opacity-50" />
      </button>

      {isOpen && (
        <Menu {...popover} aria-label="Default editor" align="end" className="w-60">
          {EDITOR_APPS.map((app) => {
            const installed = (app.id === "vscode-web" && !IS_WINDOWS) || installedMap[app.id];
            const isSelected = app.id === value;
            return (
              <MenuItem
                key={app.id}
                checked={isSelected}
                disabled={installed === false}
                onPick={() => onChange(app.id)}
              >
                <EditorIcon editor={app.id} size={16} />
                <span className="flex-1">{app.label}</span>
                {installed === false && (
                  <span className="text-[0.625rem] text-warning">not installed</span>
                )}
                {isSelected && <CheckIcon className="text-accent flex-shrink-0" />}
              </MenuItem>
            );
          })}
        </Menu>
      )}
    </>
  );
}

function EditorIcon({ editor, size }: { editor: EditorApp; size: number }) {
  const s = size;
  switch (editor) {
    case "cursor":
      return (
        <svg width={s} height={s} viewBox="0 0 16 16" fill="currentColor" className="flex-shrink-0">
          <path d="M2 2l12 6-12 6V9l7-1-7-1V2z" />
        </svg>
      );
    case "vscode-web":
      return (
        <svg width={s} height={s} viewBox="0 0 16 16" fill="currentColor" className="flex-shrink-0">
          <path d="M11.5 1L6 6.5 3.5 4.5 1 6.5v3L3.5 11.5 6 9.5 11.5 15 15 13.5v-11L11.5 1zM3.5 9.5l-1-1.5 1-1.5L6 9.5l-2.5 0zm8-5v7L7 8l4.5-3.5z" />
        </svg>
      );
    case "claude-code":
      return (
        <svg
          width={s}
          height={s}
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.2"
          className="flex-shrink-0"
        >
          <rect x="1.5" y="3" width="13" height="10" rx="1.5" />
          <path d="M4 8.5l2 2 3.5-4" />
        </svg>
      );
    case "codex":
    case "opencode":
      return (
        <svg
          width={s}
          height={s}
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth="1.2"
          className="flex-shrink-0"
        >
          <rect x="1.5" y="3" width="13" height="10" rx="1.5" />
          <path d="M5 7l-1.5 1.5L5 10M11 7l1.5 1.5L11 10M8 6.5v4" />
        </svg>
      );
    case "zed":
      return (
        <svg width={s} height={s} viewBox="0 0 16 16" fill="currentColor" className="flex-shrink-0">
          <path d="M3.5 3h9v2L7 11h5.5v2h-9v-2L9 5H3.5z" />
        </svg>
      );
  }
}
