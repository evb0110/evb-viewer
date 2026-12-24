import type { TDocumentRef } from '@contracts/documentRef';
import { tryBrowserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';

/** Whether two refs name the same stored browser document, whatever file name each carries. */
export function isSameBrowserDocument(a: TDocumentRef | null | undefined, b: TDocumentRef) {
    const id = tryBrowserDocumentRefId(b);
    return id !== null && !!a && tryBrowserDocumentRefId(a) === id;
}
