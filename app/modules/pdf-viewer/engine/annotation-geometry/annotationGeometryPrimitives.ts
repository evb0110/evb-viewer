import { clamp } from 'es-toolkit/math';

export type TPageRotation = 0 | 90 | 180 | 270;

export function normalizePageRotation(value: number): TPageRotation {
    if (!Number.isFinite(value)) {
        return 0;
    }

    const snapped = Math.round(value / 90) * 90;
    const normalized = ((snapped % 360) + 360) % 360;
    if (normalized === 90 || normalized === 180 || normalized === 270) {
        return normalized;
    }
    return 0;
}

export function clamp01(value: number) {
    if (!Number.isFinite(value)) {
        return 0;
    }
    return clamp(value, 0, 1);
}
