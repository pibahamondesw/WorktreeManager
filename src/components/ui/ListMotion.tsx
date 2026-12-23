import { Component, createRef, ReactNode } from "react";
import { canAnimate, EASE_ENTER, EASE_EXIT, leavingCopy, removeWhenDone } from "../../motion";

const MOVE_MS = 220;
const ENTER_MS = 180;
const LEAVE_MS = 120;

interface ListMotionProps {
  /** The `data-motion-row` keys shown, in order, wherever they are nested. */
  rows: string[];
  /** Names what the list shows; when it changes, its rows are replaced without motion. */
  scope?: string;
  className?: string;
  children: ReactNode;
}

interface Box {
  left: number;
  top: number;
  width: number;
  height: number;
}

interface Row {
  box: Box;
  onScreen: boolean;
  leaving: ReturnType<typeof leavingCopy>;
}

type Rows = ReadonlyMap<string, Row>;

const isOnScreen = ({ top, bottom, height }: DOMRect) =>
  height > 0 && bottom > 0 && top < window.innerHeight;

/**
 * Moves its rows to their new place when their order changes; those off screen before and after
 * just appear there. It is a class because only `getSnapshotBeforeUpdate` can measure the rows
 * before React moves them.
 */
export class ListMotion extends Component<ListMotionProps> {
  private container = createRef<HTMLDivElement>();
  private moving = new Map<HTMLElement, Animation>();

  private rowElements() {
    return [...this.container.current!.querySelectorAll<HTMLElement>("[data-motion-row]")];
  }

  private boxOf(rect: DOMRect): Box {
    const origin = this.container.current!.getBoundingClientRect();
    return {
      left: rect.left - origin.left,
      top: rect.top - origin.top,
      width: rect.width,
      height: rect.height,
    };
  }

  getSnapshotBeforeUpdate(previous: ListMotionProps): Rows | null {
    const { rows, scope } = this.props;
    if (previous.scope !== scope || previous.rows.join() === rows.join()) return null;
    if (!canAnimate(this.container.current!)) return null;
    const staying = new Set(rows);
    return new Map(
      this.rowElements().map((element) => {
        const rect = element.getBoundingClientRect();
        const onScreen = isOnScreen(rect);
        const key = element.dataset.motionRow!;
        const leaving = onScreen && !staying.has(key) ? leavingCopy(element) : null;
        return [key, { box: this.boxOf(rect), onScreen, leaving }];
      })
    );
  }

  componentDidUpdate(_props: ListMotionProps, _state: unknown, before: Rows | null) {
    if (!before) return;
    this.moving.forEach((animation) => animation.cancel());
    this.moving.clear();
    for (const element of this.rowElements())
      this.place(element, before.get(element.dataset.motionRow!));
    for (const row of before.values()) this.leave(row);
  }

  private place(element: HTMLElement, previous: Row | undefined) {
    const rect = element.getBoundingClientRect();
    if (!previous) {
      if (isOnScreen(rect)) this.move(element, { opacity: 0, translate: "0 8px" }, ENTER_MS);
      return;
    }
    const distance = previous.box.top - this.boxOf(rect).top;
    if (Math.abs(distance) < 1 || !(previous.onScreen || isOnScreen(rect))) return;
    this.move(element, { translate: `0 ${distance}px` }, MOVE_MS);
  }

  private move(element: HTMLElement, from: Keyframe, duration: number) {
    const animation = element.animate([from, {}], { duration, easing: EASE_ENTER });
    this.moving.set(element, animation);
    animation.onfinish = () => this.moving.delete(element);
  }

  private leave({ box, leaving }: Row) {
    if (!leaving) return;
    const { copy, mount } = leaving;
    Object.assign(copy.style, {
      position: "absolute",
      margin: "0",
      left: `${box.left}px`,
      top: `${box.top}px`,
      width: `${box.width}px`,
      height: `${box.height}px`,
      contentVisibility: "visible",
    });
    mount(this.container.current!);
    const fade = copy.animate(
      [{ opacity: 1 }, { opacity: 0, transform: "translateY(6px) scale(0.98)" }],
      { duration: LEAVE_MS, easing: EASE_EXIT, fill: "forwards" }
    );
    removeWhenDone(copy, [fade]);
  }

  render() {
    const { className = "", children } = this.props;
    return (
      <div ref={this.container} className={`relative ${className}`}>
        {children}
      </div>
    );
  }
}
