import { createContext, useContext } from "react";

interface UnsavedSteps {
  /** The steps editor reports whether it holds edits that were not saved. */
  report: (unsaved: boolean) => void;
  /** Runs an action that closes the editor, asking first when it would lose edits. */
  leave: (action: () => void) => void;
}

export const UnsavedStepsContext = createContext<UnsavedSteps>({
  report: () => {},
  leave: (action) => action(),
});

export const useUnsavedSteps = () => useContext(UnsavedStepsContext);
