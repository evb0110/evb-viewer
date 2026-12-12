import {browserDocumentStore} from '@app/platform/browserDocumentStore';

/** OPFS may invalidate a File even when its document revision is unchanged. */
export function isStaleFileBlobError(error: unknown) {
    return (
        error instanceof Error &&
        (error.name === 'NotReadableError' ||
            Reflect.get(error, 'code') === 'NotReadableError' ||
            error.message.includes('NotReadableError'))
    );
}

/** Share one range-readable revision between PDF consumers, even across File refreshes. */
export async function openBrowserPdfRevision(path: string) {
    const {blob, token, byteRevision, instance} = await browserDocumentStore.readableRevision(path);
    let currentBlob = blob;
    const assertCurrent = () =>
        browserDocumentStore.assertDocumentRevisionCurrent(path, token, {
            strict: true,
            expectedInstance: instance,
            ...(byteRevision === undefined ? {} : {expectedByteRevision: byteRevision}),
        });
    const refreshBlob = async () => {
        await assertCurrent();
        const refreshed = await browserDocumentStore.readableRevision(path, {token});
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
        read: async (begin: number, end: number) => {
            await assertCurrent();
            let bytes: Uint8Array;
            try {
                bytes = new Uint8Array(await currentBlob.slice(begin, end).arrayBuffer());
            } catch (error) {
                if (!isStaleFileBlobError(error)) {
                    throw error;
                }
                const refreshed = await refreshBlob();
                bytes = new Uint8Array(await refreshed.slice(begin, end).arrayBuffer());
            }
            await assertCurrent();
            return bytes;
        },
    };
}
export type TBrowserPdfRevision = Awaited<ReturnType<typeof openBrowserPdfRevision>>;
