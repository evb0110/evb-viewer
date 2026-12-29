import { readFileSync } from 'node:fs';
import * as pdfjs from 'pdfjs-dist/legacy/build/pdf.mjs';
import { createPdfjsNodeDocumentOptions } from '@tests/helpers/pdfjsNodeOracleOptions';

interface IPdfAnnotationSummary {
    total: number;
    bySubtype: Record<string, number>;
}

interface IPdfAnnotationDetails {
    author: string | null;
    subtype: string;
}

interface IPdfjsOutlineSummary {
    title: string;
    pageIndex: number | null;
    items: IPdfjsOutlineSummary[];
}

function getAnnotationAuthor(annotation: { titleObj?: { str?: string | null }; title?: string }) {
    const withObj = annotation.titleObj?.str?.trim();
    if (withObj) {
        return withObj;
    }
    const direct = annotation.title?.trim();
    return direct && direct.length > 0 ? direct : null;
}

async function openPdfWithLowVerbosity(filePath: string | Uint8Array) {
    const data = new Uint8Array(typeof filePath === 'string' ? readFileSync(filePath) : filePath);
    const task = pdfjs.getDocument({
        data,
        ...createPdfjsNodeDocumentOptions(),
    });
    return task.promise;
}

async function readPdfAnnotationDetails(filePath: string): Promise<IPdfAnnotationDetails[]> {
    const document = await openPdfWithLowVerbosity(filePath);
    const details: IPdfAnnotationDetails[] = [];

    try {
        for (let pageNumber = 1; pageNumber <= document.numPages; pageNumber += 1) {
            const page = await document.getPage(pageNumber);
            const annotations = await page.getAnnotations();
            for (const annotation of annotations) {
                details.push({
                    author: getAnnotationAuthor(annotation),
                    subtype: (annotation.subtype ?? 'Unknown').trim(),
                });
            }
        }
    } finally {
        await document.loadingTask.destroy();
    }

    return details;
}

export async function readPdfAnnotationSummary(filePath: string): Promise<IPdfAnnotationSummary> {
    const details = await readPdfAnnotationDetails(filePath);
    const bySubtype: Record<string, number> = {};
    for (const detail of details) {
        bySubtype[detail.subtype] = (bySubtype[detail.subtype] ?? 0) + 1;
    }
    return {
        total: details.length,
        bySubtype,
    };
}

/** Reads page labels and the outline back through pdf.js, independently of the writer. */
export async function readPdfCatalogWithPdfjs(filePath: string | Uint8Array) {
    const task = pdfjs.getDocument({
        data: new Uint8Array(typeof filePath === 'string' ? readFileSync(filePath) : filePath),
        ...createPdfjsNodeDocumentOptions(),
    });
    const document = await task.promise;
    try {
        const summarize = async (items: Awaited<ReturnType<typeof document.getOutline>>): Promise<IPdfjsOutlineSummary[]> =>
            Promise.all(
                (items ?? []).map(async (item) => ({
                    title: item.title,
                    pageIndex: Array.isArray(item.dest) && item.dest[0] ? await document.getPageIndex(item.dest[0]) : null,
                    items: await summarize(item.items),
                })),
            );
        return {
            pageLabels: await document.getPageLabels(),
            bookmarks: await summarize(await document.getOutline()),
        };
    } finally {
        await task.destroy();
    }
}
