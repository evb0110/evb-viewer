export const COMPACT_MENU_PARTITION = {
    documentSections: ['file', 'edit', 'pages', 'view', 'annotate'],
} as const satisfies Readonly<Record<string, readonly string[]>>;
