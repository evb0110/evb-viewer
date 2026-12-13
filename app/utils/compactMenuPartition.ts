export const COMPACT_MENU_PARTITION = {
    workspace: ['documents', 'open-file', 'open-recent', 'combine-files', 'settings', 'about'],
    document: ['file', 'edit', 'tools', 'pages', 'view'],
    inline: ['toggle-sidebar', 'find'],
} as const satisfies Readonly<Record<string, readonly string[]>>;
