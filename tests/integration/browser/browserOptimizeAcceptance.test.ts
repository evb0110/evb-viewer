import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { chromium, type BrowserContext, type Page } from 'playwright';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
const MIB = 1024 * 1024;

let server: Server;
let origin = '';
let temporaryDirectory = '';

// The page loads the entry as a module; the workers it starts resolve beside it, as in the app.
const SERVED = {
    '/entry.js': 'entry.js',
    '/engine.worker.ts': 'engine-worker.js',
    '/opfsStore.worker.ts': 'opfs-store-worker.js',
} as const;

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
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
        bundle('app/platform/browser-api/engine.worker.ts', SERVED['/engine.worker.ts']),
        bundle('app/platform/browser/opfsStore.worker.ts', SERVED['/opfsStore.worker.ts']),
    ]);
    const files: Record<string, { path: string; type: string }> = {
        ...Object.fromEntries(
            Object.entries(SERVED).map(([url, name]) => [url, { path: join(temporaryDirectory, name), type: 'text/javascript' }]),
        ),
        [browserWasmPath('evb-engine.wasm')]: { path: resolve(process.cwd(), 'public/wasm/evb-engine.wasm'), type: 'application/wasm' },
    };
    server = createServer((request, response) => {
        const file = files[(request.url ?? '').split('?')[0]!];
        if (!file) {
            response.writeHead(200, { 'content-type': 'text/html' });
            response.end('<!doctype html><title>Browser Optimize acceptance</title><script type="module" src="/entry.js"></script>');
            return;
        }
        void readFile(file.path).then((body) => {
            response.writeHead(200, { 'content-type': file.type });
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
    await rm(temporaryDirectory, { force: true, recursive: true });
});

type TScenario = Record<string, (...args: unknown[]) => Promise<unknown>>;

interface IPrepared {
    result?: { outcome: string; candidateId?: string; originalBytes: number | null; optimizedBytes: number | null };
    error?: { name: string; message: string; code: unknown };
    phases: string[];
    phaseTimes?: string[];
    ms: number;
    wholeReads: unknown[];
}

async function withHarness(task: (harness: { page: Page; context: BrowserContext; profile: string }) => Promise<void>) {
    // A profile on disk: an off-the-record context keeps its origin private file system in memory.
    const profile = await mkdtemp(join(temporaryDirectory, 'profile-'));
    const context = await chromium.launchPersistentContext(profile, { headless: true, acceptDownloads: true });
    try {
        const page = await context.newPage();
        await page.goto(origin);
        await page.waitForFunction(() => Boolean(Reflect.get(globalThis, '__evbOptimize')));
        await task({ page, context, profile });
    } finally {
        await context.close();
        await rm(profile, { force: true, recursive: true });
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

describe('browser Optimize PDF over store files in Chromium', () => {
    it('reports a full store and removes what the run wrote', async () => {
        await withHarness(async ({ page, context }) => {
            await call(page, 'createFixture', 'small.pdf', { gapBytes: 8 * MIB, contentBytes: 0, jpxStreams: 4, jpxStreamBytes: 8 * MIB });
            const ref = (await call(page, 'open', 'small.pdf')) as string;
            const baseline = (await call(page, 'storeDocuments')) as string[];
            const { usage } = (await call(page, 'estimate')) as { usage: number };
            const cdp = await context.newCDPSession(page);
            // Room for the scratch documents, not for the 32 MiB candidate.
            await cdp.send('Storage.overrideQuotaForOrigin', { origin, quotaSize: usage + 4 * MIB });
            try {
                const prepared = (await call(page, 'prepare', ref, 'lossless')) as IPrepared;

                expect(prepared.result).toBeUndefined();
                expect(prepared.error).toMatchObject({ name: 'QuotaExceededError' });
                expect(await settledStoreDocuments(page, baseline)).toEqual(baseline);
            } finally {
                await cdp.send('Storage.overrideQuotaForOrigin', { origin });
            }
            // With room again the same document optimizes and renders previews purely through evb-engine.
            const ready = (await call(page, 'prepare', ref, 'lossless')) as IPrepared;
            expect(ready).toMatchObject({ result: { outcome: 'ready' }, wholeReads: [] });
            const candidateId = ready.result?.candidateId;
            expect(typeof candidateId).toBe('string');

            await expect(call(page, 'inspect', ref)).resolves.toMatchObject({
                inspection: { pageCount: 1, pdfaLevel: null },
                wholeReads: [],
            });
            await expect(call(page, 'captureDraft', ref, 1)).resolves.toMatchObject({
                sample: { pageNumber: 1, width: 593, height: 768, isPng: true },
                wholeReads: [],
            });
            await expect(call(page, 'previewPair', ref, candidateId, 1)).resolves.toMatchObject({
                pair: { pageNumber: 1, width: 927, height: 1200, originalIsPng: true, optimizedIsPng: true },
                wholeReads: [],
            });
        });
    });
});
