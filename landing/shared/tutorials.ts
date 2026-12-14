export const tutorialGroups = [
    { id: 'pages', slugs: ['extract-pages', 'combine-pdfs', 'organize-pages', 'insert-pages', 'number-pages'] },
    { id: 'reading', slugs: ['equalize-widths', 'facing-pages', 'bookmarks', 'resume-reading', 'split-view', 'find-text'] },
    { id: 'scans', slugs: ['clean-scans', 'searchable-pdf', 'crop-pages', 'review-to-docx'] },
    {
        id: 'share',
        slugs: ['annotate-pdf', 'add-text-arrow', 'insert-image', 'optimize-pdf', 'export-pages', 'copy-region', 'print-pages'],
    },
    { id: 'files', slugs: ['images-to-pdf', 'djvu-to-pdf', 'repair-pdf'] },
] as const satisfies readonly { readonly id: string; readonly slugs: readonly string[] }[];

export type TTutorialSlug = (typeof tutorialGroups)[number]['slugs'][number];
export const tutorialLayouts = ['computer', 'phone', 'mac'] as const;
export type TTutorialLayout = (typeof tutorialLayouts)[number];
export const tutorialRoutes = tutorialGroups
    .map((group) => group.slugs)
    .flat()
    .map((slug) => `/tutorials/${slug}`);

export const relatedTutorials: Partial<Record<TTutorialSlug, TTutorialSlug>> = {
    'extract-pages': 'export-pages',
    'export-pages': 'extract-pages',
    'equalize-widths': 'crop-pages',
    'crop-pages': 'equalize-widths',
    'clean-scans': 'searchable-pdf',
    'searchable-pdf': 'clean-scans',
    'number-pages': 'print-pages',
    'print-pages': 'number-pages',
    'split-view': 'combine-pdfs',
    'combine-pdfs': 'split-view',
};
