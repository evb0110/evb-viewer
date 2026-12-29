import { browserWasmPath } from '@app/platform/browser/browserWasmAssets';
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises';
import { createServer, type Server } from 'node:http';
import { join, resolve } from 'node:path';
import { build } from 'esbuild';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';
import { createAnnotationFidelityFixtureBytes, readAnnotationFidelitySnapshot } from '@tests/helpers/annotationFidelityFixtures';
import { PDFDocument, PDFArray, PDFName } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

let server: Server;
let origin = '';
let bundlePath = '';
let engineWorkerBundlePath = '';
let storeWorkerBundlePath = '';
let temporaryDirectory = '';
let wasmBytes: Buffer;

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/browser-annotation-save-'));
    bundlePath = join(temporaryDirectory, 'browser-annotation-save-acceptance.js');
    engineWorkerBundlePath = join(temporaryDirectory, 'engine.worker.js');
    storeWorkerBundlePath = join(temporaryDirectory, 'opfs-store.worker.js');
    await Promise.all([
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), 'tests/integration/browser/browserAnnotationSaveAcceptanceEntry.ts')],
            format: 'esm',
            outfile: bundlePath,
            platform: 'browser',
            sourcemap: false,
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        }),
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), 'app/platform/browser-api/engine.worker.ts')],
            format: 'esm',
            outfile: engineWorkerBundlePath,
            platform: 'browser',
            sourcemap: false,
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        }),
        build({
            bundle: true,
            entryPoints: [resolve(process.cwd(), 'app/platform/browser/opfsStore.worker.ts')],
            format: 'esm',
            outfile: storeWorkerBundlePath,
            platform: 'browser',
            sourcemap: false,
            tsconfig: resolve(process.cwd(), 'tsconfig.json'),
        }),
    ]);
    wasmBytes = await readFile(resolve(process.cwd(), 'public/wasm/evb-engine.wasm'));
    const [engineWorkerBytes, storeWorkerBytes] = await Promise.all([readFile(engineWorkerBundlePath), readFile(storeWorkerBundlePath)]);
    server = createServer((_request, response) => {
        if (_request.url === browserWasmPath('evb-engine.wasm')) {
            response.writeHead(200, { 'content-type': 'application/wasm' });
            response.end(wasmBytes);
            return;
        }
        if (_request.url === '/engine.worker.ts') {
            response.writeHead(200, { 'content-type': 'text/javascript' });
            response.end(engineWorkerBytes);
            return;
        }
        if (_request.url === '/opfsStore.worker.ts') {
            response.writeHead(200, { 'content-type': 'text/javascript' });
            response.end(storeWorkerBytes);
            return;
        }
        response.writeHead(200, { 'content-type': 'text/html' });
        response.end('<!doctype html><title>Browser annotation save acceptance</title>');
    });
    await new Promise<void>((resolveListen, rejectListen) => {
        server.once('error', rejectListen);
        server.listen(0, '127.0.0.1', resolveListen);
    });
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Browser annotation save acceptance harness did not bind a TCP port');
    }
    origin = `http://127.0.0.1:${address.port}`;
});

afterAll(async () => {
    if (server) {
        await new Promise<void>((resolveClose) => server.close(() => resolveClose()));
    }
    await rm(temporaryDirectory, {
        force: true,
        recursive: true,
    });
});

describe('browser annotation save acceptance in Chromium', () => {
    it('preserves imported shape threads, a closed arrow and skewed markup when saving their sibling', async () => {
        const source = await createAnnotationFidelityFixtureBytes();
        const before = await readAnnotationFidelitySnapshot(source);
        const sourcePdf = await PDFDocument.load(source);
        const annots = sourcePdf.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray);
        const refFor = (name: string) => {
            const index = before.findIndex((row) => row.name === name);
            return annots.get(index).toString();
        };
        const mutations = {
            shapes: {
                totalPages: 1,
                rewriteShapeState: false,
                shapes: [
                    {
                        type: 'rectangle',
                        pageIndex: 0,
                        annotationId: refFor('evb-shape:sibling'),
                        stableKey: 'evb-shape:sibling',
                        x: 0.51,
                        y: 0.725,
                        width: 0.275,
                        height: 0.175,
                        color: '#0000ff',
                        opacity: 1,
                        strokeWidth: 2,
                    },
                ],
                deletedAnnotationIds: [],
                deletedStableKeys: [],
            },
            markup: {
                hints: [
                    {
                        subtype: 'Highlight',
                        pageIndex: 0,
                        annotationId: refFor('skewed-markup'),
                        markerRect: {
                            left: 0.1,
                            top: 0.2,
                            width: 0.5,
                            height: 0.15,
                        },
                        markupGeometry: [
                            {
                                left: 0.1,
                                top: 0.2,
                                width: 0.5,
                                height: 0.15,
                            },
                        ],
                        color: '#ff0000',
                        opacity: 1,
                        contents: 'Browser edited skewed comment',
                    },
                ],
            },
        };
        const browser = await connectOrLaunchChromium();
        try {
            const page = await browser.newPage();
            await page.goto(origin);
            await page.addScriptTag({
                path: bundlePath,
                type: 'module',
            });
            const [download] = await Promise.all([
                page.waitForEvent('download'),
                page.evaluate(
                    async ({ bytes, mutation }) => {
                        const save = Reflect.get(globalThis, '__evbSaveAnnotationFidelity');
                        if (typeof save !== 'function') {
                            throw new Error('Missing browser fidelity entry');
                        }
                        return save(bytes, mutation);
                    },
                    {
                        bytes: Array.from(source),
                        mutation: mutations,
                    },
                ),
            ]);
            const evidence = resolve(process.cwd(), '.devkit/checks/browser-fidelity.pdf');
            await download.saveAs(evidence);
            const after = await readAnnotationFidelitySnapshot(await readFile(evidence));
            expect(after).toHaveLength(before.length);
            for (const name of ['foreign-dashed', 'evb-shape:closed-arrow']) {
                expect(
                    after.find((row) => row.name === name),
                    name,
                ).toEqual(before.find((row) => row.name === name));
            }
            for (const thread of before.filter((row) => row.name === null)) {
                expect(after.find((row) => row.ref === thread.ref)).toEqual(thread);
            }
            const oldMarkup = before.find((row) => row.name === 'skewed-markup')!;
            const newMarkup = after.find((row) => row.name === 'skewed-markup')!;
            for (const key of ['quads', 'rect', 'appearance', 'appearanceStream', 'appearanceDictionary', 'resources'] as const) {
                expect(newMarkup[key], key).toEqual(oldMarkup[key]);
            }
            expect(newMarkup.contents).toBe('Browser edited skewed comment');
            expect(after.find((row) => row.name === 'evb-shape:sibling')?.rect).not.toEqual(
                before.find((row) => row.name === 'evb-shape:sibling')?.rect,
            );
        } finally {
            await closeChromiumBrowser(browser);
        }
    });
});
