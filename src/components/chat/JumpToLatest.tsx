import { useState } from "react";
import { leaveFading } from "../../motion";
import { ChevronDownIcon } from "../ui/Icons";

/** Offers the way back to the bottom of the conversation while the user reads further up. */
export function JumpToLatest({
  atBottom,
  latestRow,
  onJump,
}: {
  atBottom: boolean;
  latestRow: string | undefined;
  onJump: () => void;
}) {
  const [seenRow, setSeenRow] = useState(latestRow);
  if (atBottom && seenRow !== latestRow) setSeenRow(latestRow);
  const away = !atBottom && latestRow !== undefined;
  return (
    <div className="relative">
      {away && (
        <button
          ref={leaveFading}
          type="button"
          onClick={onJump}
          className="motion-rise absolute bottom-3 left-1/2 -translate-x-1/2 z-10 flex h-7 items-center gap-1.5 rounded-full border border-border bg-bg-tertiary px-3 text-xs text-text-primary shadow-lg hover:bg-bg-hover cursor-pointer"
        >
          <ChevronDownIcon />
          {seenRow === latestRow ? "Jump to latest" : "New messages"}
        </button>
      )}
    </div>
  );
}
