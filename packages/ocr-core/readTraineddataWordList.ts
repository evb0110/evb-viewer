// TessdataManager component numbers (tessdatamanager.h).
export const TRAINEDDATA_CONFIG = 0;

/** One component of a `.traineddata` file, or null when the model has none. */
export function readTraineddataComponent(data: Uint8Array, index: number) {
    const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
    const entries = view.getInt32(0, true);
    if (entries <= index || 4 + 8 * entries > data.byteLength) {
        return null;
    }
    const offsets = Array.from({ length: entries }, (_, entry) => Number(view.getBigInt64(4 + 8 * entry, true)));
    const start = offsets[index]!;
    if (start < 0) {
        return null;
    }
    const end = offsets.slice(index + 1).find((offset) => offset >= 0) ?? data.byteLength;
    if (start > end || end > data.byteLength) {
        throw new Error('Corrupt traineddata component table');
    }
    return data.subarray(start, end);
}
