import { useLayoutEffect } from "react";
import { suppressNativeViews } from "../services/nativeViews";

export function useEditorOcclusion(open: boolean) {
  useLayoutEffect(() => {
    if (open) return suppressNativeViews();
  }, [open]);
}
