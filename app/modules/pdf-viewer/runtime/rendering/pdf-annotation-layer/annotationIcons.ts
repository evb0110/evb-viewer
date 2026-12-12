/**
 * Self-contained, CSP-safe (`img-src 'self' data:`) SVG icons for standard
 * PDF Text (ISO 32000-1 Table 172) and FileAttachment (Table 184) annotations.
 * Used when an annotation has no appearance stream and no own canvas.
 */

const TEXT_ICON_ALIASES: ReadonlyMap<string, string> = new Map([
    ['check', 'check'],
    ['checkmark', 'check'],
    ['comment', 'comment'],
    ['help', 'help'],
    ['insert', 'insert'],
    ['key', 'key'],
    ['newparagraph', 'newparagraph'],
    ['noicon', 'noicon'],
    ['note', 'note'],
    ['paragraph', 'paragraph'],
]);

const ATTACHMENT_ICON_ALIASES: ReadonlyMap<string, string> = new Map([
    ['graph', 'graph'],
    ['paperclip', 'paperclip'],
    ['pushpin', 'pushpin'],
    ['tag', 'tag'],
]);

function encodeSvgDataUri(body: string): string {
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24">${body}</svg>`;
    return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

const INLINE_ICON_DATA_URIS: ReadonlyMap<string, string> = new Map([
    [
        'note',
        encodeSvgDataUri(
            '<rect x="3" y="3" width="18" height="18" rx="2" fill="#facc15" stroke="#422006" stroke-width="1.5"/>' +
                '<line x1="7" y1="8" x2="17" y2="8" stroke="#422006" stroke-width="1.5" stroke-linecap="round"/>' +
                '<line x1="7" y1="12" x2="17" y2="12" stroke="#422006" stroke-width="1.5" stroke-linecap="round"/>' +
                '<line x1="7" y1="16" x2="13" y2="16" stroke="#422006" stroke-width="1.5" stroke-linecap="round"/>',
        ),
    ],
    [
        'comment',
        encodeSvgDataUri(
            '<path d="M4 5h16a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H9l-5 4v-4a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1z" fill="#facc15" stroke="#422006" stroke-width="1.5" stroke-linejoin="round"/>',
        ),
    ],
    [
        'help',
        encodeSvgDataUri(
            '<circle cx="12" cy="12" r="9" fill="#facc15" stroke="#422006" stroke-width="1.5"/>' +
                '<path d="M9.5 9.2a2.6 2.6 0 0 1 5 1c0 1.6-2.5 1.9-2.5 3.6" fill="none" stroke="#422006" stroke-width="1.8" stroke-linecap="round"/>' +
                '<circle cx="12" cy="17.2" r="1.1" fill="#422006"/>',
        ),
    ],
    [
        'insert',
        encodeSvgDataUri('<polygon points="12,4 20,20 4,20" fill="#facc15" stroke="#422006" stroke-width="1.5" stroke-linejoin="round"/>'),
    ],
    [
        'key',
        encodeSvgDataUri(
            '<circle cx="8" cy="12" r="4.2" fill="#facc15" stroke="#422006" stroke-width="1.5"/>' +
                '<path d="M12.2 12H21m-3 0v3m-3-3v2.5" fill="none" stroke="#422006" stroke-width="1.8" stroke-linecap="round"/>',
        ),
    ],
    [
        'newparagraph',
        encodeSvgDataUri('<polygon points="12,4 20,19 4,19" fill="#facc15" stroke="#422006" stroke-width="1.5" stroke-linejoin="round"/>'),
    ],
    [
        'paragraph',
        encodeSvgDataUri(
            '<rect x="3" y="3" width="18" height="18" rx="2" fill="#facc15" stroke="#422006" stroke-width="1.5"/>' +
                '<path d="M11 17V7h5M14 17V7m-3 0a3.5 3.5 0 0 0 0 7" fill="none" stroke="#422006" stroke-width="1.7" stroke-linecap="round"/>',
        ),
    ],
    [
        'check',
        encodeSvgDataUri(
            '<rect x="3" y="3" width="18" height="18" rx="2" fill="#facc15" stroke="#422006" stroke-width="1.5"/>' +
                '<path d="M7 12.5l3.2 3.2L17 8.8" fill="none" stroke="#422006" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>',
        ),
    ],
    ['noicon', encodeSvgDataUri('')],
    [
        'paperclip',
        encodeSvgDataUri(
            '<path d="M15.5 7.5l-6.8 6.8a2.3 2.3 0 0 0 3.2 3.2l7.4-7.4a3.8 3.8 0 0 0-5.4-5.4L6.1 12.5a5.3 5.3 0 0 0 7.5 7.5l6.5-6.5" fill="none" stroke="#1f2937" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>',
        ),
    ],
    [
        'pushpin',
        encodeSvgDataUri(
            '<path d="M9 4h6l-1 5 3 3v2H7v-2l3-3-1-5zm3 10v6" fill="#e5e7eb" stroke="#1f2937" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>',
        ),
    ],
    [
        'graph',
        encodeSvgDataUri(
            '<rect x="3" y="3" width="18" height="18" rx="2" fill="#f3f4f6" stroke="#1f2937" stroke-width="1.5"/>' +
                '<path d="M7 16v-4m5 4V8m5 8v-6" stroke="#1f2937" stroke-width="2" stroke-linecap="round"/>',
        ),
    ],
    [
        'tag',
        encodeSvgDataUri(
            '<path d="M4 11V5a1 1 0 0 1 1-1h6l8.5 8.5a1.4 1.4 0 0 1 0 2l-5 5a1.4 1.4 0 0 1-2 0L4 11z" fill="#e5e7eb" stroke="#1f2937" stroke-width="1.5" stroke-linejoin="round"/>' +
                '<circle cx="8.5" cy="8.5" r="1.4" fill="#1f2937"/>',
        ),
    ],
]);

export function sanitizeImageResourcesPath(rawPath: string | undefined): string | null {
    if (typeof rawPath !== 'string') {
        return null;
    }
    const trimmed = rawPath.trim();
    if (trimmed.length === 0) {
        return null;
    }
    if (trimmed.startsWith('/') || trimmed.startsWith('./') || trimmed.startsWith('../')) {
        return trimmed.endsWith('/') ? trimmed : `${trimmed}/`;
    }
    try {
        const parsed = new URL(trimmed);
        if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
            const serialized = parsed.toString();
            return serialized.endsWith('/') ? serialized : `${serialized}/`;
        }
    } catch {
        return null;
    }
    return null;
}

export function resolveAnnotationIconKey(kind: 'text' | 'fileattachment', rawName: string | undefined): string {
    const normalized = typeof rawName === 'string' ? rawName.trim().toLowerCase() : '';
    if (kind === 'fileattachment') {
        return ATTACHMENT_ICON_ALIASES.get(normalized) ?? 'pushpin';
    }
    return TEXT_ICON_ALIASES.get(normalized) ?? 'note';
}

export function resolveAnnotationIconSrc(
    kind: 'text' | 'fileattachment',
    rawName: string | undefined,
    imageResourcesPath: string | null,
): string {
    const iconKey = resolveAnnotationIconKey(kind, rawName);
    if (imageResourcesPath && iconKey !== 'graph' && iconKey !== 'tag') {
        return `${imageResourcesPath}annotation-${iconKey}.svg`;
    }
    return INLINE_ICON_DATA_URIS.get(iconKey) ?? INLINE_ICON_DATA_URIS.get(kind === 'fileattachment' ? 'pushpin' : 'note')!;
}
