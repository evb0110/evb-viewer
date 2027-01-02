const PDF_INSERT_EXTENSIONS = ['.pdf', '.png', '.jpg', '.jpeg', '.jp2', '.tif', '.tiff', '.bmp', '.webp', '.gif'] as const;

const WORKSPACE_DOCUMENT_EXTENSIONS = ['.djvu', '.djv', ...PDF_INSERT_EXTENSIONS] as const;

const DJVU_DOCUMENT_EXTENSIONS = ['.djvu', '.djv'] as const;

const IMAGE_DOCUMENT_EXTENSIONS = ['.png', '.jpg', '.jpeg', '.jp2', '.tif', '.tiff', '.bmp', '.webp', '.gif'] as const;

function getDocumentExtension(filePath: string) {
    const normalizedPath = filePath.toLocaleLowerCase();
    const extension = normalizedPath.match(/\.[a-z0-9]+$/u)?.[0] ?? '';
    return extension;
}

function hasSupportedDocumentExtension(filePath: string, extensions: readonly string[]) {
    const extension = getDocumentExtension(filePath);
    return extensions.includes(extension);
}

export function isSupportedPdfInsertFilePath(filePath: string) {
    return hasSupportedDocumentExtension(filePath, PDF_INSERT_EXTENSIONS);
}

export function isSupportedWorkspaceDocumentPath(filePath: string) {
    return hasSupportedDocumentExtension(filePath, WORKSPACE_DOCUMENT_EXTENSIONS);
}

export function getDocumentKindFromPath(filePath: string) {
    const extension = getDocumentExtension(filePath);
    if (extension === '.pdf') {
        return 'pdf';
    }
    if ((DJVU_DOCUMENT_EXTENSIONS as readonly string[]).includes(extension)) {
        return 'djvu';
    }
    if ((IMAGE_DOCUMENT_EXTENSIONS as readonly string[]).includes(extension)) {
        return 'image';
    }
    return 'document';
}

function fileStem(name: string) {
    const dot = name.lastIndexOf('.');
    return dot > 0 ? name.slice(0, dot) : name;
}

function digitsEnd(text: string, from: number) {
    let end = from;
    while (end < text.length && text.charCodeAt(end) >= 48 && text.charCodeAt(end) <= 57) {
        end += 1;
    }
    return end;
}

function compareNaturalText(left: string, right: string) {
    const a = left.toLowerCase();
    const b = right.toLowerCase();
    for (let i = 0, j = 0; i < a.length || j < b.length;) {
        const m = digitsEnd(a, i);
        const n = digitsEnd(b, j);
        if (m > i && n > j) {
            const x = a.slice(i, m).replace(/^0+/u, '');
            const y = b.slice(j, n).replace(/^0+/u, '');
            const order = x.length - y.length || (x < y ? -1 : x > y ? 1 : 0);
            if (order !== 0) {
                return order;
            }
            i = m;
            j = n;
            continue;
        }
        if (i >= a.length || j >= b.length) {
            return i >= a.length ? -1 : 1;
        }
        const x = a.codePointAt(i) ?? 0;
        const y = b.codePointAt(j) ?? 0;
        if (x !== y) {
            return x - y;
        }
        i += x > 0xffff ? 2 : 1;
        j += y > 0xffff ? 2 : 1;
    }
    return 0;
}

/** Natural filename order matching desktop Combine Files (`scan.png` before `scan 2.png`, `page 2` before `page 10`). */
export function compareNaturalFileNames(a: string, b: string) {
    return compareNaturalText(fileStem(a), fileStem(b)) || (a < b ? -1 : a > b ? 1 : 0);
}
