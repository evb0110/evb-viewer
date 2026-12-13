// OTA rollback may only activate a bundle capable of reading the last writer.
export const WEB_STORAGE_SCHEMA = { writes: 1, reads: [1] } as const;
