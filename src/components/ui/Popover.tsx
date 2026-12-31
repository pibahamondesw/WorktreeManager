import {
  ComponentProps,
  RefObject,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { leaveMenu } from "../../motion";
import { useEditorOcclusion } from "../../hooks/useEditorOcclusion";
import { browserPresentation } from "../../services/taskBrowser";

const SIZES = {
  menu: "rounded-lg shadow-xl",
  panel: "rounded-xl shadow-2xl",
};

interface PopoverProps extends Omit<ComponentProps<"div">, "ref"> {
  ref?: RefObject<HTMLDivElement | null>;
  size?: keyof typeof SIZES;
}

/** The surface of every menu and popover: it grows from its trigger, set with an `origin-*` class. */
export function Popover({ ref, size = "menu", className = "", ...props }: PopoverProps) {
  const surfaceRef = useRef<HTMLDivElement>(null);
  useImperativeHandle(ref, () => surfaceRef.current!);
  useLayoutEffect(() => leaveMenu(surfaceRef.current!), []);
  const [overBrowser, setOverBrowser] = useState(false);
  useLayoutEffect(
    () => setOverBrowser(browserPresentation.covers(surfaceRef.current!.getBoundingClientRect())),
    [props.style]
  );
  useEditorOcclusion(overBrowser);
  return (
    <div
      ref={surfaceRef}
      className={`motion-menu z-50 border border-border bg-bg-secondary ${SIZES[size]} ${className}`}
      {...props}
    />
  );
}
