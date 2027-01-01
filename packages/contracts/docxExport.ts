import type { TDocumentRef } from '@contracts/documentRef';
import type { TSessionId } from '@contracts/shared';

/** Serial file capability kept separate from the legacy all-at-once API. */
export interface IDocxExportFileCapability {
    beginDocxFileStream: (path: TDocumentRef) => Promise<IDocxExportStreamBeginResult>;
    writeDocxFileStreamChunk: (sessionId: TSessionId, chunk: Uint8Array) => Promise<boolean>;
    commitDocxFileStream: (sessionId: TSessionId) => Promise<boolean>;
    cancelDocxFileStream: (sessionId: TSessionId) => Promise<boolean>;
}

export interface IDocxExportStreamBeginResult {
    readonly sessionId: TSessionId;
}
