export type TMemoryPressureLevel = 'none' | 'moderate' | 'critical';

export interface IRuntimeMemoryPressureSignal {
    level?: TMemoryPressureLevel | undefined;
    usedBytes?: number | undefined;
    limitBytes?: number | undefined;
    reclaimTargetBytes?: number | undefined;
}

export function normalizeMemoryPressureLevel(level: TMemoryPressureLevel | undefined) {
    return level ?? 'none';
}
