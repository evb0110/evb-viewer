// One clock for the offline compositor and the in-page high-density close-up.
// The browser never starts a second video, animation timer or CSS transition.
export const tutorialFps = 24;
export const detailScale = 4;

interface IGesture {
    readonly from: readonly [number, number];
    readonly to: readonly [number, number];
    readonly drag: boolean;
    readonly click: boolean;
}

export function gestureAt(gesture: IGesture, frame: number, count: number, touch: boolean) {
    const { from, to, drag, click } = gesture;
    const t = Math.min(1, (frame + 0.5) / Math.min(count * 0.55, tutorialFps * 0.6));
    const travel = drag ? (frame + 1) / count : t * t * (3 - 2 * t);
    const pulse = click ? Math.max(0, 1 - (count - 1 - frame) / (tutorialFps * 0.3)) : 0;
    const contact = touch && drag;
    return {
        x: from[0] + (to[0] - from[0]) * travel,
        y: from[1] + (to[1] - from[1]) * travel,
        radius: contact ? 9 : pulse > 0 ? 5 + pulse * 12 : 0,
        opacity: contact ? 0.88 : 1 - 0.75 * pulse,
    };
}
