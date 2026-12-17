import type { TDocumentRevisionToken } from '@contracts/documentRevision';
import { awaitWithAbort } from '@app/utils/asyncHelpers';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';

/** OPFS may invalidate a File even when its document revision is unchanged. */
export function isStaleFileBlobError(error: unknown) {
    return (
        (error instanceof Error || error instanceof DOMException) &&
        (error.name === 'NotReadableError' ||
            Reflect.get(error, 'code') === 'NotReadableError' ||
            error.message.includes('NotReadableError'))
    );
}

/** Share one range-readable revision between PDF consumers, even across File refreshes. */
export async function openBrowserPdfRevision(path: string, expectedToken?: TDocumentRevisionToken) {
    const { blob, token, byteRevision, instance } = await browserDocumentStore.readableRevision(
        path,
        expectedToken === undefined ? undefined : { token: expectedToken },
    );
    let currentBlob = blob;
    const assertCurrent = () =>
        browserDocumentStore.assertDocumentRevisionCurrent(path, token, {
            strict: true,
            expectedInstance: instance,
            ...(byteRevision === undefined ? {} : { expectedByteRevision: byteRevision }),
        });
    const refreshBlob = async () => {
        await assertCurrent();
        const refreshed = await browserDocumentStore.readableRevision(path, { token });
        if (
            refreshed.instance !== instance ||
            (byteRevision !== undefined && refreshed.byteRevision !== byteRevision) ||
            refreshed.blob.size !== blob.size
        ) {
            await assertCurrent();
            throw new Error('Browser PDF revision changed during range read');
        }
        currentBlob = refreshed.blob;
        return currentBlob;
    };
    return {
        token,
        size: blob.size,
        assertCurrent,
        refreshBlob,
        getBlob: () => currentBlob,
        // An OPFS handle can expire without the bytes changing. Share the refreshed
        // handle across later text, crop and raster reads of this very revision.
        async withBlob<T>(run: (blob: Blob) => Promise<T>, signal?: AbortSignal) {
            signal?.throwIfAborted();
            const initial = currentBlob;
            try {
                return await awaitWithAbort(run(initial), signal);
            } catch (error) {
                if (signal?.aborted || !isStaleFileBlobError(error)) {
                    throw error;
                }
                const refreshed = initial === currentBlob ? await awaitWithAbort(refreshBlob(), signal) : currentBlob;
                signal?.throwIfAborted();
                return awaitWithAbort(run(refreshed), signal);
            }
        },
    };
}
export type TBrowserPdfRevision = Awaited<ReturnType<typeof openBrowserPdfRevision>>;
