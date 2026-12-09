import {
  TaskTagSettings,
  tagColorStyle,
  useTaskTagSettings,
  visibleTags,
} from "../../services/taskTags";
import { TaskLabel } from "../../types";

export function TaskTags({ tags, source }: { tags: TaskLabel[]; source: keyof TaskTagSettings }) {
  const shown = visibleTags(tags, useTaskTagSettings()[source]);
  if (!shown.length) return null;
  return (
    <span className="inline-flex min-w-0 flex-shrink items-center gap-1 overflow-hidden">
      {shown.map((tag) => (
        <span
          key={tag.name}
          style={tagColorStyle(tag.color)}
          className="inline-flex flex-shrink-0 items-center rounded-full border border-border px-1.5 py-px text-[0.625rem] text-text-secondary select-text"
        >
          {tag.name}
        </span>
      ))}
    </span>
  );
}
