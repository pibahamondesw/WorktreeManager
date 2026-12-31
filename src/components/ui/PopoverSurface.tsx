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
import { nativeViewsCover } from "../../services/nativeViews";

const SIZES = {
  menu: "rounded-lg shadow-xl",
  panel: "rounded-xl shadow-2xl",
};

export interface PopoverSurfaceProps extends Omit<ComponentProps<"div">, "ref"> {
  ref?: RefObject<HTMLDivElement | null>;
  size?: keyof typeof SIZES;
}

/** The surface of every menu and popover: it grows from its trigger, set with an `origin-*` class. */
export function PopoverSurface({
  ref,
  size = "menu",
  className = "",
  ...props
}: PopoverSurfaceProps) {
  const surfaceRef = useRef<HTMLDivElement>(null);
  useImperativeHandle(ref, () => surfaceRef.current!);
  useLayoutEffect(() => leaveMenu(surfaceRef.current!), []);
  const [underNativeView, setUnderNativeView] = useState(false);
  useLayoutEffect(
    () => setUnderNativeView(nativeViewsCover(surfaceRef.current!.getBoundingClientRect())),
    [props.style]
  );
  useEditorOcclusion(underNativeView);
  return (
    <div
      ref={surfaceRef}
      className={`motion-menu z-50 border border-border bg-bg-secondary ${SIZES[size]} ${className}`}
      {...props}
    />
  );
}
