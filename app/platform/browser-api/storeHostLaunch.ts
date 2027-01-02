import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import type { TDocumentRef } from '@contracts/documentRef';

/** Both extensions and native hosts can lose access once their launch completes.
 * Commit the imported stream first; never store a launch URL in Recent Files. */
export async function storeHostLaunch(
    name: string,
    mimeType: string,
    stream: ReadableStream<Uint8Array>,
    memoryFallback = true,
    options?: { ref?: TDocumentRef; unsaved?: boolean; soleCopy?: boolean },
) {
    try {
        return await browserDocumentStore.createStoredDocument(name, stream, {
            kind: 'source',
            retention: 'durable',
            mimeType,
            memoryFallback,
            unsaved: options?.unsaved ?? false,
            ...(options?.ref ? { ref: options.ref } : {}),
            ...(options?.soleCopy ? { soleCopy: true } : {}),
        });
    } catch (error) {
        await stream.cancel().catch(() => undefined);
        throw error;
    }
}
