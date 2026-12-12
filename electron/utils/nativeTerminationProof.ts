import { markUnprovenNativeTermination } from '@contracts/nativeErrors';

export { markUnprovenNativeTermination, getUnprovenNativeTerminationDetail } from '@contracts/nativeErrors';

/** Marks `error` as raised while a native worker's exit is unproven, wrapping a value that cannot carry the marker. */
export function attachUnprovenTerminationMarker(error: unknown, detail: string): unknown {
    if (typeof error === 'object' && error !== null && Object.isExtensible(error)) {
        return markUnprovenNativeTermination(error, detail);
    }
    const wrapped = new Error(error instanceof Error ? error.message : String(error), { cause: error });
    return markUnprovenNativeTermination(wrapped, detail);
}
