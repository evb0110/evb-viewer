import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import type * as TBrowserQpdfEngineClient from '@app/platform/browser-api/browserQpdfEngineClient';
import type * as TViMockOriginalModule from '@app/utils/yieldToBrowser';

import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {afterEach, beforeEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import {BROWSER_MAX_FULL_READ_BYTES} from '@app/platform/browser/browserDocumentConstants';
import {getPdfLosslessOptimizationSkipReason} from '@pdf-core/pdfConformanceHelpers';
import {createPdfConformanceFixture, type TPdfConformanceFixtureKind} from '@tests/helpers/createPdfConformanceFixture';

const browserDocumentStoreMock = vi.hoisted(() => ({
    stat: vi.fn(),
    requireEntry: vi.fn(async () => ({fileName: 'User $& file.pdf'})),
    read: vi.fn(),
    readRange: vi.fn(),
    readableBlob: vi.fn(),
    readableRevision: vi.fn(),
    getDocumentRevision: vi.fn(async () => ({token: 'revision-1'})),
    assertDocumentRevisionCurrent: vi.fn(async (_path: string, _token: string, _options?: unknown) => undefined),
}));
/** The store's pair of a Blob and its revision, from the two reads it pairs. */
const readableRevisionOfMocks = async (path: string) => ({
    blob: (await browserDocumentStoreMock.readableBlob(path)) as Blob,
    token: (await browserDocumentStoreMock.getDocumentRevision()).token,
});

vi.mock('@app/platform/browserDocumentStore', () => ({browserDocumentStore: browserDocumentStoreMock}));
vi.mock('@app/platform/browser-api/browserPdfjsDocumentInit', () => ({
    createPdfjsDocumentInit: vi.fn(),
    createPdfjsDocumentInitFromBrowserDocument: vi.fn(),
    getPdfjsLib: vi.fn(),
}));
const pdfjsMock = vi.hoisted(() => ({
    getDocument: vi.fn(),
    loadBrowserPdfjsDocument: vi.fn(),
}));
vi.mock('@app/platform/browser-api/loadBrowserPdfjsDocument', () => ({loadBrowserPdfjsDocument: pdfjsMock.loadBrowserPdfjsDocument}));
vi.mock('@app/utils/yieldToBrowser', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    yieldToBrowser: vi.fn(async () => {}),
}));
// The worker runs the same page-ops WASM; this runs it in the test process.
const runPageOpsInProcess = vi.hoisted(() =>
    vi.fn(async (type: 'conformance', payload: {source: Blob}) => {
        const {isBrowserPageOpsWasmFailure, tryRunBrowserPageOpsWithWasm} =
            await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        const result = await tryRunBrowserPageOpsWithWasm(type, payload);
        if (isBrowserPageOpsWasmFailure(result)) {
            throw new Error(result.error.message);
        }
        return result;
    }),
);
vi.mock('@app/platform/browser-api/browserPageOpsWorkerClient', () => ({runBrowserPageOpsWorkerRequest: runPageOpsInProcess}));

const qpdfRun = vi.hoisted(() => vi.fn());
vi.mock('@app/platform/browser-api/browserQpdfEngineClient', async (importOriginal) => ({
    ...(await importOriginal<typeof TBrowserQpdfEngineClient>()),
    runBrowserQpdfCommand: qpdfRun,
}));

const NativeWebAssembly = WebAssembly;

async function stubPageOpsWasmFetch() {
    const wasmBytes = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
    vi.stubGlobal('location', {href: 'https://viewer.test/workspace'});
    vi.stubGlobal('WebAssembly', NativeWebAssembly);
    vi.stubGlobal(
        'fetch',
        vi.fn(async () => new Response(Uint8Array.from(wasmBytes).buffer)),
    );
}

function storeDocument(bytes: Uint8Array) {
    browserDocumentStoreMock.stat.mockResolvedValue({size: bytes.byteLength});
    browserDocumentStoreMock.read.mockResolvedValue(bytes);
    browserDocumentStoreMock.readableBlob.mockResolvedValue(new Blob([bytes as BlobPart]));
    browserDocumentStoreMock.readRange.mockImplementation(async (_path: string, offset: number, length: number) =>
        bytes.slice(offset, offset + length),
    );
}

describe('browserPdfValidation', () => {
    beforeEach(() => {
        vi.resetModules();
        qpdfRun.mockReset();
        qpdfRun.mockImplementation(async (command) => ({
            exitCode: 0,
            stdout: command === 'page-count' ? '1' : '',
            stderr: '',
            output: null,
        }));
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
            kind: 'plain',
            expected: {
                isSigned: false,
                isTagged: false,
                hasAcroForm: false,
                canIncrementalSave: true,
                saveRestrictions: [],
            },
        },
        {
            kind: 'tagged',
            expected: {
                isTagged: true,
                canIncrementalSave: true,
                saveRestrictions: ['tagged_pdf_requires_structure_preservation'],
            },
        },
        {
            kind: 'acroform',
            expected: {
                hasAcroForm: true,
                hasXfa: false,
                canIncrementalSave: true,
                saveRestrictions: [],
            },
        },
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
        {
            kind: 'signed-object-stream',
            expected: {
                isSigned: true,
                hasAcroForm: true,
                canIncrementalSave: true,
                saveRestrictions: ['signed_original_requires_save_as'],
            },
        },
    ])('reports the structure of a $kind PDF', async ({kind, expected}) => {
        await stubPageOpsWasmFetch();
        storeDocument(await createPdfConformanceFixture(kind));

        const {analyzeBrowserPdfConformance} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).resolves.toMatchObject(expected);
    });

    it('reads an unsigned signature field as unsigned for Save and Optimize alike', async () => {
        await stubPageOpsWasmFetch();
        const bytes = await createPdfConformanceFixture('unsigned-signature-field');
        storeDocument(bytes);

        const {analyzeBrowserPdfConformance, analyzeBrowserPdfConformanceData} =
            await import('@app/platform/browser-api/browserPdfValidation');
        const unsigned = {
            isSigned: false,
            hasAcroForm: true,
            canIncrementalSave: true,
            saveRestrictions: [],
        };
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).resolves.toMatchObject(unsigned);
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf', {purpose: 'save-restrictions'})).resolves.toMatchObject(unsigned);
        expect(getPdfLosslessOptimizationSkipReason(await analyzeBrowserPdfConformanceData(bytes))).toBeNull();
    });

    it('rejects a document whose structure cannot be read instead of guessing its facts', async () => {
        await stubPageOpsWasmFetch();
        storeDocument(new TextEncoder().encode('%PDF-1.7\n/ByteRange [0 1 2 3]\nnot a PDF body\n%%EOF\n'));

        const {analyzeBrowserPdfConformance} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf', {purpose: 'save-restrictions'})).rejects.toThrow();
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).rejects.toThrow();
    });

    it('reads the structure of a compressed signature past the 16 MiB full-read budget', async () => {
        await stubPageOpsWasmFetch();
        const bytes = await createPdfConformanceFixture('signed-object-stream', {padding: new Uint8Array(BROWSER_MAX_FULL_READ_BYTES + 1)});
        expect(bytes.byteLength).toBeGreaterThan(BROWSER_MAX_FULL_READ_BYTES);
        storeDocument(bytes);

        const {analyzeBrowserPdfConformance} = await import('@app/platform/browser-api/browserPdfValidation');
        // No byte marker shows this signature: only its structure does.
        for (const purpose of [undefined, 'save-restrictions'] as const) {
            await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf', purpose ? {purpose} : {})).resolves.toMatchObject({
                isSigned: true,
                hasAcroForm: true,
                saveRestrictions: ['signed_original_requires_save_as'],
            });
        }
    });

    it('reads authoritative catalog XMP (plain, RDF attributes, Flate, alt prefix), rejects orphan/oversized XMP, and tolerates bad-acroform/unreachable-bad-object', async () => {
        await stubPageOpsWasmFetch();
        const {deflateSync} = await import('node:zlib');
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

        const {analyzeBrowserPdfConformance, analyzeBrowserPdfConformanceData} =
            await import('@app/platform/browser-api/browserPdfValidation');

        const cases: Array<[string, Uint8Array, Record<string, unknown>]> = [
            ['xmp-plain', buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', plainXmp)]]), {pdfaLevel: 'PDF/A-2B', isEncrypted: false}],
            [
                'xmp-rdf-attributes',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', attrXmp)]]),
                {pdfaLevel: 'PDF/A-2B', isEncrypted: false},
            ],
            [
                'xmp-flate',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('/Filter /FlateDecode', new Uint8Array(deflateSync(plainXmp)))]]),
                {pdfaLevel: 'PDF/A-2B', isEncrypted: false},
            ],
            [
                'xmp-alt-prefix',
                buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', altPrefixXmp)]]),
                {pdfaLevel: 'PDF/A-3U', isEncrypted: false},
            ],
            ['xmp-orphan', buildPdf([...base(''), [5, metaObj('', plainXmp)]]), {pdfaLevel: null, isEncrypted: false}],
            ['xmp-over-2mib', buildPdf([...base('/Metadata 5 0 R'), [5, metaObj('', overCapXmp)]]), {pdfaLevel: null, isEncrypted: false}],
            ['bad-acroform', buildPdf(base('/AcroForm 17')), {hasAcroForm: false, isEncrypted: false, pdfaLevel: null}],
            [
                'unreachable-bad-object',
                buildPdf([...base(''), [5, new TextEncoder().encode('<< /Broken')]]),
                {isSigned: false, isEncrypted: false, pdfaLevel: null},
            ],
            [
                'encrypt-comment',
                buildPdf([
                    ...base('').slice(0, 3),
                    [4, new TextEncoder().encode('<< /Length 36 >>\nstream\n% /Encrypt\n0 0 0 rg 10 10 30 40 re f\nendstream')],
                ]),
                {isEncrypted: false, canIncrementalSave: true, pdfaLevel: null},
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

    it('refuses a profile for a document that changed while it was read', async () => {
        await stubPageOpsWasmFetch();
        storeDocument(await createPdfConformanceFixture('plain'));
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockRejectedValueOnce(new Error('The document changed'));

        const {analyzeBrowserPdfConformance} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(analyzeBrowserPdfConformance('/tmp/browser.pdf')).rejects.toThrow('The document changed');
    });

    it.each([0, 3])('accepts full checks with exit %s and preserves caller bytes and display names', async (exitCode) => {
        const data = Uint8Array.of(1, 2, 3);
        qpdfRun.mockImplementation(async (_command, input) => {
            structuredClone(input, {transfer: [input.buffer]});
            return {
                exitCode,
                stdout: 'checking /work/input.pdf\ninformation',
                stderr: 'warning /work/output.pdf',
                output: null,
            };
        });
        const {validateBrowserPdfData} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfData(data, {fileName: 'My $& file.pdf'})).resolves.toEqual({
            isValid: true,
            tool: 'qpdf',
            errors: [],
            warnings: ['information', 'warning My $& file.pdf'],
        });
        expect(data).toEqual(Uint8Array.of(1, 2, 3));
    });

    it('refuses a 0-page PDF with a typed no-pages open refusal and distinct save error', async () => {
        storeDocument(Uint8Array.of(1));
        qpdfRun.mockResolvedValue({
            exitCode: 0,
            stdout: '0\n',
            stderr: '',
            output: null,
        });
        const {validateBrowserPdfPath} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', {purpose: 'opening'})).rejects.toMatchObject({
            code: 'no-pages',
        });
        await expect(validateBrowserPdfPath('browser://documents/input', {purpose: 'save'})).resolves.toMatchObject({
            isValid: false,
            errors: ['PDF has no pages'],
            warnings: [],
        });
    });

    it.each(['-1', '1.2', '9007199254740992', '1\nwarning'])('refuses invalid page counts: %s', async (stdout) => {
        storeDocument(Uint8Array.of(1));
        qpdfRun.mockResolvedValue({
            exitCode: 3,
            stdout,
            stderr: 'warning',
            output: null,
        });
        const {validateBrowserPdfPath} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', {purpose: 'opening'})).resolves.toMatchObject({
            isValid: false,
            errors: ['PDF structural validation returned an invalid page count'],
            warnings: [],
        });
    });

    it.each(['opening', 'save'] as const)('uses the page tree for %s with stderr-only warnings', async (purpose) => {
        storeDocument(Uint8Array.of(1));
        qpdfRun.mockResolvedValue({
            exitCode: 3,
            stdout: '2',
            stderr: 'warning /work/input.pdf',
            output: null,
        });
        const {validateBrowserPdfPath} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/input', {purpose})).resolves.toMatchObject({
            isValid: true,
            warnings: ['warning User $& file.pdf'],
        });
        // The engine's worker reads the document's own file by range; the window never reads it whole.
        expect(qpdfRun).toHaveBeenCalledWith('page-count', expect.any(Blob), {timeoutMs: 10_000});
        expect(new Uint8Array(await (qpdfRun.mock.calls[0]![1] as Blob).arrayBuffer())).toEqual(Uint8Array.of(1));
        expect(browserDocumentStoreMock.read).not.toHaveBeenCalled();
    });

    it.each([2, 9])('refuses qpdf exit %s without a structural fallback', async (exitCode) => {
        qpdfRun.mockResolvedValue({
            exitCode,
            stdout: 'useful stdout',
            stderr: '  ',
            output: null,
        });
        const {validateBrowserPdfData} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfData(Uint8Array.of(1))).resolves.toMatchObject({
            isValid: false,
            errors: [`qpdf(validate-pdf) failed with exit code ${exitCode}. No process output was captured.`],
            warnings: [],
        });
        expect(runPageOpsInProcess).not.toHaveBeenCalled();
    });

    it('uses actual structure only after a full-check timeout', async () => {
        await stubPageOpsWasmFetch();
        const {BrowserQpdfEngineTimeoutError} = await import('@app/platform/browser-api/browserQpdfEngineClient');
        const {validateBrowserPdfData} = await import('@app/platform/browser-api/browserPdfValidation');
        qpdfRun.mockRejectedValue(new BrowserQpdfEngineTimeoutError(30_000));
        await expect(validateBrowserPdfData(await createPdfConformanceFixture('plain'))).resolves.toMatchObject({
            isValid: true,
            warnings: ['qpdf validation timed out after 30000ms; fallback PDF structure validation succeeded.'],
        });
        await expect(validateBrowserPdfData(Uint8Array.of(1, 2, 3))).resolves.toMatchObject({
            isValid: false,
            warnings: [],
        });
    });

    it('reports no result for a stored revision that changed while its full check timed out', async () => {
        await stubPageOpsWasmFetch();
        const {BrowserQpdfEngineTimeoutError} = await import('@app/platform/browser-api/browserQpdfEngineClient');
        const {validateBrowserPdfPath} = await import('@app/platform/browser-api/browserPdfValidation');
        // Revision 1 is damaged; revision 2, saved while qpdf ran on revision 1, is sound.
        storeDocument(Uint8Array.of(1, 2, 3));
        const stale = Object.assign(new Error('The document changed'), {code: 'stale-revision'});
        const current = browserDocumentStoreMock.assertDocumentRevisionCurrent.getMockImplementation()!;
        onTestFinished(() => void browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(current));
        qpdfRun.mockImplementationOnce(async () => {
            storeDocument(await createPdfConformanceFixture('plain'));
            browserDocumentStoreMock.assertDocumentRevisionCurrent.mockRejectedValue(stale);
            throw new BrowserQpdfEngineTimeoutError(30_000);
        });
        await expect(validateBrowserPdfPath('browser://documents/input')).rejects.toBe(stale);
        expect(browserDocumentStoreMock.readableBlob).toHaveBeenCalledOnce();
        expect(new Uint8Array(await runPageOpsInProcess.mock.calls[0]![1].source.arrayBuffer())).toEqual(Uint8Array.of(1, 2, 3));
    });

    it('reports no result for an edit validated while the document was undone to the revision before it', async () => {
        await stubPageOpsWasmFetch();
        const {validateBrowserPdfPath} = await import('@app/platform/browser-api/browserPdfValidation');
        // Revision A is damaged; B, an edit of it, is sound. The edit lands before validation reads the document,
        // and is undone while qpdf checks it.
        const revisions = {A: Uint8Array.of(1, 2, 3), B: await createPdfConformanceFixture('plain')};
        let current: keyof typeof revisions = 'A';
        const stale = Object.assign(new Error('The document changed'), {code: 'stale-revision'});
        storeDocument(revisions.A);
        browserDocumentStoreMock.getDocumentRevision.mockImplementation(async () => ({token: current}));
        browserDocumentStoreMock.readableBlob.mockImplementation(async () => {
            current = 'B';
            return new Blob([revisions[current] as BlobPart]);
        });
        browserDocumentStoreMock.readableRevision.mockImplementation(async () => {
            current = 'B';
            return {blob: new Blob([revisions[current] as BlobPart]), token: current};
        });
        browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(async (_path, token) => {
            if (token !== current) {
                throw stale;
            }
        });
        onTestFinished(() => {
            browserDocumentStoreMock.getDocumentRevision.mockImplementation(async () => ({token: 'revision-1'}));
            browserDocumentStoreMock.assertDocumentRevisionCurrent.mockImplementation(async () => undefined);
        });
        qpdfRun.mockImplementationOnce(async (_command: string, input: Blob) => {
            const sound = new Uint8Array(await input.arrayBuffer()).byteLength === revisions.B.byteLength;
            current = 'A';
            return {exitCode: sound ? 0 : 2, stdout: '', stderr: sound ? '' : 'damaged', output: null};
        });

        // B's result is not A's: A is current again, and its check has not run.
        await expect(validateBrowserPdfPath('browser://documents/input')).rejects.toBe(stale);
        expect(qpdfRun).toHaveBeenCalledOnce();
    });

    it('does not fall back on a page-count timeout or a worker reset', async () => {
        storeDocument(Uint8Array.of(1));
        const {BrowserQpdfEngineTimeoutError} = await import('@app/platform/browser-api/browserQpdfEngineClient');
        const {validateBrowserPdfPath, validateBrowserPdfData} = await import('@app/platform/browser-api/browserPdfValidation');
        qpdfRun.mockRejectedValueOnce(new BrowserQpdfEngineTimeoutError(10_000));
        await expect(validateBrowserPdfPath('browser://documents/input', {purpose: 'save'})).resolves.toMatchObject({isValid: false});
        qpdfRun.mockRejectedValueOnce(new DOMException('reset', 'AbortError'));
        await expect(validateBrowserPdfData(Uint8Array.of(1))).rejects.toMatchObject({name: 'AbortError'});
        expect(runPageOpsInProcess).not.toHaveBeenCalled();
    });

    it('keeps the above-cap range route with an explicit diagnostic and refuses data before copying', async () => {
        const {BROWSER_QPDF_MAX_INPUT_BYTES} = await import('@contracts/browserQpdfEngine');
        const large = Object.defineProperty(new Blob(), 'size', {value: BROWSER_QPDF_MAX_INPUT_BYTES + 1});
        browserDocumentStoreMock.readableBlob.mockResolvedValue(large);
        const destroy = vi.fn(async () => {});
        pdfjsMock.loadBrowserPdfjsDocument.mockResolvedValue({loadingTask: {destroy}});
        const {validateBrowserPdfPath, validateBrowserPdfData} = await import('@app/platform/browser-api/browserPdfValidation');
        await expect(validateBrowserPdfPath('browser://documents/large')).resolves.toMatchObject({
            isValid: true,
            tool: 'browser',
            warnings: [expect.stringContaining(`${Math.round(BROWSER_QPDF_MAX_INPUT_BYTES / (1024 * 1024))} MiB`)],
        });
        // No oversized allocation is needed to prove admission happens before slice/transfer.
        const data = Uint8Array.of(1);
        Object.defineProperty(data, 'byteLength', {value: BROWSER_QPDF_MAX_INPUT_BYTES + 1});
        await expect(validateBrowserPdfData(data)).rejects.toMatchObject({code: 'browser-byte-limit'});
        // PDF.js reads the revision the result is for, by range.
        expect(pdfjsMock.loadBrowserPdfjsDocument).toHaveBeenCalledExactlyOnceWith(large);
        expect(browserDocumentStoreMock.read).not.toHaveBeenCalled();
        expect(qpdfRun).not.toHaveBeenCalled();
    });
});

/** A Blob whose slices a test can read synchronously, as `FileReaderSync` reads a Blob in a worker; Node has no such reader. */
class SyncReadableBlob extends Blob {
    public constructor(public readonly content: Uint8Array) {
        super([content as BlobPart]);
    }

    public override slice(start = 0, end = this.size) {
        return new SyncReadableBlob(this.content.subarray(start, end));
    }
}

// The pinned qpdf engine in its worker: a Blob input is mounted read-only and read by range, and answers exactly as
// the same bytes in the engine's memory file system do.
describe('browser qpdf engine worker', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
        vi.doUnmock(`https://viewer.test${browserWasmPath('evb-qpdf.mjs')}`);
    });

    async function startEngine() {
        vi.resetModules();
        const moduleUrl = pathToFileURL(join(process.cwd(), 'public/wasm/evb-qpdf.mjs')).href;
        vi.doMock(`https://viewer.test${browserWasmPath('evb-qpdf.mjs')}`, () => import(/* @vite-ignore */ moduleUrl));
        let listener: ((event: MessageEvent<unknown>) => Promise<void>) | undefined;
        const posted: unknown[] = [];
        vi.stubGlobal('self', {
            location: {href: 'https://viewer.test/workspace'},
            addEventListener: (_type: string, handler: typeof listener) => {
                listener = handler;
            },
            postMessage: (message: unknown) => posted.push(message),
        });
        const qpdfWasm = await readFile(join(process.cwd(), 'public/wasm/evb-qpdf.wasm'));
        const pageOpsWasm = await readFile(join(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'));
        const fetchedUrls: string[] = [];
        vi.stubGlobal('fetch', async (input: string | URL | Request) => {
            const url = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
            fetchedUrls.push(url);
            const bytes = url.includes('evb-pdf-page-ops.wasm') ? pageOpsWasm : qpdfWasm;
            return new Response(Uint8Array.from(bytes), {headers: {'content-type': 'application/wasm'}});
        });
        const reads: number[] = [];
        vi.stubGlobal(
            'FileReaderSync',
            class {
                public readAsArrayBuffer(blob: Blob) {
                    if (!(blob instanceof SyncReadableBlob)) {
                        throw new TypeError('The engine read a Blob it was not given');
                    }
                    reads.push(blob.size);
                    return blob.content.slice().buffer;
                }
            },
        );
        await import('@app/platform/browser-api/browserQpdfEngine.worker');
        const qpdfListener = listener!;
        listener = undefined;
        await import('@app/platform/browser-api/browserPageOps.worker');
        const pageOpsListener = listener!;
        let nextId = 1;
        const run = async (command: string, input: Uint8Array | Blob, extra: Record<string, unknown> = {}) => {
            await qpdfListener({data: {id: nextId++, type: 'run', payload: {command, input, ...extra}}} as MessageEvent<unknown>);
            return posted.at(-1) as {ok: boolean; data: {exitCode: number; stdout: string; stderr: string; output: Uint8Array | null}};
        };
        const judgeAdmission = async (source: Blob) => {
            await pageOpsListener({data: {id: nextId++, type: 'appendAdmission', payload: {source}}} as MessageEvent<unknown>);
            return posted.at(-1) as {ok: boolean; data: {verdict: string}};
        };
        const inspectForOptimize = async (source: Blob) => {
            await pageOpsListener({data: {id: nextId++, type: 'inspectPdfOptimize', payload: {source}}} as MessageEvent<unknown>);
            return posted.at(-1) as {ok: boolean; data: Record<string, unknown>};
        };
        return {
            run,
            judgeAdmission,
            inspectForOptimize,
            reads,
            fetchedUrls,
        };
    }

    it('checks and rewrites a mounted Blob read by bounded ranges, with the result its bytes give', async () => {
        const pdf = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const {run, reads} = await startEngine();

        const checkedBytes = await run('check', pdf.slice());
        const checkedBlob = await run('check', new SyncReadableBlob(pdf));
        expect(checkedBytes.ok && checkedBlob.ok).toBe(true);
        expect(checkedBlob.data).toEqual(checkedBytes.data);
        expect(checkedBlob.data.exitCode).toBe(0);

        reads.length = 0;
        const rewrittenBlob = await run('rewrite', new SyncReadableBlob(pdf));
        const rewrittenBytes = await run('rewrite', pdf.slice());
        expect(rewrittenBlob.data.exitCode).toBe(0);
        // qpdf seeds /ID with the wall-clock second, which can tick between the two rewrites.
        const normalizeTrailerId = (output: Uint8Array | null) => {
            expect(output).toBeInstanceOf(Uint8Array);
            const latin1 = Buffer.from(output!).toString('latin1');
            const idPattern = /\/ID\s*\[\s*<[0-9a-fA-F]{32}>\s*<[0-9a-fA-F]{32}>\s*\]/gu;
            expect(latin1).toMatch(idPattern);
            return new Uint8Array(
                Buffer.from(
                    latin1.replace(idPattern, '/ID [<00000000000000000000000000000000> <00000000000000000000000000000000>]'),
                    'latin1',
                ),
            );
        };
        expect(normalizeTrailerId(rewrittenBlob.data.output)).toEqual(normalizeTrailerId(rewrittenBytes.data.output));
        // The input was read in blocks, never whole, and about twice at most for a rewrite.
        expect(Math.max(...reads)).toBeLessThanOrEqual(256 * 1024);
        expect(reads.length).toBeGreaterThan(0);
        expect(Math.max(...reads)).toBeLessThan(pdf.byteLength);
        expect(reads.reduce((total, size) => total + size, 0)).toBeLessThanOrEqual(3 * pdf.byteLength);
    });

    it("fails a damaged Blob as qpdf's own exit and runs the next command on a fresh mount", async () => {
        const pdf = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const {run} = await startEngine();

        const damaged = await run('check', new SyncReadableBlob(new TextEncoder().encode('not a PDF at all')));
        expect(damaged.ok).toBe(true);
        expect(damaged.data.exitCode).toBe(2);
        expect(damaged.data.stderr).toContain('/work/input.pdf');
        expect((await run('page-count', new SyncReadableBlob(pdf))).data).toMatchObject({
            exitCode: 0,
            stdout: expect.stringMatching(/^\d+\n?$/u),
        });
    });

    it('judges append admission in browserPageOps.worker by bounded ranges without loading qpdf or calling Blob.arrayBuffer()', async () => {
        const pdf = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const {run, judgeAdmission, reads, fetchedUrls} = await startEngine();

        const blob = new SyncReadableBlob(pdf);
        const arrayBufferSpy = vi.spyOn(blob, 'arrayBuffer').mockImplementation(() => {
            throw new Error('appendAdmission must not copy a Blob whole via arrayBuffer()');
        });
        const admittedBlob = await judgeAdmission(blob);
        expect(arrayBufferSpy).not.toHaveBeenCalled();
        expect(admittedBlob.ok).toBe(true);
        expect(admittedBlob.data).toEqual({verdict: 'appendable', reason: null});
        expect(fetchedUrls.some((url) => url.includes('evb-qpdf.wasm'))).toBe(false);
        expect(reads.length).toBeGreaterThan(0);
        expect(Math.max(...reads)).toBeLessThanOrEqual(64 * 1024);
        expect(reads.reduce((total, size) => total + size, 0)).toBeLessThanOrEqual(pdf.byteLength);

        const latin1 = Buffer.from(pdf).toString('latin1');
        const damaged = new Uint8Array(Buffer.from(`${latin1.slice(0, latin1.lastIndexOf('startxref'))}startxref\n9\n%%EOF\n`, 'latin1'));
        reads.length = 0;
        const damagedBlob = new SyncReadableBlob(damaged);
        vi.spyOn(damagedBlob, 'arrayBuffer').mockImplementation(() => {
            throw new Error('appendAdmission must not copy a damaged Blob whole via arrayBuffer()');
        });
        expect((await judgeAdmission(damagedBlob)).data).toEqual({
            verdict: 'repairable',
            repairKind: 'xref',
            reason: expect.any(String),
        });
        // qpdf derives a repaired file's identifier from the clock; both repairs read one instant.
        vi.useFakeTimers({
            toFake: ['Date'],
            now: 1_800_000_000_000,
        });
        let repairedBytes;
        let repairedBlob;
        try {
            repairedBytes = await run('rewrite', damaged.slice());
            repairedBlob = await run('rewrite', damagedBlob);
        } finally {
            vi.useRealTimers();
        }
        expect(repairedBytes.ok && repairedBlob.ok).toBe(true);
        // qpdf exits 3 (succeeded with warnings) when repairing a damaged xref table.
        expect(repairedBlob.data.exitCode).toBe(3);
        expect(repairedBlob.data.output).toEqual(repairedBytes.data.output);

        // conformance-repair passes --warning-exit-0 --preserve-unreferenced --stream-data=preserve.
        const conformanceRepaired = await run('conformance-repair', damagedBlob);
        expect(conformanceRepaired.ok).toBe(true);
        expect(conformanceRepaired.data.exitCode).toBe(0);
        expect(conformanceRepaired.data.output).toBeInstanceOf(Uint8Array);
        expect(conformanceRepaired.data.output!.byteLength).toBeGreaterThan(0);
    });
    it("runs Optimize's qpdf rewrite from its two flags and refuses a request without them", async () => {
        const pdf = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const {run} = await startEngine();

        const compacted = await run('optimize-rewrite', new SyncReadableBlob(pdf), {optimize: {compressStreams: true, linearize: false}});
        expect(compacted.ok).toBe(true);
        expect(compacted.data.exitCode).toBe(0);
        const compactedText = Buffer.from(compacted.data.output!).toString('latin1');
        expect(compactedText).toContain('/ObjStm');
        expect(compactedText).not.toContain('/Linearized');

        const linearized = await run('optimize-rewrite', pdf.slice(), {optimize: {compressStreams: true, linearize: true}});
        expect(linearized.data.exitCode).toBe(0);
        expect(Buffer.from(linearized.data.output!).toString('latin1')).toContain('/Linearized');

        const refused = await run('optimize-rewrite', pdf.slice());
        expect(refused).toMatchObject({ok: false, error: 'Invalid browser qpdf engine request'});
        const smuggled = await run('optimize-rewrite', pdf.slice(), {
            optimize: {compressStreams: true, linearize: false, argv: ['--decrypt']},
        });
        expect(smuggled).toMatchObject({ok: false, error: 'Invalid browser qpdf engine request'});
    });

    it('inspects a PDF for Optimize in browserPageOps.worker by bounded ranges without copying it whole', async () => {
        const pdf = new Uint8Array(await readFile(join(process.cwd(), 'tests/fixtures/optimize-typeset-photo.pdf')));
        const {inspectForOptimize, reads} = await startEngine();
        const blob = new SyncReadableBlob(pdf);
        const arrayBufferSpy = vi.spyOn(blob, 'arrayBuffer').mockImplementation(() => {
            throw new Error('inspectPdfOptimize must not copy a Blob whole via arrayBuffer()');
        });
        reads.length = 0;

        const inspected = await inspectForOptimize(blob);

        expect(arrayBufferSpy).not.toHaveBeenCalled();
        expect(inspected.ok).toBe(true);
        expect(inspected.data).toMatchObject({
            format: 'evb-pdf-inspect-optimize',
            pageCount: 1,
            isPartial: false,
            imageSummary: expect.objectContaining({imageCount: expect.any(Number)}),
        });
        expect(reads.length).toBeGreaterThan(0);
        expect(Math.max(...reads)).toBeLessThan(pdf.byteLength);
    });
});
