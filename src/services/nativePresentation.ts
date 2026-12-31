export interface ViewBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface Presentation<Surface extends string> {
  revision: number;
  taskId: string | null;
  surface: Surface | null;
  bounds: ViewBounds;
  suppressed: boolean;
  focus: boolean;
}

/** Keeps a native view over the element that reserves its place, and hidden under modals. */
export class PresentationController<Surface extends string> {
  private revision = Date.now() * 1000;
  private blockers = new Set<symbol>();
  private active: {
    token: symbol;
    taskId: string;
    surface: Surface;
    bounds: ViewBounds;
    onError: (error: string) => void;
  } | null = null;

  private dispatch: (state: Presentation<Surface>) => Promise<void>;

  constructor(dispatch: (state: Presentation<Surface>) => Promise<void>) {
    this.dispatch = dispatch;
  }

  reset() {
    this.active = null;
    this.send(false);
  }

  attach(taskId: string, surface: Surface, bounds: ViewBounds, onError: (error: string) => void) {
    const token = Symbol(taskId);
    this.active = { token, taskId, surface, bounds, onError };
    this.send(true);
    return {
      update: (bounds: ViewBounds) => {
        if (this.active?.token !== token) return;
        this.active.bounds = bounds;
        this.send(false);
      },
      release: () => {
        if (this.active?.token !== token) return;
        this.active = null;
        this.send(false);
      },
    };
  }

  covers(area: DOMRect) {
    const bounds = this.active?.bounds;
    return (
      !!bounds &&
      area.left < bounds.x + bounds.width &&
      area.right > bounds.x &&
      area.top < bounds.y + bounds.height &&
      area.bottom > bounds.y
    );
  }

  suppress() {
    const token = Symbol("modal");
    this.blockers.add(token);
    if (this.active) this.send(false);
    return () => {
      this.blockers.delete(token);
      if (this.active) this.send(this.blockers.size === 0);
    };
  }

  private send(focus: boolean) {
    const active = this.active;
    void this.dispatch({
      revision: ++this.revision,
      taskId: active?.taskId ?? null,
      surface: active?.surface ?? null,
      bounds: active?.bounds ?? { x: 0, y: 0, width: 0, height: 0 },
      suppressed: this.blockers.size > 0,
      focus,
    }).catch((error: unknown) => {
      if (active && this.active?.token === active.token) active.onError(String(error));
    });
  }
}
