import { browserDocumentStore } from '@app/platform/browserDocumentStore';

/** Both extensions and native hosts can lose access once their launch completes.
 * Commit the imported stream first; never store a launch URL in Recent Files. */
export async function storeHostLaunch(name: string, mimeType: string, stream: ReadableStream<Uint8Array>, memoryFallback = true) {
    try {
        return await browserDocumentStore.createStoredDocument(name, stream, {
            kind: 'source',
            retention: 'durable',
            mimeType,
            memoryFallback,
        });
    } catch (error) {
        await stream.cancel().catch(() => undefined);
        throw error;
    }
}
