import { mkdtemp, open, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { range } from 'es-toolkit/math';
import * as v from 'valibot';
import type { TextPurpose } from '@contracts/engine.generated';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { nativeTextPage, readNativePageText } from '@pdf-core/nativeTextPage';
import type { IPageText } from '@pdf-core/pageText';
import { createPdfConformanceProfile } from '@pdf-core/pdfConformanceHelpers';
import { runEngine } from '@scripts/lib/runEngine';
import { removeTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';

export type TPdfTextPurpose = Extract<TextPurpose, 'catalog' | 'visible-search'>;

async function withScratch<T>(use: (directory: string) => Promise<T>) {
    const directory = await mkdtemp(join(tmpdir(), 'evb-engine-pdf-'));
    try {
        return await use(directory);
    } finally {
        await removeTemporaryDirectory(directory);
    }
}

export async function getPdfPageCount(path: string) {
    return (await runEngine({ kind: 'pdf-structure', options: { kind: 'page-count' } }, [path])).report.pageCount;
}

/** The file must open without structural recovery. */
export async function verifyPdfStructureStrict(path: string) {
    const { report } = await runEngine({ kind: 'pdf-structure', options: { kind: 'check' } }, [path]);
    if (!report.pageCount || report.warnings.length) {
        throw new Error(report.warnings.join('\n') || 'PDF has no pages');
    }
}

/** Engine text of the requested pages, ending early where the document ends. */
export async function readNativeTextPages(path: string, purpose: TextPurpose, pages: readonly number[], increment?: Uint8Array) {
    return withScratch(async (scratch) => {
        const inputs = [path];
        if (increment) {
            const incrementPath = join(scratch, 'increment');
            await writeFile(incrementPath, increment);
            inputs.push(incrementPath);
        }
        const outputPath = join(scratch, 'pages');
        await runEngine({ kind: 'search', options: { op: 'text', purpose, pages: [...pages] } }, inputs, { outputPath });
        const file = await open(outputPath);
        try {
            return await Array.fromAsync(file.readLines(), nativeTextPage);
        } finally {
            await file.close();
        }
    });
}

export async function extractPdfDocumentText(
    path: string,
    { firstPage = 1, lastPage }: { firstPage?: number; lastPage?: number } = {},
    {
        purpose = 'visible-search',
        pageNumbers,
        maxPageBytes,
    }: { purpose?: TPdfTextPurpose; pageNumbers?: readonly number[]; maxPageBytes?: number } = {},
): Promise<IPageText[]> {
    const pages = pageNumbers ? [...pageNumbers].sort((a, b) => a - b) : range(firstPage, (lastPage ?? (await getPdfPageCount(path))) + 1);
    const texts: IPageText[] = [];
    for (const page of await readNativeTextPages(path, purpose, pages)) {
        const text = await readNativePageText(page, purpose, { maxPageBytes });
        texts.push(text);
        if (text.overBudget) {
            break;
        }
    }
    return texts;
}

const CONFORMANCE_FACTS_SCHEMA = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    hasAcroFormFields: v.nullable(v.boolean()),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']),
});

/** Conformance facts, read from a repaired copy where the xref table is corrupt. */
export async function analyzePdfConformancePath(path: string) {
    const read = async (source: string) =>
        createPdfConformanceProfile(
            v.parse(
                CONFORMANCE_FACTS_SCHEMA,
                (await runEngine({ kind: 'pdf-operation', options: { operation: 'conformance', afterPage: 0 } }, [source])).report.data,
            ),
        );
    try {
        return await read(path);
    } catch (error) {
        if (!hasNativeErrorCode(error) || error.code !== 'corrupt-xref') {
            throw error;
        }
        return withScratch(async (scratch) => {
            const outputPath = join(scratch, 'repaired.pdf');
            await runEngine({ kind: 'pdf-structure', options: { kind: 'conformance-repair' } }, [path], { outputPath });
            return read(outputPath);
        });
    }
}

/** Converts an indirect DjVu document whose component files are given in page order. */
export async function convertIndirectDjvu(path: string, components: readonly string[], outputPath: string) {
    await runEngine(
        { kind: 'djvu-to-pdf', options: { components: [...components] } },
        [path, ...components.map((component) => join(dirname(path), component))],
        { outputPath },
    );
    return outputPath;
}

export async function combineToPdf(
    inputs: readonly string[],
    outputPath: string,
    options: { signal?: AbortSignal; onProgress?: (completed: number, total: number) => void } = {},
) {
    const { output } = await runEngine({ kind: 'images-to-pdf', options: { names: inputs.map((input) => basename(input)) } }, inputs, {
        ...options,
        outputPath,
    });
    if (!output) {
        throw new Error('Combining produced no PDF');
    }
    return output;
}
