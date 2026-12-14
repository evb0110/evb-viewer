// OTA rollback may only activate a bundle capable of reading the last writer.
export const WEB_STORAGE_SCHEMA = { writes: 2, reads: [1, 2] } as const;
