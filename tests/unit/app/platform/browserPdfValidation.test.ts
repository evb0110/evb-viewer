import type * as TViMockOriginalModule from '@app/utils/yieldToBrowser';

import { readFile } from 'node:fs/promises';
import { join } from 'node:path';
import { beforeEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import { getPdfLosslessOptimizationSkipReason } from '@pdf-core/pdfConformanceHelpers';
import { createPdfConformanceFixture, type TPdfConformanceFixtureKind } from '@tests/helpers/createPdfConformanceFixture';

const browserDocumentStoreMock = vi.hoisted(() => ({
    stat: vi.fn(),
    requireEntry: vi.fn(async () => ({ fileName: 'User $& file.pdf' })),
    read: vi.fn(),
    readRange: vi.fn(),
    readableBlob: vi.fn(),
    readableRevision: vi.fn(),
    getDocumentRevision: vi.fn(async () => ({ token: 'revision-1' })),
    assertDocumentRevisionCurrent: vi.fn(async (_path: string, _token: string, _options?: unknown) => undefined),
}));
/** The store's pair of a Blob and its revision, from the two reads it pairs. */
const readableRevisionOfMocks = async (path: string) => ({
    blob: (await browserDocumentStoreMock.readableBlob(path)) as Blob,
    token: (await browserDocumentStoreMock.getDocumentRevision()).token,
});

vi.mock('@app/platform/browserDocumentStore', () => ({ browserDocumentStore: browserDocumentStoreMock }));
const pdfLoaderMock = vi.hoisted(() => ({
    loadBrowserPdfDocument: vi.fn(),
}));
vi.mock('@app/platform/browser-api/loadBrowserPdfDocument', () => ({
    loadBrowserPdfDocument: pdfLoaderMock.loadBrowserPdfDocument,
}));
vi.mock('@app/utils/yieldToBrowser', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    yieldToBrowser: vi.fn(async () => {}),
}));
// The worker runs the same page-ops WASM; this runs it in the test process.
const runPageOpsInProcess = vi.hoisted(() =>
    vi.fn(async (type: 'conformance', payload: { source: Blob }) => {
        const { isBrowserPageOpsWasmFailure, tryRunBrowserPageOpsWithWasm } =
            await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm(type, payload);
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        return result;
    }),
);
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({ runBrowserPageOpsWorkerRequest: runPageOpsInProcess }));

const engineRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/runBrowserEngine', () => ({ runBrowserEngine: engineRun }));

const NativeWebAssembly = WebAssembly;

async function stubPageOpsWasmFetch() {
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response(Uint8Array.from(wasmBytes).buffer)),
    );
}

function storeDocument(bytes: Uint8Array) {
    browserDocumentStoreMock.stat.mockResolvedValue({ size: bytes.byteLength });
    browserDocumentStoreMock.read.mockResolvedValue(bytes);
    browserDocumentStoreMock.readableBlob.mockResolvedValue(new Blob([bytes as BlobPart]));
    browserDocumentStoreMock.readRange.mockImplementation(async (_path: string, offset: number, length: number) =>
        bytes.slice(offset, offset + length),
    );
}

describe('browserPdfValidation', () => {
    beforeEach(() => {
        vi.resetModules();
        engineRun.mockReset();
        engineRun.mockResolvedValue({ report: { pageCount: 1, warnings: [] }, output: null });
        runPageOpsInProcess.mockClear();
        vi.unstubAllGlobals();
        browserDocumentStoreMock.stat.mockReset();
        browserDocumentStoreMock.read.mockReset();
        browserDocumentStoreMock.readableBlob.mockReset();
        browserDocumentStoreMock.readableRevision.mockReset();
        browserDocumentStoreMock.readableRevision.mockImplementation(readableRevisionOfMocks);
        browserDocumentStoreMock.readRange.mockReset();
        browserDocumentStoreMock.readRange.mockImplementation(
            async (_path: string, _offset: number, length: number) => new Uint8Array(length),
        );
        browserDocumentStoreMock.read.mockResolvedValue(new Uint8Array([0x25, 0x50, 0x44, 0x46]));
    });

    // Desktop's profile for the same structure: pdfConformancePathAnalysis.ts
    // composes the native facts and byte markers with the shared policy.
    it.each<{
        kind: TPdfConformanceFixtureKind;
        expected: Record<string, unknown>;
    }>([
        {
            kind: 'xfa',
            expected: {
                hasAcroForm: true,
                hasXfa: true,
                canIncrementalSave: false,
                saveRestrictions: ['xfa_forms_are_not_supported_for_rewrite', 'incremental_save_not_supported'],
            },
        },
        {
            kind: 'signed',
            expected: {
                isSigned: true,
                hasAcroForm: true,
                canIncrementalSave: true,
                saveRestrictions: ['signed_original_requires_save_as'],
            },
        },
    ])('reports the structure of a $kind PDF', async ({ kind, expected }) => {
        await stubPageOpsWasmFetch();
        storeDocument(await createPdfConformanceFixture(kind));

        const { analyzeBrowserPdfConformance } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).resolves.toMatchObject(expected);
    });

    it('reads an unsigned signature field as unsigned for Save and Optimize alike', async () => {
        await stubPageOpsWasmFetch();
        const bytes = await createPdfConformanceFixture('unsigned-signature-field');
        storeDocument(bytes);

        const { analyzeBrowserPdfConformance, analyzeBrowserPdfConformanceData } =
            await import('@app/platform/browser-api/browserPdfValidation');
        const unsigned = {
            isSigned: false,
            hasAcroForm: true,
            canIncrementalSave: true,
            saveRestrictions: [],
        };
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).resolves.toMatchObject(unsigned);
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf', { purpose: 'save-restrictions' })).resolves.toMatchObject(unsigned);
        expect(getPdfLosslessOptimizationSkipReason(await analyzeBrowserPdfConformanceData(bytes))).toBeNull();
    });

    it('rejects a document whose structure cannot be read instead of guessing its facts', async () => {
        await stubPageOpsWasmFetch();
        storeDocument(new TextEncoder().encode('%PDF-1.7\n/ByteRange [0 1 2 3]\nnot a PDF body\n%%EOF\n'));

        const { analyzeBrowserPdfConformance } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf', { purpose: 'save-restrictions' })).rejects.toThrow();
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).rejects.toThrow();
    });

    it('reads authoritative catalog XMP (plain, RDF attributes, Flate, alt prefix), rejects orphan/oversized XMP, and tolerates bad-acroform/unreachable-bad-object', async () => {
        await stubPageOpsWasmFetch();
        const { deflateSync } = await import('node:zlib');
        const buildPdf = (objects: Array<[number, Uint8Array]>) => {
            const enc = (text: string) => new TextEncoder().encode(text);
            const chunks: Uint8Array[] = [enc('%PDF-1.7\n%\xf0\xf1\xf2\xf3\n')];
            let pos = chunks[0]!.byteLength;
            const maxId = Math.max(...objects.map(([id]) => id));
            const offsets = new Map<number, number>();
            for (const [id, body] of objects) {
                offsets.set(id, pos);
                const head = enc(`${id} 0 obj\n`);
                const tail = enc('\nendobj\n');
                chunks.push(head, body, tail);
                pos += head.byteLength + body.byteLength + tail.byteLength;
            }
            const xrefPos = pos;
            let xref = `xref\n0 ${maxId + 1}\n0000000000 65535 f \n`;
            for (let i = 1; i <= maxId; i += 1) {
                const off = offsets.get(i);
                xref += off === undefined ? '0000000000 65535 f \n' : `${String(off).padStart(10, '0')} 00000 n \n`;
            }
            xref += `trailer\n<< /Size ${maxId + 1} /Root 1 0 R >>\nstartxref\n${xrefPos}\n%%EOF\n`;
            chunks.push(enc(xref));
            const out = new Uint8Array(chunks.reduce((sum, c) => sum + c.byteLength, 0));
            let at = 0;
            for (const chunk of chunks) {
                out.set(chunk, at);
                at += chunk.byteLength;
            }
            return out;
        };
        const base = (catalogExtra: string): Array<[number, Uint8Array]> => {
            const enc = (text: string) => new TextEncoder().encode(text);
            return [
                [1, enc(`<< /Type /Catalog /Pages 2 0 R ${catalogExtra} >>`)],
                [2, enc('<< /Type /Pages /Count 1 /Kids [3 0 R] >>')],
                [3, enc('<< /Type /Page /Parent 2 0 R /Resources << >> /MediaBox [0 0 200 200] /Contents 4 0 R >>')],
                [4, enc('<< /Length 25 >>\nstream\n0 0 0 rg 10 10 30 40 re f\nendstream')],
            ];
        };
        const metaObj = (extra: string, body: Uint8Array) => {
            const enc = (text: string) => new TextEncoder().encode(text);
            const head = enc(`<< /Type /Metadata /Subtype /XML /Length ${body.byteLength} ${extra} >>\nstream\n`);
            const tail = enc('\nendstream');
            const out = new Uint8Array(head.byteLength + body.byteLength + tail.byteLength);
            out.set(head, 0);
            out.set(body, head.byteLength);
            out.set(tail, head.byteLength + body.byteLength);
            return out;
        };

        const plainXmp = new TextEncoder().encode(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/"><pdfaid:part>2</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description></rdf:RDF></x:xmpmeta>',
        );
        const attrXmp = new TextEncoder().encode(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="2" pdfaid:conformance="B"/></rdf:RDF></x:xmpmeta>',
        );
        const altPrefixXmp = new TextEncoder().encode(
            '<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:pa="http://www.aiim.org/pdfa/ns/id/"><pa:part>3</pa:part><pa:conformance>u</pa:conformance></rdf:Description></rdf:RDF></x:xmpmeta>',
        );
        const overCapXmp = new Uint8Array(2 * 1024 * 1024 + 64);
        overCapXmp.fill(0x20);
        overCapXmp.set(plainXmp, 0);

        const { analyzeBrowserPdfConformance, analyzeBrowserPdfConformanceData } =
            await import('@app/platform/browser-api/browserPdfValidation');

        const cases: Array<[string, Uint8Array, Record<string, unknown>]> = [
            [
                'xmp-plain',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', plainXmp)]]),
                { pdfaLevel: 'PDF/A-2B', isEncrypted: false },
            ],
            [
                'xmp-rdf-attributes',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', attrXmp)]]),
                { pdfaLevel: 'PDF/A-2B', isEncrypted: false },
            ],
            [
                'xmp-flate',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('/Filter /FlateDecode', new Uint8Array(deflateSync(plainXmp)))]]),
                { pdfaLevel: 'PDF/A-2B', isEncrypted: false },
            ],
            [
                'xmp-alt-prefix',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', altPrefixXmp)]]),
                { pdfaLevel: 'PDF/A-3U', isEncrypted: false },
            ],
            ['xmp-orphan', buildPdf([...base(''), [5, metaObj('', plainXmp)]]), { pdfaLevel: null, isEncrypted: false }],
            [
                'xmp-over-2mib',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', overCapXmp)]]),
                { pdfaLevel: null, isEncrypted: false },
            ],
            ['bad-acroform', buildPdf(base('/AcroForm 17')), { hasAcroForm: false, isEncrypted: false, pdfaLevel: null }],
            [
                'unreachable-bad-object',
                buildPdf([...base(''), [5, new TextEncoder().encode('<< /Broken')]]),
                { isSigned: false, isEncrypted: false, pdfaLevel: null },
            ],
            [
                'encrypt-comment',
                buildPdf([
                    ...base('').slice(0, 3),
                    [4, new TextEncoder().encode('<< /Length 36 >>\nstream\n% /Encrypt\n0 0 0 rg 10 10 30 40 re f\nendstream')],
                ]),
                { isEncrypted: false, canIncrementalSave: true, pdfaLevel: null },
            ],
        ];

        for (const [label, bytes, expected] of cases) {
            storeDocument(bytes);
            await expect(analyzeBrowserPdfConformance(`/tmp/${label}.pdf`), label).resolves.toMatchObject(expected);
            await expect(analyzeBrowserPdfConformanceData(bytes), `${label} data`).resolves.toMatchObject(expected);
        }

        // Reachable bad object must still fail closed.
        const reachableBad = buildPdf([...base('/ViewerPreferences 5 0 R'), [5, new TextEncoder().encode('<< /Broken')]]);
        storeDocument(reachableBad);
        await expect(analyzeBrowserPdfConformance('/tmp/reachable-bad.pdf')).rejects.toThrow();
    });

    it('accepts warnings and preserves caller bytes and display names', async () => {
        const data = Uint8Array.of(1, 2, 3);
        engineRun.mockResolvedValue({ report: { pageCount: 1, warnings: ['information', 'warning /work/output.pdf'] } });
        const { validateBrowserPdfData } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfData(data, { fileName: 'My $& file.pdf' })).resolves.toEqual({
            isValid: true,
            tool: 'native',
            errors: [],
            warnings: ['information', 'warning My $& file.pdf'],
        });
        expect(data).toEqual(Uint8Array.of(1, 2, 3));
    });

    it('refuses a 0-page PDF with a typed no-pages open refusal and distinct save error', async () => {
        storeDocument(Uint8Array.of(1));
        engineRun.mockResolvedValue({ report: { pageCount: 0, warnings: [] } });
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'opening' })).rejects.toMatchObject({
            code: 'no-pages',
        });
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'save' })).resolves.toMatchObject({
            isValid: false,
            errors: ['PDF has no pages'],
            warnings: [],
        });
    });

    it('checks the page tree on open and surfaces warnings', async () => {
        storeDocument(Uint8Array.of(1));
        engineRun.mockResolvedValue({ report: { pageCount: 2, warnings: ['warning /work/input.pdf'] } });
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'opening' })).resolves.toMatchObject({
            isValid: true,
            warnings: ['warning User $& file.pdf'],
        });
        // The engine's worker reads the document's own file by range; the window never reads it whole.
        expect(engineRun).toHaveBeenCalledWith(
            { kind: 'pdf-structure', options: { kind: 'page-count' } },
            [expect.any(Blob)],
            expect.any(Object),
        );
        expect(new Uint8Array(await (engineRun.mock.calls[0]![1][0] as Blob).arrayBuffer())).toEqual(Uint8Array.of(1));
        expect(browserDocumentStoreMock.read).not.toHaveBeenCalled();
    });

    it('refuses damage without a structural fallback', async () => {
        engineRun.mockRejectedValue(new Error('damaged'));
        const { validateBrowserPdfData } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfData(Uint8Array.of(1))).resolves.toMatchObject({
            isValid: false,
            errors: ['damaged'],
            warnings: [],
        });
        expect(runPageOpsInProcess).not.toHaveBeenCalled();
    });

    it('reports no result for a stored revision that changed while its full check failed', async () => {
        await stubPageOpsWasmFetch();
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        // Revision 1 is damaged; revision 2, saved while the engine ran on revision 1, is sound.
        storeDocument(Uint8Array.of(1, 2, 3));
        const stale = Object.assign(new Error('The document changed'), { code: 'stale-revision' });
        const current = browserDocumentStoreMock.assertDocumentRevisionCurrent.getMockImplementation()!;
        onTestFinished(() => void browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(current));
        engineRun.mockImplementationOnce(async () => {
            storeDocument(await createPdfConformanceFixture('plain'));
            browserDocumentStoreMock.assertDocumentRevisionCurrent.mockRejectedValue(stale);
            throw new Error('damaged');
        });
        await expect(validateBrowserPdfPath('browser://documents/input')).rejects.toBe(stale);
        expect(browserDocumentStoreMock.readableBlob).toHaveBeenCalledOnce();
        expect(new Uint8Array(await engineRun.mock.calls[0]![1][0].arrayBuffer())).toEqual(Uint8Array.of(1, 2, 3));
    });

    it('reports no result for an edit validated while the document was undone to the revision before it', async () => {
        await stubPageOpsWasmFetch();
        const { validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        // Revision A is damaged; B, an edit of it, is sound. The edit lands before validation reads the document,
        // and is undone while the engine checks it.
        const revisions = { A: Uint8Array.of(1, 2, 3), B: await createPdfConformanceFixture('plain') };
        let current: keyof typeof revisions = 'A';
        const stale = Object.assign(new Error('The document changed'), { code: 'stale-revision' });
        storeDocument(revisions.A);
        browserDocumentStoreMock.getDocumentRevision.mockImplementation(async () => ({ token: current }));
        browserDocumentStoreMock.readableBlob.mockImplementation(async () => {
            current = 'B';
            return new Blob([revisions[current] as BlobPart]);
        });
        browserDocumentStoreMock.readableRevision.mockImplementation(async () => {
            current = 'B';
            return { blob: new Blob([revisions[current] as BlobPart]), token: current };
        });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(async (_path, token) => {
            if (token !== current) {
                throw stale;
            }
        });
        onTestFinished(() => {
            browserDocumentStoreMock.getDocumentRevision.mockImplementation(async () => ({ token: 'revision-1' }));
            browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(async () => undefined);
        });
        engineRun.mockImplementationOnce(async (_job, [input]: [Blob]) => {
            const sound = new Uint8Array(await input.arrayBuffer()).byteLength === revisions.B.byteLength;
            current = 'A';
            if (!sound) {
                throw new Error('damaged');
            }
            return { report: { pageCount: 1, warnings: [] } };
        });

        // B's result is not A's: A is current again, and its check has not run.
        await expect(validateBrowserPdfPath('browser://documents/input')).rejects.toBe(stale);
        expect(engineRun).toHaveBeenCalledOnce();
    });

    it('keeps the above-cap range route with an explicit diagnostic and refuses data before copying', async () => {
        const { BROWSER_PAGE_OPS_MAX_REQUEST_BYTES } = await import('@contracts/browserPageOpsLimits');
        const large = Object.defineProperty(new Blob(), 'size', { value: BROWSER_PAGE_OPS_MAX_REQUEST_BYTES + 1 });
        browserDocumentStoreMock.readableBlob.mockResolvedValue(large);
        const destroy = vi.fn(async () => {});
        pdfLoaderMock.loadBrowserPdfDocument.mockResolvedValue({ numPages: 1, loadingTask: { destroy } });
        const { validateBrowserPdfPath, validateBrowserPdfData } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/large')).resolves.toMatchObject({
            isValid: true,
            tool: 'browser',
            warnings: [expect.stringContaining(`${Math.round(BROWSER_PAGE_OPS_MAX_REQUEST_BYTES / (1024 * 1024))} MiB`)],
        });
        // No oversized allocation is needed to prove admission happens before slice/transfer.
        const data = Uint8Array.of(1);
        Object.defineProperty(data, 'byteLength', { value: BROWSER_PAGE_OPS_MAX_REQUEST_BYTES + 1 });
        await expect(validateBrowserPdfData(data)).rejects.toMatchObject({ code: 'browser-byte-limit' });
        // The Rust PDF engine reads the revision the result is for, by range.
        expect(pdfLoaderMock.loadBrowserPdfDocument).toHaveBeenCalledExactlyOnceWith(large);
        expect(destroy).toHaveBeenCalledTimes(1);
        expect(browserDocumentStoreMock.read).not.toHaveBeenCalled();
        expect(engineRun).not.toHaveBeenCalled();
    });

    it('refreshes a stale OPFS File once on NotReadableError during save validation and conformance analysis', async () => {
        await stubPageOpsWasmFetch();
        const plain = await createPdfConformanceFixture('plain');
        const staleBlob = new Blob([plain as BlobPart]);
        const freshBlob = new Blob([plain as BlobPart]);
        const instance = Symbol('rev-instance');
        browserDocumentStoreMock.readableRevision
            .mockResolvedValueOnce({ blob: staleBlob, token: 'revision-1', byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: freshBlob, token: 'revision-1', byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: staleBlob, token: 'revision-1', byteRevision: 1, instance })
            .mockResolvedValueOnce({ blob: freshBlob, token: 'revision-1', byteRevision: 1, instance });
        engineRun.mockImplementationOnce(async () => {
            throw new DOMException('OPFS file handle expired', 'NotReadableError');
        });
        engineRun.mockResolvedValueOnce({ report: { pageCount: 1, warnings: [] } });

        const { analyzeBrowserPdfConformance, validateBrowserPdfPath } = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', { purpose: 'save' })).resolves.toMatchObject({
            isValid: true,
            errors: [],
        });
        expect(engineRun).toHaveBeenCalledTimes(2);
        expect(engineRun.mock.calls[0]![1][0]).toBe(staleBlob);
        expect(engineRun.mock.calls[1]![1][0]).toBe(freshBlob);

        runPageOpsInProcess.mockRejectedValueOnce(new DOMException('OPFS file handle expired', 'NotReadableError'));
        await expect(analyzeBrowserPdfConformance('browser://documents/input')).resolves.toMatchObject({
            isSigned: false,
            isEncrypted: false,
        });
        expect(runPageOpsInProcess).toHaveBeenCalledTimes(2);
        expect(runPageOpsInProcess.mock.calls[0]![1].source).toBe(staleBlob);
        expect(runPageOpsInProcess.mock.calls[1]![1].source).toBe(freshBlob);
    });
});
