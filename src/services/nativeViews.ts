import { editorPresentation } from "./codeEditor";
import { browserPresentation } from "./taskBrowser";

/** Hides the native views, which are drawn over the app, until the returned function is called. */
export function suppressNativeViews() {
  const releases = [editorPresentation.suppress(), browserPresentation.suppress()];
  return () => releases.forEach((release) => release());
}

export const nativeViewsCover = (area: DOMRect) =>
  editorPresentation.covers(area) || browserPresentation.covers(area);
