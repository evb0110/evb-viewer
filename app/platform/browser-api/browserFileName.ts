import {BROWSER_COMBINE_IMAGE_EXTENSIONS} from '@app/platform/browser-api/browserPlatformHelpers';

function getExtension(fileName: string) {
    const lowerName = fileName.toLowerCase();
    const lastDot = lowerName.lastIndexOf('.');
    return lastDot >= 0 ? lowerName.slice(lastDot) : '';
}

function isPdfFileName(fileName: string) {
    return getExtension(fileName) === '.pdf';
}

function isDjvuFileName(fileName: string) {
    const extension = getExtension(fileName);
    return extension === '.djvu' || extension === '.djv';
}

function isSupportedBrowserOpenFileName(fileName: string) {
    return isPdfFileName(fileName) || isDjvuFileName(fileName) || BROWSER_COMBINE_IMAGE_EXTENSIONS.has(getExtension(fileName));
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

export {
    getOptimizedPdfName,
    ensureDocxExtension,
    ensurePdfExtension,
    getExtension,
    isDjvuFileName,
    isPdfFileName,
    isSupportedBrowserOpenFileName,
};
