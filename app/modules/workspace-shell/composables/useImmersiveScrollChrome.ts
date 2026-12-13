import type { InjectionKey } from 'vue';

export interface IImmersiveScrollSample {
    readonly top: number;
    readonly max: number;
    readonly interactionEpoch: number;
    readonly baselineOnly?: boolean;
}

export const immersiveScrollSampleKey: InjectionKey<(sample: IImmersiveScrollSample) => void> = Symbol('immersive-scroll-sample');

export function useImmersiveScrollChrome(locked: () => boolean) {
    const hidden = ref(false);
    let lastTop: number | undefined;
    let lastEpoch = -1;
    let distance = 0;

    function reset() {
        hidden.value = false;
        lastTop = undefined;
        distance = 0;
    }

    watch(locked, (value) => {
        if (value) {
            reset();
        }
    });

    function sample({ top, max, interactionEpoch, baselineOnly }: IImmersiveScrollSample) {
        if (baselineOnly) {
            if (top !== lastTop) {
                lastTop = top;
                distance = 0;
            }
            return;
        }
        if (interactionEpoch <= lastEpoch) {
            return;
        }
        lastEpoch = interactionEpoch;
        const previous = lastTop;
        lastTop = top;
        if (locked() || top <= 16 || max - top <= 48) {
            hidden.value = false;
            distance = 0;
            return;
        }
        if (previous === undefined) {
            return;
        }
        const delta = top - previous;
        if (!delta) {
            return;
        }
        distance = Math.sign(distance) === Math.sign(delta) ? distance + delta : delta;
        if (distance >= 48 && !hidden.value) {
            hidden.value = true;
            distance = 0;
        } else if (distance <= -24 && hidden.value) {
            hidden.value = false;
            distance = 0;
        }
    }

    return { hidden, sample, reset };
}
