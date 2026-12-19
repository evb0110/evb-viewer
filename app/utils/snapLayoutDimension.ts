export function snapLayoutDimension(value: number, step: number | undefined): number {
    if (step === undefined || !Number.isFinite(step) || step <= 0) {
        return value;
    }
    if (!Number.isFinite(value) || value <= 0) {
        return step;
    }
    // A device-pixel step is 1/DPR; dividing by the DPR keeps lengths exact.
    const stepsPerPixel = 1 / step;
    const steps = value * stepsPerPixel;
    // Absorb only arithmetic drift from composing zoom, UserUnit and page width.
    return Math.max(1, Math.floor(steps + 4 * Number.EPSILON * steps)) / stepsPerPixel;
}
