export function snapLayoutDimension(value: number, step: number | undefined): number {
    if (step === undefined || !Number.isFinite(step) || step < 1) {
        return value;
    }
    const normalizedStep = Math.floor(step);
    if (!Number.isFinite(value) || value <= 0) {
        return normalizedStep;
    }
    // Absorb only arithmetic drift from composing zoom, UserUnit and page width.
    const steps = value / normalizedStep;
    return Math.max(1, Math.floor(steps + 4 * Number.EPSILON * steps)) * normalizedStep;
}
