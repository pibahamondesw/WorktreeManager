import { structuredPatch } from "diff";

const CONTEXT_LINES = 3;

/** The change of `AUTOMATION.md`, as the hunks of a unified diff. */
export function migrationDiff({ before, after }: { before: string; after: string }): string {
  const { hunks } = structuredPatch("", "", before, after, "", "", { context: CONTEXT_LINES });
  return hunks
    .flatMap(({ oldStart, oldLines, newStart, newLines, lines }) => [
      `@@ -${oldStart},${oldLines} +${newStart},${newLines} @@`,
      ...lines,
    ])
    .join("\n");
}
