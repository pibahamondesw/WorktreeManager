interface StartedAnimation {
  element: Element;
  keyframes: Keyframe[];
  cancelled: boolean;
}

/** Stands in for the Web Animations API, which jsdom lacks; `finish` ends what is playing. */
export function fakeAnimations() {
  const started: StartedAnimation[] = [];
  const finishers: (() => void)[] = [];
  Element.prototype.animate = function (keyframes) {
    const record = { element: this, keyframes: keyframes as Keyframe[], cancelled: false };
    started.push(record);
    const animation = {
      onfinish: null as (() => void) | null,
      cancel: () => (record.cancelled = true),
      finished: new Promise<void>((resolve) =>
        finishers.push(() => {
          resolve();
          animation.onfinish?.();
        })
      ),
    };
    return animation as unknown as Animation;
  };
  return {
    started,
    finish: () => finishers.splice(0).forEach((finish) => finish()),
    restore: () => {
      Reflect.deleteProperty(Element.prototype, "animate");
    },
  };
}
