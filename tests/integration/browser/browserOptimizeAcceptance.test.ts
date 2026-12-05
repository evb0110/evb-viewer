import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {execFile} from 'node:child_process';
import {mkdir, mkdtemp, readFile, rm, stat} from 'node:fs/promises';
import {createServer, type Server} from 'node:http';
import {join, resolve} from 'node:path';
import {promisify} from 'node:util';
import {build} from 'esbuild';
import {chromium, type BrowserContext, type Page} from 'playwright';
import {afterAll, beforeAll, describe, expect, it} from 'vitest';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {resolveExternalPdfOracle} from '@tests/helpers/externalPdfOracle';
import type {IOptimizeFixtureLayout} from './browserOptimizeAcceptanceEntry';

const run = promisify(execFile);
const MIB = 1024 * 1024;
const TWO_GIB = 2 ** 31;

let server: Server;
let origin = '';
let temporaryDirectory = '';

// The page loads the entry as a module; the workers it starts resolve beside it, as in the app.
const SERVED = {
    '/entry.js': 'entry.js',
    '/browserPageOps.worker.ts': 'page-ops-worker.js',
    '/browserQpdfEngine.worker.ts': 'qpdf-worker.js',
    '/opfsStore.worker.ts': 'opfs-store-worker.js',
} as const;

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), {recursive: true});
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-optimize-'));
    const bundle = (entry: string, outfile: string) =>
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), entry)],
            format: 'esm',
            outfile: join(temporaryDirectory, outfile),
            platform: 'browser',
            sourcemap: false,
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        });
    await Promise.all([
        bundle('tests/integration/browser/browserOptimizeAcceptanceEntry.ts', SERVED['/entry.js']),
        bundle('app/platform/browser-api/browserPageOps.worker.ts', SERVED['/browserPageOps.worker.ts']),
        bundle('app/platform/browser-api/browserQpdfEngine.worker.ts', SERVED['/browserQpdfEngine.worker.ts']),
        bundle('app/platform/browser/opfsStore.worker.ts', SERVED['/opfsStore.worker.ts']),
    ]);
    const files: Record<string, {path: string; type: string}> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, {path: join(temporaryDirectory, name), type: 'text/javascript'}]),
        ),
        [browserWasmPath('evb-pdf-page-ops.wasm')]: {
            path: resolve(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm'),
            type: 'application/wasm',
        },
        [browserWasmPath('evb-qpdf.wasm')]: {path: resolve(process.cwd(), 'public/wasm/evb-qpdf.wasm'), type: 'application/wasm'},
        [browserWasmPath('evb-qpdf.mjs')]: {path: resolve(process.cwd(), 'public/wasm/evb-qpdf.mjs'), type: 'text/javascript'},
    };
    server = createServer((request, response) => {
        const file = files[(request.url ?? '').split('?')[0]!];
        if (!file) {
            response.writeHead(200, {'content-type': 'text/html'});
            response.end('<!doctype html><title>Browser Optimize acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        void readFile(file.path).then((body) => {
            response.writeHead(200, {'content-type': file.type});
            response.end(body);
        });
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser Optimize acceptance harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${address.port}`;
});

afterAll(async () => {
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, {force: true, recursive: true});
});

type TScenario = Record<string, (...args: unknown[]) => Promise<unknown>>;

interface IPrepared {
    result?: {outcome: string; candidateId?: string; originalBytes: number | null; optimizedBytes: number | null};
    error?: {name: string; message: string; code: unknown};
    phases: string[];
    phaseTimes?: string[];
    ms: number;
    wholeReads: unknown[];
}

/** Peak resident memory of the profile's Chromium processes and their children, sampled from `ps` while `task` runs. */
async function sampleChromiumRss<T>(profile: string, task: () => Promise<T>) {
    const peak = {totalBytes: 0, largestProcessBytes: 0};
    let sampling = true;
    const sample = async () => {
        while (sampling) {
            const {stdout} = await run('ps', ['-axo', 'pid=,ppid=,rss=,command='], {maxBuffer: 64 * MIB}).catch(() => ({stdout: ''}));
            const processes = stdout.split('\n').flatMap((line) => {
                const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/u.exec(line);
                return match ? [{pid: Number(match[1]), ppid: Number(match[2]), bytes: Number(match[3]) * 1024, command: match[4]!}] : [];
            });
            const tree = new Set(processes.filter((entry) => entry.command.includes(profile)).map((entry) => entry.pid));
            for (let grown = true; grown;) {
                grown = false;
                for (const entry of processes) {
                    if (!tree.has(entry.pid) && tree.has(entry.ppid)) {
                        tree.add(entry.pid);
                        grown = true;
                    }
                }
            }
            let total = 0;
            for (const entry of processes) {
                if (tree.has(entry.pid)) {
                    total += entry.bytes;
                    peak.largestProcessBytes = Math.max(peak.largestProcessBytes, entry.bytes);
                }
            }
            peak.totalBytes = Math.max(peak.totalBytes, total);
            await new Promise((resolveWait) => setTimeout(resolveWait, 250));
        }
    };
    const sampler = sample();
    try {
        return {result: await task(), peak};
    } finally {
        sampling = false;
        await sampler;
    }
}

async function withHarness(task: (harness: {page: Page; context: BrowserContext; profile: string}) => Promise<void>) {
    // A profile on disk: an off-the-record context keeps its origin private file system in memory.
    const profile = await mkdtemp(join(temporaryDirectory, 'profile-'));
    const context = await chromium.launchPersistentContext(profile, {headless: true, acceptDownloads: true});
    try {
        const page = await context.newPage();
        await page.goto(origin);
        await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbOptimize')));
        await task({page, context, profile});
    } finally {
        await context.close();
        await rm(profile, {force: true, recursive: true});
    }
}

function call(page: Page, name: string, ...args: unknown[]) {
    return page.evaluate(
        ([scenario, values]) => {
            const scenarios = Reflect.get(globalThis, '__evbOptimize') as TScenario;
            return scenarios[scenario as string]!(...(values as unknown[]));
        },
        [name, args] as const,
    );
}

/** The store's document directories once they settle: a stopped worker releases a file's handle a little later. */
async function settledStoreDocuments(page: Page, expected: string[]) {
    const deadline = Date.now() + 15_000;
    let documents = (await call(page, 'storeDocuments')) as string[];
    while (JSON.stringify(documents) !== JSON.stringify(expected) && Date.now() < deadline) {
        await new Promise((resolveWait) => setTimeout(resolveWait, 250));
        documents = (await call(page, 'storeDocuments')) as string[];
    }
    return documents;
}

const AGGREGATE: IOptimizeFixtureLayout = {gapBytes: 300 * MIB, contentBytes: 0, jpxStreams: 9, jpxStreamBytes: 240 * MIB};

describe('browser Optimize PDF over store files in Chromium', () => {
    it('optimizes and saves a copy of a document past 2 GiB whose candidate is past 2 GiB, never reading either whole', async () => {
        await withHarness(async ({page, profile}) => {
            const size = (await call(page, 'createFixture', 'aggregate.pdf', AGGREGATE)) as number;
            expect(size).toBeGreaterThan(TWO_GIB);
            const ref = (await call(page, 'open', 'aggregate.pdf')) as string;
            const baseline = (await call(page, 'storeDocuments')) as string[];

            const {result: prepared, peak} = await sampleChromiumRss(
                profile,
                () => call(page, 'prepare', ref, 'lossless') as Promise<IPrepared>,
            );
            expect(prepared.error).toBeUndefined();
            expect(prepared.result).toMatchObject({outcome: 'ready', originalBytes: size});
            const optimizedBytes = prepared.result!.optimizedBytes!;
            // The gap is gone and the JPX streams are copied as they are: a candidate past 2 GiB.
            expect(optimizedBytes).toBeGreaterThan(TWO_GIB);
            expect(optimizedBytes).toBeLessThan(size);
            expect(prepared.phases).toEqual(expect.arrayContaining(['optimizing', 'validating', 'complete']));
            expect(prepared.wholeReads).toEqual([]);
            // Only the candidate is left in the store.
            const afterPrepare = (await call(page, 'storeDocuments')) as string[];
            expect(afterPrepare.filter((name) => !baseline.includes(name))).toHaveLength(1);
            expect(baseline.every((name) => afterPrepare.includes(name))).toBe(true);

            const {result: saved, peak: savePeak} = await sampleChromiumRss(
                profile,
                () => call(page, 'save', ref, prepared.result!.candidateId, 'aggregate-optimized.pdf') as Promise<Record<string, unknown>>,
            );
            // Peak resident memory is recorded, not bounded: the engines' range reads go through `FileReaderSync`, whose
            // buffers Chromium frees on its own schedule while one synchronous engine call runs.
            console.info(
                '[optimize-acceptance] aggregate',
                JSON.stringify({
                    size,
                    optimizedBytes,
                    prepareMs: prepared.ms,
                    phases: prepared.phaseTimes,
                    saveMs: saved.ms,
                    peak,
                    savePeak,
                }),
            );
            expect(saved.error).toBeUndefined();
            expect(saved).toMatchObject({result: {outcome: 'saved'}, size: optimizedBytes, wholeReads: []});

            // Desktop qpdf and Poppler read the saved copy outside the browser.
            const downloading = page.waitForEvent('download', {timeout: 120_000});
            await call(page, 'download', 'aggregate-optimized.pdf');
            const target = join(temporaryDirectory, 'aggregate-optimized.pdf');
            await (await downloading).saveAs(target);
            try {
                expect((await stat(target)).size).toBe(optimizedBytes);
                const check = await runDesktopQpdfWasm(
                    {command: 'check', inputPath: target},
                    {
                        allowedExitCodes: [0, 3],
                        commandLabel: 'qpdf(browser-optimize-acceptance-check)',
                    },
                );
                expect(check.exitCode, check.stderr).toBe(0);
                expect(check.stdout).toContain('No syntax or stream encoding errors found');
                const {stdout: info} = await run(resolveExternalPdfOracle('pdfinfo'), [target]);
                expect(info).toMatch(/^Pages:\s+1$/mu);
                expect(info).toMatch(new RegExp(`^File size:\\s+${optimizedBytes} bytes$`, 'mu'));
            } finally {
                await rm(target, {force: true});
            }
        });
        // Four full range reads of 2.1 GiB (rewrite, check, hash, publication hash) take about 30 s here.
    }, 180_000);

    it('fails a single stream past 2 GiB closed with too-large and leaves no document behind', async () => {
        await withHarness(async ({page}) => {
            const size = (await call(page, 'createFixture', 'single-stream.pdf', {
                gapBytes: 0,
                contentBytes: 2_254_857_830,
                jpxStreams: 0,
                jpxStreamBytes: 0,
            })) as number;
            expect(size).toBeGreaterThan(TWO_GIB);
            const ref = (await call(page, 'open', 'single-stream.pdf')) as string;
            const baseline = (await call(page, 'storeDocuments')) as string[];

            const prepared = (await call(page, 'prepare', ref, 'lossless')) as IPrepared;

            expect(prepared.result).toBeUndefined();
            expect(prepared.error).toMatchObject({code: 'too-large', message: expect.stringContaining('could not compact')});
            expect(prepared.wholeReads).toEqual([]);
            expect(await settledStoreDocuments(page, baseline)).toEqual(baseline);
            console.info('[optimize-acceptance] single-stream', JSON.stringify({size, ms: prepared.ms, error: prepared.error}));
        });
    });

    it('ends a run canceled during the rewrite in its worker and removes what it wrote', async () => {
        await withHarness(async ({page}) => {
            await call(page, 'createFixture', 'aggregate.pdf', AGGREGATE);
            const ref = (await call(page, 'open', 'aggregate.pdf')) as string;
            const baseline = (await call(page, 'storeDocuments')) as string[];

            const canceled = (await call(page, 'prepare', ref, 'lossless', 'optimizing', 2000)) as IPrepared;

            expect(canceled.result).toMatchObject({outcome: 'cancelled'});
            expect(canceled.phases.at(-1)).toBe('optimizing');
            // Two seconds into the rewrite the qpdf worker holds the candidate's file; it goes once the stopped worker lets go.
            expect(await settledStoreDocuments(page, baseline)).toEqual(baseline);
            console.info('[optimize-acceptance] cancel', JSON.stringify({ms: canceled.ms}));
        });
    });

    it('reports a full store and removes what the run wrote', async () => {
        await withHarness(async ({page, context}) => {
            await call(page, 'createFixture', 'small.pdf', {gapBytes: 8 * MIB, contentBytes: 0, jpxStreams: 4, jpxStreamBytes: 8 * MIB});
            const ref = (await call(page, 'open', 'small.pdf')) as string;
            const baseline = (await call(page, 'storeDocuments')) as string[];
            const {usage} = (await call(page, 'estimate')) as {usage: number};
            const cdp = await context.newCDPSession(page);
            // Room for the scratch documents, not for the 32 MiB candidate.
            await cdp.send('Storage.overrideQuotaForOrigin', {origin, quotaSize: usage + 4 * MIB});
            try {
                const prepared = (await call(page, 'prepare', ref, 'lossless')) as IPrepared;

                expect(prepared.result).toBeUndefined();
                expect(prepared.error).toMatchObject({name: 'QuotaExceededError'});
                expect(await settledStoreDocuments(page, baseline)).toEqual(baseline);
            } finally {
                await cdp.send('Storage.overrideQuotaForOrigin', {origin});
            }
            // With room again the same document optimizes.
            await expect(call(page, 'prepare', ref, 'lossless')).resolves.toMatchObject({result: {outcome: 'ready'}});
        });
    });
});
