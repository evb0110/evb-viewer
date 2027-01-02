import {
    BROWSER_COMBINE_IMAGE_EXTENSIONS,
    getBrowserFileExtension as getExtension,
} from '@app/platform/browser-api/browserPlatformHelpers';

function isPdfFileName(fileName: string) {
    return getExtension(fileName) === '.pdf';
}

function isDjvuFileName(fileName: string) {
    const extension = getExtension(fileName);
    return extension === '.djvu' || extension === '.djv';
}

function isSupportedBrowserOpenFileName(fileName: string) {
    const extension = getExtension(fileName);
    return extension === '.pdf' || extension === '.djvu' || extension === '.djv' || BROWSER_COMBINE_IMAGE_EXTENSIONS.has(extension);
}

function ensurePdfExtension(fileName: string) {
    return fileName.toLowerCase().endsWith('.pdf') ? fileName : `${fileName}.pdf`;
}

function ensureDocxExtension(fileName: string) {
    return fileName.toLowerCase().endsWith('.docx') ? fileName : `${fileName}.docx`;
}

/** Desktop's suggested name for an optimized copy: `<stem>-optimized.pdf`. */
function getOptimizedPdfName(fileName: string) {
    const extension = fileName.lastIndexOf('.') > 0 ? getExtension(fileName) : '';
    return `${extension ? fileName.slice(0, -extension.length) : fileName}-optimized.pdf`;
}

/** Desktop's suggested name for a repaired incomplete copy: `<stem>-repaired.pdf`. */
function getRepairedPdfName(fileName: string) {
    return `${ensurePdfExtension(fileName).slice(0, -4)}-repaired.pdf`;
}

export {
    getOptimizedPdfName,
    getRepairedPdfName,
    ensureDocxExtension,
    ensurePdfExtension,
    getExtension,
    isDjvuFileName,
    isPdfFileName,
    isSupportedBrowserOpenFileName,
};
