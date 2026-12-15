export const tutorialGroups = [
    { id: 'pages', slugs: ['extract-pages', 'combine-pdfs', 'organize-pages', 'insert-pages', 'number-pages'] },
    { id: 'reading', slugs: ['equalize-widths', 'facing-pages', 'bookmarks', 'resume-reading', 'split-view', 'find-text'] },
    { id: 'scans', slugs: ['clean-scans', 'searchable-pdf', 'crop-pages', 'review-to-docx'] },
    {
        id: 'share',
        slugs: ['annotate-pdf', 'add-text-arrow', 'insert-image', 'optimize-pdf', 'export-pages', 'copy-region', 'print-pages'],
    },
    { id: 'files', slugs: ['images-to-pdf', 'djvu-to-pdf', 'repair-pdf'] },
    { id: 'android', slugs: ['android-updates', 'android-share-pdf'] },
] as const satisfies readonly { readonly id: string; readonly slugs: readonly string[] }[];

export type TTutorialSlug = (typeof tutorialGroups)[number]['slugs'][number];
export const tutorialLayouts = ['computer', 'phone', 'mac', 'android'] as const;
export type TTutorialLayout = (typeof tutorialLayouts)[number];
export function tutorialPrimaryLayout(slug: TTutorialSlug): TTutorialLayout {
    if (slug === 'android-updates' || slug === 'android-share-pdf') {
        return 'android';
    }
    return slug === 'copy-region' ? 'mac' : 'computer';
}

export function isPortraitTutorialLayout(view: TTutorialLayout): boolean {
    return view === 'phone' || view === 'android';
}

export function isBrowserTutorialLayout(view: TTutorialLayout): boolean {
    return view === 'computer' || view === 'phone';
}

export function tutorialFilmStem(view: TTutorialLayout, russian: boolean): string {
    const version = isPortraitTutorialLayout(view) ? 'v4-' : 'v3-';
    return version + view + (russian ? '-ru' : '');
}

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
    'android-updates': 'android-share-pdf',
    'android-share-pdf': 'android-updates',
    'combine-pdfs': 'split-view',
};
