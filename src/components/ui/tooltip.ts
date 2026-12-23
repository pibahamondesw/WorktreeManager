/** Names an icon button and shows that name, with its shortcut, in the app's own tooltip. */
export function tooltip(label: string, shortcut?: string) {
  return { "aria-label": label, "data-tooltip": label, "data-tooltip-shortcut": shortcut };
}
