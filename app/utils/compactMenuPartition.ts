export const COMPACT_MENU_PARTITION = {
    workspace: ['documents', 'open-file', 'open-recent', 'combine-files', 'settings', 'about'],
    documentSections: ['file', 'edit', 'pages', 'view'],
    inline: ['toggle-sidebar', 'find'],
} as const satisfies Readonly<Record<string, readonly string[]>>;
