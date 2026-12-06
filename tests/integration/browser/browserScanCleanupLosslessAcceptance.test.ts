import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdir, mkdtemp, open, readFile, rm, writeFile} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {join, resolve} from 'node:path';
import {promisify} from 'node:util';
import {build} from 'esbuild';
import {PDFDict, PDFDocument, PDFHexString, PDFName, PDFString} from 'pdf-lib';
import type {Browser} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {decodeScanCleanupProvenanceStampHex} from '@evb/scan-cleanup/core/provenanceStamp';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import {SCAN_CLEANUP_LOAD_BUDGET, scanCleanupLosslessFixture} from '@tests/helpers/scanCleanupLosslessFixture';
import type {IBrowserPageOpsWorkerResultMap} from '@contracts/browserPageOpsWorker';
import {closeChromiumBrowser, connectOrLaunchChromium} from './browserIntegrationChromium';

const runTool = promisify(execFile);
const bundles = {
    'entry.js': 'tests/integration/browser/browserScanCleanupLosslessAcceptanceEntry.ts',
    'browserPageOps.worker.ts': 'tests/integration/browser/browserScanCleanupLosslessWorker.ts',
    'browserQpdfEngine.worker.ts': 'app/platform/browser-api/browserQpdfEngine.worker.ts',
    'browserScanCleanup.worker.ts': 'app/platform/browser-api/browserScanCleanup.worker.ts',
    'opfsStore.worker.ts': 'app/platform/browser/opfsStore.worker.ts',
};
const wasm = ['evb-pdf-page-ops', 'evb-scan-cleanup', 'evb-raster-io', 'evb-qpdf'] as const;
let browser: Browser;
let server: Server;
let temporaryDirectory: string;
let origin: string;

beforeAll(async () => {
    await mkdir('.devkit', {recursive: true});
    temporaryDirectory = await mkdtemp('.devkit/browser-scan-cleanup-lossless-');
    const files = new Map<string, {path: string; contentType: string}>();
    await Promise.all(
        Object.entries(bundles).map(async ([name, entry]) => {
            const outfile = join(temporaryDirectory, name);
            await build({
                bundle: true,
                entryPoints: [resolve(entry)],
                format: 'esm',
                outfile,
                platform: 'browser',
                tsconfig: resolve('tsconfig.json'),
            });
            files.set('/' + name, {path: outfile, contentType: 'text/javascript'});
        }),
    );
    for (const name of wasm) {
        files.set(browserWasmPath(`${name}.wasm`), {path: `public/wasm/${name}.wasm`, contentType: 'application/wasm'});
    }
    files.set(browserWasmPath('evb-qpdf.mjs'), {path: 'public/wasm/evb-qpdf.mjs', contentType: 'text/javascript'});
    await writeSparseFixture(join(temporaryDirectory, 'large-source.pdf'), {padding: SCAN_CLEANUP_LOAD_BUDGET});
    await writeSparseFixture(join(temporaryDirectory, 'oversized-stream.pdf'), {pageStream: 2 ** 31 + 1});
    server = createServer((request, response) => {
        const pathname = new URL(request.url ?? '/', 'http://localhost').pathname;
        if (pathname === '/') {
            response.writeHead(200, {'content-type': 'text/html'});
            response.end(
                '<!doctype html><title>Scan Cleanup Lossless acceptance</title><input id="fixture" type="file" hidden><script type="module" src="/entry.js"></script>',
            );
            return;
        }
        const pdfjsAsset = /^\/pdf\/[a-f0-9]{64}\/(\.pdfjs-version|pdf\.worker\.min\.mjs|standard_fonts\/[\w.-]+)$/u.test(pathname)
            ? {path: join('public', pathname), contentType: pathname.endsWith('.mjs') ? 'text/javascript' : 'application/octet-stream'}
            : undefined;
        const file = files.get(pathname) ?? pdfjsAsset;
        if (!file) {
            response.writeHead(404).end();
            return;
        }
        void readFile(file.path).then(
            (bytes) => response.writeHead(200, {'content-type': file.contentType}).end(bytes),
            (error: Error) => response.writeHead(500).end(error.message),
        );
    });
    await new Promise<void>((onListen, onError) => {
        server.once('error', onError);
        server.listen(0, '127.0.0.1', onListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('The Lossless Scan Cleanup harness did not bind a port');
    }
    origin = `http://127.0.0.1:${address.port}`;
    browser = await connectOrLaunchChromium();
});

afterAll(async () => {
    if (browser) {
        await closeChromiumBrowser(browser);
    }
    if (server) {
        await new Promise<void>((close) => server.close(() => close()));
    }
    if (temporaryDirectory) {
        await rm(temporaryDirectory, {recursive: true, force: true});
    }
});

interface IScenarioResult {
    start: string;
    baseEnd: string | null;
    tail: number[];
    size: number;
    sourceSize: number;
    targetSize: number;
    scratchDuring: number;
    scratchBytes: number | null;
    targetPrefix: number[] | null;
    prefixMatches: boolean;
    error?: {name: string; message: string; code?: string};
}
interface IEvidence {
    initialDocuments: string[];
    afterDocuments: string[];
    openEntries: number;
    keepsFiles: boolean;
    wholeReads: number[];
    wholeSourceReads: number;
    writerResults: IBrowserPageOpsWorkerResultMap['splitPagesFile'][];
    terminatedWriters: number;
    faultEvents: unknown[];
}

async function scenario(name: string) {
    const context = await browser.newContext();
    try {
        const page = await context.newPage();
        await page.goto(origin);
        await page.waitForFunction(() => typeof Reflect.get(globalThis, '__runScanCleanupLossless') === 'function');
        if (['split-large', 'overlay', 'noop', 'too-large'].includes(name)) {
            // The supervised Chromium runs on this host. Give Chromium the local path without uploading the sparse holes.
            const client = await context.newCDPSession(page);
            try {
                const {root} = await client.send('DOM.getDocument');
                const {nodeId} = await client.send('DOM.querySelector', {nodeId: root.nodeId, selector: '#fixture'});
                await client.send('DOM.setFileInputFiles', {
                    files: [resolve(temporaryDirectory, name === 'too-large' ? 'oversized-stream.pdf' : 'large-source.pdf')],
                    nodeId,
                });
            } finally {
                await client.detach();
            }
        }
        const {result, evidence} = await page.evaluate(async (input) => {
            const result = await (Reflect.get(globalThis, '__runScanCleanupLossless') as (name: string) => Promise<IScenarioResult>)(input);
            return {result, evidence: Reflect.get(globalThis, '__scanCleanupEvidence') as IEvidence};
        }, name);
        expect(evidence.wholeReads).toEqual([]);
        expect(evidence.wholeSourceReads).toBe(0);
        expect(evidence.faultEvents).not.toContainEqual({wholeWorkerRead: expect.any(Number)});
        expect(evidence.openEntries).toBe(0);
        expect(evidence.afterDocuments).toEqual(evidence.initialDocuments);
        return {result, evidence};
    } finally {
        await context.close();
    }
}

async function writeSparseFixture(file: string, options: Parameters<typeof scanCleanupLosslessFixture>[0]) {
    const {segments} = scanCleanupLosslessFixture(options);
    const handle = await open(file, 'w');
    try {
        for (const {at, bytes} of segments) {
            await handle.write(bytes, 0, bytes.length, at);
        }
    } finally {
        await handle.close();
    }
}

function fixtureBytes(options?: Parameters<typeof scanCleanupLosslessFixture>[0]) {
    return Buffer.concat(scanCleanupLosslessFixture(options).segments.map(({bytes}) => bytes));
}

async function shaOfWasm(name: string) {
    return createHash('sha256')
        .update(await readFile(`public/wasm/${name}.wasm`))
        .digest('hex');
}

async function checkQpdf(path: string) {
    const check = await runDesktopQpdfWasm(
        {command: 'check', inputPath: path},
        {
            allowedExitCodes: [0, 3],
            commandLabel: 'qpdf(browser-lossless-check)',
        },
    );
    expect(check.exitCode, check.stderr).toBe(0);
    expect(check.stdout).toContain('No syntax or stream encoding errors found');
    const pages = await runDesktopQpdfWasm(
        {command: 'page-count', inputPath: path},
        {
            allowedExitCodes: [0],
            commandLabel: 'qpdf(browser-lossless-npages)',
        },
    );
    expect(pages.stdout).toBe('1\n');
}

function provenance(pdf: PDFDocument) {
    const raw = pdf.context.lookup(pdf.context.trailerInfo.Info, PDFDict).get(PDFName.of('EVBScanCleanup'));
    if (!(raw instanceof PDFHexString || raw instanceof PDFString)) {
        throw new Error('Expected a Scan Cleanup provenance stamp in the PDF Info dictionary');
    }
    return decodeScanCleanupProvenanceStampHex(raw.decodeText());
}

describe('P3-07c Lossless Scan Cleanup in Chromium', () => {
    it.each([
        {name: 'split-small', keepsFiles: true},
        {name: 'memory', keepsFiles: false},
    ])('rewrites and stamps a small Lossless PDF (store: $name)', async ({name, keepsFiles}) => {
        const {result, evidence} = await scenario(name);
        expect(result.error).toBeUndefined();
        expect(evidence.keepsFiles).toBe(keepsFiles);
        expect(evidence.writerResults).toEqual([
            expect.objectContaining({status: 'written', appendedTo: 0, pageCount: 1, length: result.size}),
        ]);
        expect(result.scratchDuring).toBe(1);
        expect(result.scratchBytes).toBe(keepsFiles ? result.size : null);
        const bytes = Buffer.from(result.tail);
        const file = join(temporaryDirectory, `${name}.pdf`);
        await writeFile(file, bytes);
        await checkQpdf(file);
        const pdf = await PDFDocument.load(bytes);
        expect(pdf.getPages().map((page) => page.getSize())).toEqual([{width: 240, height: 160}]);
        expect(provenance(pdf)).toMatchObject({
            sourceSha256: createHash('sha256').update(fixtureBytes()).digest('hex'),
            effectiveOptions: {perSourcePage: [{sourcePage: 1, options: {qualityPath: 'lossless', preserveOriginalQuality: true}}]},
            buildIds: {
                assemblerBackend: 'browser-wasm-pdf-page-ops',
                transportMode: 'source-preserved',
                nativeBinarySha256s: {pdfPageOps: await shaOfWasm('evb-pdf-page-ops'), scanCleanup: await shaOfWasm('evb-scan-cleanup')},
            },
        });
    });

    it('joins a Lossless revision to a >512 MiB source and preserves its provenance', async () => {
        const {result, evidence} = await scenario('split-large');
        expect(result.error).toBeUndefined();
        expect(evidence.keepsFiles).toBe(true);
        expect(result.sourceSize).toBeGreaterThan(SCAN_CLEANUP_LOAD_BUDGET);
        expect(evidence.writerResults).toEqual([
            expect.objectContaining({status: 'written', appendedTo: result.sourceSize, pageCount: 1, length: result.size}),
        ]);
        expect(result.start).toMatch(/^%PDF-1\.7/u);
        expect(result.baseEnd).toMatch(/%%EOF\n$/u);
        expect(result.prefixMatches).toBe(true);
        expect(result.tail.length).toBeGreaterThan(0);
        expect(result.tail.length).toBeLessThan(16 * 1024);
        expect(result.size).toBe(result.sourceSize + result.tail.length);
        expect(result.scratchBytes).toBe(result.tail.length);

        const fixture = scanCleanupLosslessFixture({padding: SCAN_CLEANUP_LOAD_BUDGET});
        expect(fixture.size).toBe(result.sourceSize);
        const file = join(temporaryDirectory, 'incremental.pdf');
        const handle = await open(file, 'w');
        const sourceHash = createHash('sha256');
        let position = 0;
        const zeros = Buffer.alloc(1024 ** 2);
        try {
            for (const {at, bytes} of fixture.segments) {
                while (position < at) {
                    const length = Math.min(at - position, zeros.length);
                    sourceHash.update(zeros.subarray(0, length));
                    position += length;
                }
                sourceHash.update(bytes);
                await handle.write(bytes, 0, bytes.length, at);
                position += bytes.length;
            }
            const tail = Buffer.from(result.tail);
            await handle.write(tail, 0, tail.length, position);
        } finally {
            await handle.close();
        }
        await checkQpdf(file);
        const {stdout: json} = await runDesktopQpdfWasm(
            {command: 'inspect', inspect: {kind: 'json', key: 'qpdf', inputPath: file}},
            {allowedExitCodes: [0], commandLabel: 'qpdf(browser-lossless-json)'},
        );
        const stamp = JSON.parse(json).qpdf[1];
        const info = Object.values(stamp)
            .map((entry) => (entry as {value?: Record<string, string>}).value?.['/EVBScanCleanup'])
            .find((value) => value?.startsWith('u:'));
        expect(decodeScanCleanupProvenanceStampHex(info?.slice(2) ?? '')).toMatchObject({
            sourceSha256: sourceHash.digest('hex'),
            effectiveOptions: {perSourcePage: [{sourcePage: 1, options: {qualityPath: 'lossless', preserveOriginalQuality: true}}]},
            buildIds: {
                assemblerBackend: 'browser-wasm-pdf-page-ops',
                transportMode: 'source-preserved',
                nativeBinarySha256s: {pdfPageOps: await shaOfWasm('evb-pdf-page-ops'), scanCleanup: await shaOfWasm('evb-scan-cleanup')},
            },
        });
    });

    it.each(['overlay', 'noop'])('writes a valid small %s output while reading a >512 MiB text source', async (name) => {
        const {result, evidence} = await scenario(name);
        expect(result.error).toBeUndefined();
        expect(result.sourceSize).toBeGreaterThan(SCAN_CLEANUP_LOAD_BUDGET);
        expect(evidence.keepsFiles).toBe(true);
        expect(evidence.writerResults).toEqual([
            expect.objectContaining({status: 'written', appendedTo: result.targetSize, pageCount: 1, length: result.size}),
        ]);
        expect(result.size).toBe(result.targetSize + result.tail.length);
        expect(result.tail.length === 0).toBe(name === 'noop');
        expect(result.prefixMatches).toBe(true);
        expect(result.scratchBytes).toBe(result.tail.length);
        const base = Buffer.from(result.targetPrefix!);
        expect(base).toEqual(fixtureBytes({withText: false}));
        const output = Buffer.concat([base, Buffer.from(result.tail)]);
        expect((await PDFDocument.load(output)).getPageCount()).toBe(1);
        const file = join(temporaryDirectory, `${name}.pdf`);
        await writeFile(file, output);
        await checkQpdf(file);
        const {stdout} = await runTool(resolveExternalPdfOracle('pdftotext'), [file, '-']);
        expect(stdout.trim()).toBe(name === 'noop' ? '' : 'Range-backed text');
    });

    it('maps a quota fault at the real OPFS sink to QuotaExceededError and removes scratch', async () => {
        const {result, evidence} = await scenario('quota');
        expect(result.error).toMatchObject({name: 'QuotaExceededError'});
        expect(evidence.keepsFiles).toBe(true);
        expect(evidence.faultEvents).toContainEqual({attemptedWrite: expect.any(Number)});
        expect(evidence.writerResults).toEqual([{status: 'storage-full'}]);
    });

    it('terminates a canceled split worker while it owns an exclusive handle and removes scratch', async () => {
        const {result, evidence} = await scenario('cancel');
        expect(result.error).toMatchObject({name: 'AbortError', message: 'Canceled with the OPFS sink locked'});
        expect(evidence.keepsFiles).toBe(true);
        expect(evidence.faultEvents).toEqual([{locked: expect.stringMatching(/^r\d+\.pdf$/u)}]);
        expect(evidence.terminatedWriters).toBe(1);
        expect(evidence.writerResults).toEqual([]);
    });

    it('rejects a >2 GiB source page stream as too-large and removes scratch', async () => {
        const {result, evidence} = await scenario('too-large');
        expect(result.error).toMatchObject({name: 'PdfPageOpsCapabilityError', code: 'too-large'});
        expect(evidence.keepsFiles).toBe(true);
        expect(evidence.writerResults).toEqual([
            expect.objectContaining({status: 'failed', error: expect.objectContaining({code: 'too-large'})}),
        ]);
    });
});
