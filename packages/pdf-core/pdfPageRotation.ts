export type TPdfPageQuarterRotation = 0 | 90 | 180 | 270;

export function normalizePdfPageRotation(rotation = 0): TPdfPageQuarterRotation {
    if (!Number.isFinite(rotation)) {
        return 0;
    }
    return ((((Math.round(rotation / 90) % 4) + 4) % 4) * 90) as TPdfPageQuarterRotation;
}
