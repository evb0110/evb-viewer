import { createHash } from 'node:crypto';
import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { once } from 'node:events';
import { mkdtemp, readFile, rm, watch } from 'node:fs/promises';
import { createServer, get } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { PDFDocument } from 'pdf-lib';
import { chromium, type Page } from 'playwright';
import { describe, it, type ExpectStatic } from 'vitest';
import { getOcrModelDownloadUrl, OCR_LANGUAGE_MODEL_SHA256 } from '@contracts/ocrLanguages';
import { PRECOMPILED_WASM_MODULE_MESSAGE_TYPE } from '@contracts/precompiledWasmModule';
import { lifecycle, openPdfFromChooser, settleActiveOpen } from './documentLifecycleTestHelpers';
import { showScanCleanupSurface } from './scanCleanupUiTestHelpers';

const modelUrl = getOcrModelDownloadUrl('heb');
const tesseract = 'evb-tesseract.wasm';
const tesseractPath = browserWasmPath(tesseract);
const compileWorker = 'browserToolPanelCompile.worker';
const modelRequest = /tessdata_best|\.traineddata(?:[?#]|$)/u;
const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

interface ICdpPacket {
    id?: number;
    method?: string;
    sessionId?: string;
    error?: { message: string };
    params?: {
        sessionId: string;
        targetInfo: { type: string; url: string };
        request?: { url: string };
        requestId?: string;
        dataLength?: number;
        encodedDataLength?: number;
        args?: Array<{ value?: string }>;
    };
}

async function tryReadDevToolsActivePort(portFile: string) {
    try {
        const [port, endpoint] = (await readFile(portFile, 'utf8')).trim().split('\n');
        return port && endpoint ? ([port, endpoint] as const) : null;
    } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'ENOENT') {
            return null;
        }
        throw error;
    }
}

/**
 * Playwright connects over its debugging pipe before Chromium finishes writing
 * DevToolsActivePort for --remote-debugging-port=0, so wait for the file event.
 */
async function readDevToolsActivePort(profile: string) {
    const portFile = join(profile, 'DevToolsActivePort');
    const initial = await tryReadDevToolsActivePort(portFile);
    if (initial) {
        return initial;
    }
    const controller = new AbortController();
    const watcher = watch(profile, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)]) });
    try {
        const afterWatch = await tryReadDevToolsActivePort(portFile);
        if (afterWatch) {
            return afterWatch;
        }
        for await (const _event of watcher) {
            const ready = await tryReadDevToolsActivePort(portFile);
            if (ready) {
                return ready;
            }
        }
        throw new Error(`Chromium profile watcher closed before DevToolsActivePort appeared at ${portFile}`);
    } catch (error) {
        if (error instanceof Error && (error.name === 'TimeoutError' || error.name === 'AbortError')) {
            throw new Error(`Timed out waiting for Chromium DevToolsActivePort at ${portFile}`, { cause: error });
        }
        throw error;
    } finally {
        controller.abort();
    }
}

/** Attach before navigation, including child workers and the MV3 service worker. */
async function traceTargets(profile: string) {
    const [port, endpoint] = await readDevToolsActivePort(profile);
    const socket = new WebSocket(`ws://127.0.0.1:${port}${endpoint}`);
    await once(socket, 'open');
    const requests = new Map<string, { target: string; url: string; binaryBytes: number; wireBytes: number }>();
    const compileCalls = new Map<string, string[]>();
    const liveCompilers = new Set<string>();
    const errors: string[] = [];
    const targets = new Map<string, string>();
    const pending = new Map<number, (error?: string) => void>();
    let sequence = 0;
    function send(method: string, params: object = {}, sessionId?: string) {
        const id = ++sequence;
        return new Promise<void>((resolveCommand, reject) => {
            pending.set(id, (error) => (error ? reject(new Error(`${method}: ${error}`)) : resolveCommand()));
            socket.send(JSON.stringify({ id, method, params, sessionId }));
        });
    }
    const autoAttach = { autoAttach: true, waitForDebuggerOnStart: true, flatten: true };
    socket.addEventListener('message', ({ data }) => {
        const packet: ICdpPacket = JSON.parse(String(data));
        if (packet.id !== undefined) {
            pending.get(packet.id)?.(packet.error?.message);
            pending.delete(packet.id);
        }
        if (packet.method === 'Target.attachedToTarget' && packet.params) {
            const {
                sessionId,
                targetInfo: { type, url },
            } = packet.params;
            targets.set(sessionId, url || type);
            void (async () => {
                try {
                    const setup: Promise<void>[] = [send('Target.setAutoAttach', autoAttach, sessionId)];
                    if (type !== 'tab') {
                        setup.push(send('Network.enable', {}, sessionId));
                    }
                    if (type === 'worker' && url.includes(compileWorker)) {
                        liveCompilers.add(sessionId);
                        compileCalls.set(sessionId, []);
                        setup.push(
                            send('Runtime.enable', {}, sessionId),
                            send(
                                'Runtime.evaluate',
                                {
                                    expression: `for (const name of ['compile','compileStreaming','instantiate','instantiateStreaming','Instance','Memory']) {
                                WebAssembly[name] = new Proxy(WebAssembly[name], {
                                    apply(target, receiver, args) {
                                        console.info('pw12b-wasm', name);
                                        return Reflect.apply(target, receiver, args);
                                    },
                                    construct(target, args, receiver) {
                                        console.info('pw12b-wasm', name);
                                        return Reflect.construct(target, args, receiver);
                                    },
                                });
                            }`,
                                },
                                sessionId,
                            ),
                        );
                    }
                    await Promise.all(setup);
                } catch (error) {
                    // A panel can terminate its speculative worker before CDP finishes attaching.
                    if (!(error instanceof Error && error.message.endsWith(': Session with given id not found.'))) {
                        errors.push(String(error));
                    }
                } finally {
                    await send('Runtime.runIfWaitingForDebugger', {}, sessionId).catch(() => undefined);
                }
            })();
        }
        const requestKey = `${packet.sessionId}:${packet.params?.requestId}`;
        if (packet.method === 'Network.requestWillBeSent' && packet.params?.request) {
            requests.set(requestKey, {
                target: targets.get(packet.sessionId ?? '') ?? '',
                url: packet.params.request.url,
                binaryBytes: 0,
                wireBytes: 0,
            });
        }
        // Count each chunk as received, including requests ended when a compiler is terminated.
        if (packet.method === 'Network.dataReceived') {
            const request = requests.get(requestKey);
            if (request) {
                request.binaryBytes += packet.params?.dataLength ?? 0;
                request.wireBytes += packet.params?.encodedDataLength ?? 0;
            }
        }
        if (packet.method === 'Runtime.consoleAPICalled' && packet.params?.args?.[0]?.value === 'pw12b-wasm') {
            compileCalls.get(packet.sessionId ?? '')?.push(packet.params.args[1]!.value!);
        }
        if (packet.method === 'Target.detachedFromTarget' && packet.params) {
            liveCompilers.delete(packet.params.sessionId);
        }
    });
    await send('Target.setAutoAttach', autoAttach);
    return { requests: () => [...requests.values()], compileCalls, liveCompilers, errors, close: () => socket.close() };
}

async function fixtureServer(isolated: boolean, expect: ExpectStatic) {
    const requests: string[] = [];
    const model = await readFile(resolve('resources/tesseract/tessdata/heb.traineddata'));
    expect(sha256(model)).toBe(OCR_LANGUAGE_MODEL_SHA256.heb);
    const server = createServer((req, res) => {
        const path = req.url ?? '/';
        requests.push(path);
        if (path === '/__models/heb.traineddata') {
            res.writeHead(200, { 'content-type': 'application/octet-stream', 'content-length': model.byteLength });
            res.end(model);
            return;
        }
        get(new URL(path, lifecycle.origin), (upstream) => {
            const headers = upstream.headers;
            if (!isolated) {
                delete headers['cross-origin-embedder-policy'];
                delete headers['cross-origin-opener-policy'];
            }
            res.writeHead(upstream.statusCode ?? 500, headers);
            upstream.pipe(res);
        }).on('error', () => res.writeHead(502).end());
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Fixture server has no TCP port');
    }
    return { origin: `http://127.0.0.1:${address.port}`, requests, close: () => server.close() };
}

interface IModuleProbe {
    compiled: Array<{ path: string; digest: string }>;
    handedOff: Array<{ path: string; digest: string }>;
    compilerCreated: number;
    compilerTerminated: number;
    compilerErrors: string[];
}

async function moduleProbe(page: Page, cold: boolean) {
    await page.addInitScript(
        ({ cold, compileWorker, preloadType }) => {
            const probe: IModuleProbe = { compiled: [], handedOff: [], compilerCreated: 0, compilerTerminated: 0, compilerErrors: [] };
            Reflect.set(window, '__panelCompileProbe', probe);
            window.Worker = class extends Worker {
                private readonly workerUrl: string;

                constructor(url: URL | string, options?: WorkerOptions) {
                    const workerUrl = String(url);
                    if (cold && workerUrl.includes(compileWorker)) {
                        throw new DOMException('Cold control');
                    }
                    super(url, options);
                    this.workerUrl = workerUrl;
                    if (workerUrl.includes(compileWorker)) {
                        probe.compilerCreated += 1;
                        this.addEventListener('message', ({ data }) => {
                            if (data?.type === preloadType && data.module instanceof WebAssembly.Module) {
                                probe.compiled.push({ path: data.path, digest: data.digest });
                            }
                        });
                        this.addEventListener('error', (event) => {
                            probe.compilerErrors.push(event.message || 'worker error');
                        });
                    }
                }

                override terminate() {
                    if (this.workerUrl.includes(compileWorker)) {
                        probe.compilerTerminated += 1;
                    }
                    super.terminate();
                }

                override postMessage(data: unknown, transfer?: Transferable[] | StructuredSerializeOptions) {
                    if (this.workerUrl.includes('browserOcrEngine.worker') && data && Reflect.get(data, 'type') === preloadType) {
                        probe.handedOff.push({ path: Reflect.get(data, 'path'), digest: Reflect.get(data, 'digest') });
                    }
                    Reflect.apply(super.postMessage, this, [data, transfer ?? []]);
                }
            };
        },
        { cold, compileWorker, preloadType: PRECOMPILED_WASM_MODULE_MESSAGE_TYPE },
    );
}

const readProbe = (page: Page): Promise<IModuleProbe> => page.evaluate(() => Reflect.get(window, '__panelCompileProbe'));
const readInventory = (page: Page) =>
    page.evaluate(async () => {
        const keys = await caches.keys();
        return (await Promise.all(keys.map(async (key) => (await (await caches.open(key)).keys()).map((request) => request.url)))).flat();
    });

async function openOcr(page: Page) {
    await page.getByRole('button', { name: 'OCR', exact: true }).click();
    const dialog = page.getByRole('dialog');
    await dialog.getByText('English', { exact: true }).waitFor();
    return dialog;
}

async function hebrewScanPdf() {
    const pdf = await PDFDocument.create();
    const scan = await pdf.embedPng(await readFile(resolve('tests/fixtures/browser/rtl-ocr/pointed-hebrew-scan.png')));
    const { width, height } = scan.scale(1 / 3);
    pdf.addPage([width, height]).drawImage(scan, { x: 0, y: 0, width, height });
    return { name: 'hebrew-scan.pdf', mimeType: 'application/pdf', buffer: Buffer.from(await pdf.save()) };
}

const chrome128 = process.env.EVB_PW12B_CHROME_128;
const extension = resolve('dist-chrome-extension/unpacked');
const modes = [
    { name: 'isolated Web', isolated: true, mv3: false },
    { name: 'non-isolated local Web', isolated: false, mv3: false },
    { name: 'Chrome 128 MV3', isolated: true, mv3: true },
];

async function runTrial({ isolated, mv3 }: (typeof modes)[number], run: 'unused' | 'cold' | 'warm', expect: ExpectStatic) {
    const fixture = await fixtureServer(isolated, expect);
    const profile = await mkdtemp(join(tmpdir(), 'pw12b-chromium-'));
    try {
        const context = await chromium.launchPersistentContext(profile, {
            channel: 'chromium',
            headless: true,
            viewport: { width: 1440, height: 900 },
            ...(mv3 && chrome128 ? { executablePath: chrome128 } : {}),
            args: [
                '--remote-debugging-port=0',
                ...(mv3 ? [`--disable-extensions-except=${extension}`, `--load-extension=${extension}`] : []),
            ],
        });
        try {
            const trace = await traceTargets(profile);
            try {
                const page = context.pages()[0] ?? (await context.newPage());
                const background = mv3 ? (context.serviceWorkers()[0] ?? (await context.waitForEvent('serviceworker'))) : null;
                const origin = background ? new URL('index.html', background.url()).href : fixture.origin;
                await moduleProbe(page, run === 'cold');
                await context.route(modelUrl, async (route) => {
                    const model = await fetch(`${fixture.origin}/__models/heb.traineddata`);
                    await route.fulfill({
                        body: Buffer.from(await model.arrayBuffer()),
                        headers: {
                            'content-type': 'application/octet-stream',
                            'access-control-allow-origin': '*',
                            'cross-origin-resource-policy': 'cross-origin',
                        },
                    });
                });
                await openPdfFromChooser(
                    page,
                    run === 'unused' ? resolve('tests/fixtures/electron/generated-text.pdf') : await hebrewScanPdf(),
                    origin,
                );
                await page.locator('.page_container--rendered canvas').first().waitFor();
                await settleActiveOpen(page);
                expect(await page.evaluate(() => crossOriginIsolated)).toBe(isolated);
                const inventory = await readInventory(page);
                expect(inventory.filter((url) => modelRequest.test(url))).toEqual([]);

                const ocr = await openOcr(page);
                if (run === 'warm') {
                    try {
                        await expect
                            .poll(async () => (await readProbe(page)).compiled.some(({ path }) => path.endsWith(tesseractPath)), {
                                timeout: 10_000,
                            })
                            .toBe(true);
                    } catch (error) {
                        const probeState = await readProbe(page).catch(() => null);
                        throw new Error(
                            `No OCR module returned by the compiler. Probe: ${JSON.stringify(probeState)}. Requests: ${JSON.stringify(trace.requests().filter(({ target }) => target.includes(compileWorker)))}. CDP errors: ${JSON.stringify(trace.errors)}`,
                            { cause: error },
                        );
                    }
                    // CDP delivers the compile event separately from the module message in the page.
                    await expect.poll(() => [...trace.compileCalls.values()]).toEqual([['compile']]);
                }

                if (run === 'unused') {
                    await ocr.getByRole('button', { name: 'Close', exact: true }).last().click();
                    await ocr.waitFor({ state: 'hidden' });
                    await page.getByRole('button', { name: 'Menu', exact: true }).click();
                    await page.getByRole('menuitem', { name: /^Optimize PDF/u }).click();
                    const optimize = page.getByRole('dialog', { name: 'Optimize PDF', exact: true });
                    await optimize.waitFor();
                    await optimize
                        .getByRole('button', { name: /^(Cancel|Close)$/u })
                        .first()
                        .click();
                    await optimize.waitFor({ state: 'hidden' });
                    await showScanCleanupSurface(page);
                    await page.getByRole('button', { name: 'Back', exact: true }).click();
                    await page.locator('.scan-cleanup-surface').waitFor({ state: 'hidden' });
                    expect(await readInventory(page)).toEqual(inventory);
                    expect(trace.requests().filter(({ url }) => modelRequest.test(url))).toEqual([]);
                    expect(fixture.requests.filter((url) => modelRequest.test(url))).toEqual([]);
                } else {
                    await ocr.getByText('Hebrew', { exact: true }).click();
                    await ocr.getByText('English', { exact: true }).click();
                    await ocr.getByRole('button', { name: /^(Download and start OCR|Start OCR)$/u }).click();
                    await ocr.waitFor({ state: 'hidden' });
                    await page.waitForFunction(
                        () =>
                            document.querySelector('.document-activity-row[data-activity-kind="ocr"]') === null &&
                            document.body.innerText.includes('OCR complete - PDF is now searchable'),
                        undefined,
                        { timeout: 30_000 },
                    );
                    expect(
                        trace
                            .requests()
                            .filter(({ url }) => modelRequest.test(url))
                            .map(({ url }) => url),
                    ).toEqual([modelUrl]);
                    expect(fixture.requests.filter((url) => modelRequest.test(url))).toEqual(['/__models/heb.traineddata']);
                    const { handedOff } = await readProbe(page);
                    if (run === 'warm') {
                        const digest = sha256(await readFile(resolve('public/wasm', tesseract)));
                        expect(handedOff).toEqual([{ path: new URL(tesseractPath, origin).href, digest }]);
                        expect(
                            trace
                                .requests()
                                .filter(({ url }) => url.endsWith(tesseractPath))
                                .map(({ target }) => target),
                        ).toEqual([expect.stringContaining(compileWorker)]);
                        const search = page.getByRole('tab', { name: 'Search', exact: true });
                        if (!(await search.isVisible())) {
                            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
                        }
                        await search.click();
                        const input = page.locator('.document-search-bar input:visible').first();
                        await input.pressSequentially('הַקְדְשָה');
                        await input.press('Enter');
                        await expect.poll(() => page.locator('.document-search-results').innerText()).toContain('1 result for “הַקְדְשָה”');
                    } else {
                        expect(handedOff).toEqual([]);
                        expect(
                            trace
                                .requests()
                                .filter(({ url }) => url.endsWith(tesseractPath))
                                .map(({ target }) => target),
                        ).toEqual([expect.stringContaining('browserOcrEngine.worker')]);
                    }
                }
                await expect.poll(() => trace.liveCompilers.size).toBe(0);
                for (const calls of trace.compileCalls.values()) {
                    expect(calls).toEqual(calls.length ? ['compile'] : []);
                }
                const speculativeTransfers = trace
                    .requests()
                    .filter(({ target, url }) => target.includes(compileWorker) && new URL(url).pathname.endsWith('.wasm'));
                expect(new Set(speculativeTransfers.map(({ url }) => url)).size).toBe(speculativeTransfers.length);
                for (const { url, binaryBytes, wireBytes } of speculativeTransfers) {
                    expect(url.startsWith(new URL('/wasm/', origin).href)).toBe(true);
                    expect(binaryBytes).toBeLessThanOrEqual(4 * 1024 * 1024);
                    expect(wireBytes).toBeLessThanOrEqual(4 * 1024 * 1024);
                }
                expect(trace.errors).toEqual([]);
            } finally {
                trace.close();
            }
        } finally {
            await context.close();
        }
    } finally {
        fixture.close();
        await rm(profile, { recursive: true, force: true });
    }
}

const MAX_CONCURRENT_TRIALS = 2;
let activeTrials = 0;
const trialWaiters: Array<() => void> = [];

async function runBoundedTrial(mode: (typeof modes)[number], run: 'unused' | 'cold' | 'warm', expect: ExpectStatic) {
    while (activeTrials >= MAX_CONCURRENT_TRIALS) {
        await new Promise<void>((resolveWaiter) => {
            trialWaiters.push(resolveWaiter);
        });
    }
    activeTrials += 1;
    try {
        await runTrial(mode, run, expect);
    } finally {
        activeTrials -= 1;
        trialWaiters.shift()?.();
    }
}

describe('browser tool panel compile prewarm', () => {
    for (const mode of modes) {
        it.skipIf(mode.mv3 && !chrome128).concurrent(
            `opens and closes all panels with empty OCR CacheStorage in ${mode.name}`,
            ({ expect }) => runBoundedTrial(mode, 'unused', expect),
        );
    }
    it.concurrent('downloads the pinned OCR model and compiles in the engine only when asked in a cold profile', ({ expect }) =>
        runBoundedTrial(modes[0]!, 'cold', expect),
    );
    it.concurrent('uses the worker-produced module with its exact digest on a real OCR run', ({ expect }) =>
        runBoundedTrial(modes[0]!, 'warm', expect),
    );
});
