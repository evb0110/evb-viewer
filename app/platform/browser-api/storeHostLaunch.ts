import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import type { TDocumentRef } from '@contracts/documentRef';

/** Both extensions and native hosts can lose access once their launch completes.
 * Commit the imported stream first; never store a launch URL in Recent Files. */
export async function storeHostLaunch(
    name: string,
    mimeType: string,
    stream: ReadableStream<Uint8Array>,
    memoryFallback = true,
    ref?: TDocumentRef,
    unsaved = false,
) {
    try {
        return await browserDocumentStore.createStoredDocument(name, stream, {
            kind: 'source',
            retention: 'durable',
            mimeType,
            memoryFallback,
            unsaved,
            ...(ref ? { ref } : {}),
        });
    } catch (error) {
        await stream.cancel().catch(() => undefined);
        throw error;
    }
}
