import { IMAGE_EXPORT_FORMATS, type TImageExportFormat } from '@pdf-core/imageExportFileName';
import type { IFilePickerAcceptType } from '@app/platform/browser/browserCapabilityTier';
import { BROWSER_COMBINE_IMAGE_EXTENSIONS } from '@app/platform/browser-api/browserPlatformHelpers';

// An image placed on a page is decoded by the browser, which reads more formats than the document engine opens.
const PLACED_IMAGE_EXTENSIONS = [
    '.apng',
    '.avif',
    '.bmp',
    '.gif',
    '.jpeg',
    '.jpg',
    '.png',
    '.svg',
    '.tif',
    '.tiff',
    '.webp',
    '.ico',
] as const;

const OPEN_IMAGE_ACCEPT = 'image/*';
const OPEN_PDF_ACCEPT = '.pdf,application/pdf';
const OPEN_DJVU_ACCEPT = '.djvu,.djv';
const OPEN_PDF_IMAGE_ACCEPT = [OPEN_PDF_ACCEPT, ...BROWSER_COMBINE_IMAGE_EXTENSIONS].join(',');
const OPEN_INPUT_ACCEPT = [OPEN_PDF_IMAGE_ACCEPT, OPEN_DJVU_ACCEPT].join(',');

const DEFAULT_FILE_PICKER_DESCRIPTIONS = {
    documents: 'Documents',
    images: 'Images',
    pdfDocuments: 'PDF Documents',
    wordDocuments: 'Word Documents',
    jpegImages: 'JPEG Images',
    pngImages: 'PNG Images',
    tiffImages: 'TIFF Images',
} as const;

type TBrowserFilePickerDescriptionKey = keyof typeof DEFAULT_FILE_PICKER_DESCRIPTIONS;
type TBrowserFilePickerDescriptionProvider = (key: TBrowserFilePickerDescriptionKey) => string;

let filePickerDescriptionProvider: TBrowserFilePickerDescriptionProvider = (key) => DEFAULT_FILE_PICKER_DESCRIPTIONS[key];

function configureBrowserFilePickerDescriptions(provider?: TBrowserFilePickerDescriptionProvider) {
    filePickerDescriptionProvider = provider ?? ((key) => DEFAULT_FILE_PICKER_DESCRIPTIONS[key]);
}

function getFilePickerDescription(key: TBrowserFilePickerDescriptionKey) {
    const description = filePickerDescriptionProvider(key).trim();
    return description.length > 0 ? description : DEFAULT_FILE_PICKER_DESCRIPTIONS[key];
}

function buildOpenPdfPickerTypes(): IFilePickerAcceptType[] {
    return [
        {
            description: getFilePickerDescription('documents'),
            accept: {
                'application/pdf': ['.pdf'],
                'application/octet-stream': ['.djvu', '.djv'],
                'image/*': [...BROWSER_COMBINE_IMAGE_EXTENSIONS],
            },
        },
    ];
}

function buildOpenPdfImagePickerTypes(): IFilePickerAcceptType[] {
    return [
        {
            description: getFilePickerDescription('documents'),
            accept: {
                'application/pdf': ['.pdf'],
                'image/*': [...BROWSER_COMBINE_IMAGE_EXTENSIONS],
            },
        },
    ];
}

function buildImagePickerTypes(): IFilePickerAcceptType[] {
    return [
        {
            description: getFilePickerDescription('images'),
            accept: { 'image/*': [...PLACED_IMAGE_EXTENSIONS] },
        },
    ];
}

function buildPdfSaveTypes(): IFilePickerAcceptType[] {
    return [
        {
            description: getFilePickerDescription('pdfDocuments'),
            accept: { 'application/pdf': ['.pdf'] },
        },
    ];
}

function buildDocxSaveTypes(): IFilePickerAcceptType[] {
    return [
        {
            description: getFilePickerDescription('wordDocuments'),
            accept: { 'application/vnd.openxmlformats-officedocument.wordprocessingml.document': ['.docx'] },
        },
    ];
}

function buildImageExportPickerTypes(format?: TImageExportFormat): IFilePickerAcceptType[] {
    const types: IFilePickerAcceptType[] = [
        {
            description: getFilePickerDescription('jpegImages'),
            accept: { 'image/jpeg': ['.jpg', '.jpeg'] },
        },
        {
            description: getFilePickerDescription('pngImages'),
            accept: { 'image/png': ['.png'] },
        },
        ...buildTiffSaveTypes(),
    ];
    return format ? types.filter((type) => IMAGE_EXPORT_FORMATS[format].mimeType in type.accept) : types;
}

function buildTiffSaveTypes(): IFilePickerAcceptType[] {
    return [
        {
            description: getFilePickerDescription('tiffImages'),
            accept: { 'image/tiff': ['.tif', '.tiff'] },
        },
    ];
}

export {
    OPEN_IMAGE_ACCEPT,
    OPEN_INPUT_ACCEPT,
    OPEN_PDF_IMAGE_ACCEPT,
    buildDocxSaveTypes,
    buildImageExportPickerTypes,
    buildImagePickerTypes,
    buildOpenPdfImagePickerTypes,
    buildOpenPdfPickerTypes,
    buildPdfSaveTypes,
    buildTiffSaveTypes,
    configureBrowserFilePickerDescriptions,
};
export type { TBrowserFilePickerDescriptionKey };
export type { IFilePickerAcceptType } from '@app/platform/browser/browserCapabilityTier';
