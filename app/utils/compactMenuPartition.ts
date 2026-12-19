export const COMPACT_MENU_PARTITION = {
    workspace: ['settings', 'updates', 'documents', 'open-file', 'open-recent', 'combine-files', 'about'],
    documentSections: ['file', 'edit', 'pages', 'view', 'annotate'],
    inline: ['toggle-sidebar', 'find'],
} as const satisfies Readonly<Record<string, readonly string[]>>;
