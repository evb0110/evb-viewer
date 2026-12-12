const PREFERRED_CLIPBOARD_IMAGE_TYPES = [
    'image/apng',
    'image/avif',
    'image/bmp',
    'image/gif',
    'image/jpeg',
    'image/png',
    'image/webp',
    'image/x-icon',
] as const;

interface IClipboardLike {
    read: Clipboard['read'];
}

/**
 * The image a user's paste event carries. Unlike `navigator.clipboard.read`,
 * it needs no clipboard permission, so it works where a browser blocks that read.
 * Read it while the event is dispatched; the data is unreadable afterwards.
 */
export function readPageAnnotationImageFileFromPasteData(data: { readonly files: ArrayLike<File> } | null) {
    const imageTypes: readonly string[] = PREFERRED_CLIPBOARD_IMAGE_TYPES;
    return Array.from(data?.files ?? []).find((file) => imageTypes.includes(file.type)) ?? null;
}

function isClipboardLike(value: unknown): value is IClipboardLike {
    return typeof value === 'object' && value !== null && typeof Reflect.get(value, 'read') === 'function';
}

const IMAGE_EXTENSION_BY_MIME_TYPE: Readonly<Record<string, string>> = {
    'image/apng': 'apng',
    'image/avif': 'avif',
    'image/bmp': 'bmp',
    'image/gif': 'gif',
    'image/jpeg': 'jpg',
    'image/png': 'png',
    'image/webp': 'webp',
    'image/x-icon': 'ico',
};

export function extensionForImageMimeType(mimeType: string) {
    return IMAGE_EXTENSION_BY_MIME_TYPE[mimeType] ?? 'img';
}

export async function readPageAnnotationImageFileFromClipboard() {
    const navigatorValue: unknown = Reflect.get(globalThis, 'navigator');
    const clipboard: unknown = navigatorValue && typeof navigatorValue === 'object' ? Reflect.get(navigatorValue, 'clipboard') : null;
    if (!isClipboardLike(clipboard)) {
        return null;
    }

    const items = await clipboard.read();
    for (const item of items) {
        const mimeType = PREFERRED_CLIPBOARD_IMAGE_TYPES.find((type) => item.types.includes(type));
        if (!mimeType) {
            continue;
        }

        const blob = await item.getType(mimeType);
        const FileConstructor = Reflect.get(globalThis, 'File') as typeof File | undefined;
        if (!FileConstructor) {
            return null;
        }
        return new FileConstructor([blob], `clipboard-image.${extensionForImageMimeType(mimeType)}`, {
            type: mimeType,
            lastModified: Date.now(),
        });
    }

    return null;
}
