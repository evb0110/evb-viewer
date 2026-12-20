import { isBrowserLegacyDocumentRef } from '@contracts/documentRef';

/** The folder desktop keeps whiteboards in, under the app's data folder. */
export const WHITEBOARD_DIRECTORY_NAME = 'Whiteboards';

const WHITEBOARD_FILE_NAME = /^Whiteboard \d{4}-\d{2}-\d{2} \d{2}\.\d{2}(?: \(\d+\))?\.pdf$/u;

/** "Whiteboard 2026-12-20 21.15": sortable, and legal in file names everywhere. */
export function whiteboardBaseName(date: Date) {
    const pad = (value: number) => String(value).padStart(2, '0');
    return `Whiteboard ${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}.${pad(date.getMinutes())}`;
}

/**
 * A whiteboard is a PDF that New Whiteboard created and that still has its
 * name and place: a browser document, or a file in the whiteboards folder.
 * A copy saved elsewhere is an ordinary PDF.
 */
export function isWhiteboardDocument(document: { readonly originalPath: string | null; readonly fileName: string | null }) {
    const { originalPath, fileName } = document;
    if (!originalPath || !fileName || !WHITEBOARD_FILE_NAME.test(fileName)) {
        return false;
    }
    if (isBrowserLegacyDocumentRef(originalPath)) {
        return true;
    }
    const segments = originalPath.split(/[\\/]/u);
    return segments.at(-1) === fileName && segments.at(-2) === WHITEBOARD_DIRECTORY_NAME;
}
