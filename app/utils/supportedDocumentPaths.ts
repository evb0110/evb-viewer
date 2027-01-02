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

const NATURAL_FILE_NAME_COLLATOR = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' });

function fileStem(name: string) {
    const dot = name.lastIndexOf('.');
    return dot > 0 ? name.slice(0, dot) : name;
}

/** Natural filename order matching desktop Combine Files (`scan.png` before `scan 2.png`, `page 2` before `page 10`). */
export function compareNaturalFileNames(a: string, b: string) {
    return NATURAL_FILE_NAME_COLLATOR.compare(fileStem(a), fileStem(b)) || NATURAL_FILE_NAME_COLLATOR.compare(a, b);
}
