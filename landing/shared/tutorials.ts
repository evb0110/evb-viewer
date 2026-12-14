import type { TLocale } from '../../packages/i18n-core/localeCodes';
import addTextArrow from '../app/tutorials/add-text-arrow.json';
import annotatePdf from '../app/tutorials/annotate-pdf.json';
import bookmarks from '../app/tutorials/bookmarks.json';
import cleanScans from '../app/tutorials/clean-scans.json';
import combinePdfs from '../app/tutorials/combine-pdfs.json';
import cropPages from '../app/tutorials/crop-pages.json';
import equalizeWidths from '../app/tutorials/equalize-widths.json';
import exportPages from '../app/tutorials/export-pages.json';
import facingPages from '../app/tutorials/facing-pages.json';
import findText from '../app/tutorials/find-text.json';
import insertImage from '../app/tutorials/insert-image.json';
import insertPages from '../app/tutorials/insert-pages.json';
import numberPages from '../app/tutorials/number-pages.json';
import optimizePdf from '../app/tutorials/optimize-pdf.json';
import organizePages from '../app/tutorials/organize-pages.json';
import resumeReading from '../app/tutorials/resume-reading.json';
import reviewToDocx from '../app/tutorials/review-to-docx.json';
import searchablePdf from '../app/tutorials/searchable-pdf.json';
import splitView from '../app/tutorials/split-view.json';

export const tutorialGroups = ['pages', 'scans', 'reading', 'share'] as const;

interface ITutorial {
    readonly slug: string;
    readonly group: (typeof tutorialGroups)[number];
    readonly translations: Readonly<
        Record<
            TLocale,
            {
                readonly title: string;
                readonly description: string;
                readonly aliases?: string;
                readonly steps: readonly { readonly title: string; readonly text: string }[];
            }
        >
    >;
}

export const captionedTutorials: readonly ITutorial[] = [
    { slug: 'combine-pdfs', group: 'pages', translations: combinePdfs },
    { slug: 'organize-pages', group: 'pages', translations: organizePages },
    { slug: 'insert-pages', group: 'pages', translations: insertPages },
    { slug: 'number-pages', group: 'pages', translations: numberPages },
    { slug: 'searchable-pdf', group: 'scans', translations: searchablePdf },
    { slug: 'clean-scans', group: 'scans', translations: cleanScans },
    { slug: 'crop-pages', group: 'scans', translations: cropPages },
    { slug: 'review-to-docx', group: 'scans', translations: reviewToDocx },
    { slug: 'equalize-widths', group: 'reading', translations: equalizeWidths },
    { slug: 'facing-pages', group: 'reading', translations: facingPages },
    { slug: 'bookmarks', group: 'reading', translations: bookmarks },
    { slug: 'resume-reading', group: 'reading', translations: resumeReading },
    { slug: 'split-view', group: 'reading', translations: splitView },
    { slug: 'find-text', group: 'reading', translations: findText },
    { slug: 'annotate-pdf', group: 'share', translations: annotatePdf },
    { slug: 'add-text-arrow', group: 'share', translations: addTextArrow },
    { slug: 'insert-image', group: 'share', translations: insertImage },
    { slug: 'optimize-pdf', group: 'share', translations: optimizePdf },
    { slug: 'export-pages', group: 'share', translations: exportPages },
];

export const tutorialRoutes = ['/tutorials/extract-pages', ...captionedTutorials.map(({ slug }) => `/tutorials/${slug}`)];
