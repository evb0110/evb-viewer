import type { IScanCleanupSourceCleanupGeometry } from '@contracts/scan-cleanup/nativeProtocolV3';

// Two little-endian knots (Y, left, right) at [0, 8192, 8320] and [65535, 8320, 8448].
export const railKnots = 'AAAAIIAg//+AIAAh';

export function scanCleanupSourceGeometry(overrides?: Partial<IScanCleanupSourceCleanupGeometry>): IScanCleanupSourceCleanupGeometry {
    return {
        schemaVersion: 1,
        rotationDegrees: 0,
        gridWidthPx: 1_600,
        gridHeightPx: 1_250,
        verticalOwnership: [{ knots: railKnots }],
        ...overrides,
    };
}
