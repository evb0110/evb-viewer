import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import type { PDFDocumentProxy } from 'pdfjs-dist/legacy/build/pdf.mjs';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { compileWasmBinary, openDocument, type IPdfDocument, type IPdfTextContent } from '@evb/pdf-engine';

const REPO_ROOT = resolve(import.meta.dirname, '../../..');
const READER_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-reader.wasm');
const TILE_WASM_PATH = resolve(REPO_ROOT, 'public/wasm/evb-pdf-tile.wasm');

interface IParityFixtureCase {
    readonly name: string;
    readonly relativePath: string;
    readonly checkLabels?: boolean;
    readonly checkAnnotations?: boolean;
    readonly checkOutline?: boolean;
}

const PARITY_FIXTURES = [
    {
        name: 'tagged prose table',
        relativePath: 'tests/fixtures/pdf-text/tagged-prose-table.pdf',
    },
    {
        name: 'multi-page outline and page labels',
        relativePath: 'tests/fixtures/release/packaged-core-smoke.pdf',
        checkLabels: true,
        checkOutline: true,
    },
    {
        name: 'RTL foreign script',
        relativePath: 'tests/fixtures/browser/search/foreign-rtl.pdf',
    },
    {
        name: 'short Hebrew Semitic RTL',
        relativePath: 'tests/fixtures/electron/semtext/short-hebrew.pdf',
    },
    {
        name: 'cropped page view box',
        relativePath: 'tests/fixtures/pdf-raster/crop.pdf',
    },
    {
        name: 'annotation interoperability',
        relativePath: 'tests/fixtures/electron/interop/synthetic-annotation-interoperability.pdf',
        checkAnnotations: true,
    },
] as const satisfies readonly IParityFixtureCase[];

function normalizeComparableText(items: readonly unknown[]): string {
    return items
        .filter(
            (item): item is { readonly str: string } =>
                typeof item === 'object' && item !== null && 'str' in item && typeof item.str === 'string',
        )
        .map((item) => item.str)
        .join(' ')
        .normalize('NFKC')
        .replace(/\s+/gu, ' ')
        .trim();
}

function expectNumbersClose(actual: readonly number[], expected: readonly number[], tolerance: number, label: string): void {
    expect(actual.length, `${label} length`).toBe(expected.length);
    for (let index = 0; index < expected.length; index += 1) {
        expect(Math.abs(actual[index]! - expected[index]!), `${label}[${String(index)}]`).toBeLessThanOrEqual(tolerance);
    }
}

interface ILoadedParityPair {
    readonly spec: IParityFixtureCase;
    readonly engineDoc: IPdfDocument;
    readonly pdfjsDoc: PDFDocumentProxy;
    readonly pdfjsDestroy: () => Promise<void>;
}

let readerModule: WebAssembly.Module;
let tileModule: WebAssembly.Module;
const loadedPairs = new Map<string, ILoadedParityPair>();

beforeAll(async () => {
    const [compiledReader, compiledTile, pdfjs] = await Promise.all([
        compileWasmBinary(new Uint8Array(readFileSync(READER_WASM_PATH))),
        compileWasmBinary(new Uint8Array(readFileSync(TILE_WASM_PATH))),
        import('pdfjs-dist/legacy/build/pdf.mjs'),
    ]);
    readerModule = compiledReader;
    tileModule = compiledTile;

    const pairs = await Promise.all(
        PARITY_FIXTURES.map(async (spec) => {
            const rawBytes = new Uint8Array(readFileSync(resolve(REPO_ROOT, spec.relativePath)));
            // Pass independent byte buffers so pdf.js worker transfer cannot detach @evb/pdf-engine input.
            const engineBytes = rawBytes.slice();
            const pdfjsBytes = rawBytes.slice();
            const loadingTask = pdfjs.getDocument({
                data: pdfjsBytes,
                useWorkerFetch: false,
                disableFontFace: true,
            });
            const [engineDoc, pdfjsDoc] = await Promise.all([
                openDocument({
                    data: engineBytes,
                    readerWasm: readerModule,
                    tileWasm: tileModule,
                }),
                loadingTask.promise,
            ]);
            return {
                spec,
                engineDoc,
                pdfjsDoc,
                pdfjsDestroy: () => loadingTask.destroy(),
            } satisfies ILoadedParityPair;
        }),
    );

    for (const pair of pairs) {
        loadedPairs.set(pair.spec.name, pair);
    }
});

afterAll(async () => {
    await Promise.all(Array.from(loadedPairs.values()).flatMap((pair) => [pair.engineDoc.loadingTask.destroy(), pair.pdfjsDestroy()]));
    loadedPairs.clear();
});

describe('@evb/pdf-engine differential parity against pdfjs-dist (standalone, zero Electron)', () => {
    for (const fixture of PARITY_FIXTURES) {
        it(`matches pdfjs-dist geometry, viewports, text, labels, outline, and annotations on ${fixture.name}`, async () => {
            const pair = loadedPairs.get(fixture.name);
            expect(pair).toBeDefined();
            const { engineDoc, pdfjsDoc } = pair!;

            // 1. Document page count.
            expect(engineDoc.numPages).toBe(pdfjsDoc.numPages);

            // 2. Page labels parity.
            const [engineLabels, pdfjsLabels] = await Promise.all([engineDoc.getPageLabels(), pdfjsDoc.getPageLabels()]);
            expect(engineLabels).toEqual(pdfjsLabels);
            if ('checkLabels' in fixture && fixture.checkLabels) {
                expect(engineLabels).not.toBeNull();
                expect(engineLabels!.length).toBe(engineDoc.numPages);
            }

            // 3. Outline titles parity when requested.
            if ('checkOutline' in fixture && fixture.checkOutline) {
                const [engineOutline, pdfjsOutline] = await Promise.all([engineDoc.getOutline(), pdfjsDoc.getOutline()]);
                expect(engineOutline).not.toBeNull();
                expect(pdfjsOutline).not.toBeNull();
                expect(engineOutline!.map((item) => item.title)).toEqual(pdfjsOutline!.map((item) => item.title));
            }

            // 4. Per-page geometry, viewport matrices, text content & styles, and annotations.
            for (let pageNumber = 1; pageNumber <= engineDoc.numPages; pageNumber += 1) {
                const [enginePage, pdfjsPage] = await Promise.all([engineDoc.getPage(pageNumber), pdfjsDoc.getPage(pageNumber)]);

                expect(enginePage.rotate, `${fixture.name} p${String(pageNumber)} rotate`).toBe(pdfjsPage.rotate);
                expectNumbersClose(enginePage.view, pdfjsPage.view, 1e-4, `${fixture.name} p${String(pageNumber)} view`);

                for (const scale of [1, 1.5]) {
                    for (const rotation of [enginePage.rotate, (enginePage.rotate + 90) % 360]) {
                        const engineVp = enginePage.getViewport({ scale, rotation });
                        const pdfjsVp = pdfjsPage.getViewport({ scale, rotation });
                        expect(Math.abs(engineVp.width - pdfjsVp.width)).toBeLessThanOrEqual(1e-5);
                        expect(Math.abs(engineVp.height - pdfjsVp.height)).toBeLessThanOrEqual(1e-5);
                        expectNumbersClose(
                            engineVp.transform,
                            pdfjsVp.transform,
                            1e-5,
                            `${fixture.name} p${String(pageNumber)} vp(${String(scale)},${String(rotation)})`,
                        );
                    }
                }

                const [engineText, pdfjsText]: [IPdfTextContent, Awaited<ReturnType<typeof pdfjsPage.getTextContent>>] = await Promise.all([
                    enginePage.getTextContent(),
                    pdfjsPage.getTextContent(),
                ]);
                const engineNormalized = normalizeComparableText(engineText.items);
                const pdfjsNormalized = normalizeComparableText(pdfjsText.items);
                if (pdfjsNormalized.length > 0) {
                    expect(engineNormalized.length, `${fixture.name} p${String(pageNumber)} extracted text`).toBeGreaterThan(0);
                    expect(Object.keys(engineText.styles).length, `${fixture.name} p${String(pageNumber)} styles`).toBeGreaterThan(0);
                    for (const style of Object.values(engineText.styles)) {
                        expect(typeof style.fontFamily).toBe('string');
                        expect(style.fontFamily.length).toBeGreaterThan(0);
                    }
                    // Compare non-whitespace character multisets / normalized tokens so minor spacing differences never mask missing glyphs.
                    const compactEngine = engineNormalized.replace(/\s+/gu, '');
                    const compactPdfjs = pdfjsNormalized.replace(/\s+/gu, '');
                    expect(compactEngine, `${fixture.name} p${String(pageNumber)} text parity`).toBe(compactPdfjs);
                }

                if ('checkAnnotations' in fixture && fixture.checkAnnotations) {
                    const [engineAnnots, pdfjsAnnots] = await Promise.all([
                        enginePage.getAnnotations({ intent: 'display' }),
                        pdfjsPage.getAnnotations({ intent: 'display' }),
                    ]);
                    expect(engineAnnots.length, `${fixture.name} p${String(pageNumber)} annotation count`).toBe(pdfjsAnnots.length);
                    const engineSubtypes = engineAnnots.map((annot) => annot.subtype ?? '').sort();
                    const pdfjsSubtypes = pdfjsAnnots.map((annot: { subtype?: string }) => annot.subtype ?? '').sort();
                    expect(engineSubtypes, `${fixture.name} p${String(pageNumber)} annotation subtypes`).toEqual(pdfjsSubtypes);
                }
            }
        });
    }
});
