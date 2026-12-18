import { readFileSync } from 'node:fs';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { deflateSync } from 'node:zlib';
import { build } from 'esbuild';
import { PDFDocument, PDFName, PDFNumber } from 'pdf-lib';
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest';
import type { IEngineWorkerRequest, TEngineWorkerReply } from '@app/platform/browser-api/engine.worker';
import { renderPdfPageTile } from '@wasm-runtime/pdfPageTile';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

let dispatchEngineWorker: ((event: { data: IEngineWorkerRequest }) => void) | undefined;

async function withNodeEngineWorker<T>(
    run: (ops: {
        tryRunBrowserPageOpsWithWasm: typeof import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm').tryRunBrowserPageOpsWithWasm;
        createRangeBlob: (bytes: Uint8Array) => Blob;
    }) => Promise<T>,
): Promise<T> {
    const engineWasm = readFileSync(resolve(process.cwd(), 'public/wasm/evb-engine.wasm'));
    const tileWasm = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm')));
    class SyncEngineBlob extends Blob {
        public readonly dataBytes: Uint8Array<ArrayBuffer>;

        public constructor(parts: ReadonlyArray<BlobPart | Uint8Array | SyncEngineBlob> = [], options?: BlobPropertyBag | undefined) {
            const chunks = parts.map((part) => {
                if (part instanceof SyncEngineBlob) {
                    return part.dataBytes;
                }
                if (part instanceof Uint8Array) {
                    return part;
                }
                if (ArrayBuffer.isView(part)) {
                    return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
                }
                if (part instanceof ArrayBuffer) {
                    return new Uint8Array(part);
                }
                return new TextEncoder().encode(String(part));
            });
            const total = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
            const combined = new Uint8Array(total);
            let offset = 0;
            for (const chunk of chunks) {
                combined.set(chunk, offset);
                offset += chunk.byteLength;
            }
            super([combined], options);
            this.dataBytes = combined;
        }

        public override slice(start?: number, end?: number, contentType?: string) {
            return new SyncEngineBlob([this.dataBytes.subarray(start, end)], contentType ? { type: contentType } : undefined);
        }
    }
    const workerSelf: {
        location: { href: string };
        crossOriginIsolated: boolean;
        addEventListener: (_name: string, listener: (event: { data: IEngineWorkerRequest }) => void) => void;
        postMessage: (reply: TEngineWorkerReply) => void;
    } = {
        location: { href: 'https://viewer.test/workspace' },
        crossOriginIsolated: false,
        addEventListener: (_name, listener) => {
            dispatchEngineWorker = listener;
        },
        postMessage: () => undefined,
    };
    vi.stubGlobal('self', workerSelf);
    vi.stubGlobal('location', { href: 'https://viewer.test/workspace' });
    vi.stubGlobal(
        'fetch',
        vi.fn(
            async (url: string) =>
                new Response(url.endsWith('/evb-pdf-tile.wasm') ? tileWasm : engineWasm, {
                    headers: { 'content-type': 'application/wasm' },
                }),
        ),
    );
    vi.stubGlobal('Blob', SyncEngineBlob);
    vi.stubGlobal(
        'FileReaderSync',
        class {
            readAsArrayBuffer(blob: SyncEngineBlob) {
                return blob.dataBytes.slice().buffer;
            }
        },
    );
    if (!dispatchEngineWorker) {
        await import('@app/platform/browser-api/engine.worker');
    }
    vi.stubGlobal(
        'Worker',
        class {
            public onmessage: ((event: { data: TEngineWorkerReply }) => void) | null = null;

            public postMessage(data: IEngineWorkerRequest) {
                workerSelf.postMessage = (reply: TEngineWorkerReply) => this.onmessage?.({ data: reply });
                dispatchEngineWorker?.({ data });
            }

            public terminate() {}
        },
    );
    try {
        const { tryRunBrowserPageOpsWithWasm } = await import('@app/platform/browser-api/tryRunBrowserPageOpsWithWasm');
        return await run({
            tryRunBrowserPageOpsWithWasm,
            createRangeBlob: (bytes) => new SyncEngineBlob([bytes]),
        });
    } finally {
        vi.unstubAllGlobals();
    }
}

const BROWSER_TEST_TIMEOUT_MS = 120_000;

let temporaryDirectory = '';

beforeAll(async () => {
    await mkdir(join(process.cwd(), '.devkit'), { recursive: true });
    temporaryDirectory = await mkdtemp(join(process.cwd(), '.devkit/viewer-invariants-'));
});

afterAll(async () => {
    await rm(temporaryDirectory, {
        force: true,
        recursive: true,
    });
});

describe('continuous DjVu navigation in Chromium', () => {
    it(
        'reads the last page of a continuous DjVu beyond the browser scroll extent',
        async () => {
            // R2/R3/R5: real page-source runtime and DjVu adapter, with deterministic
            // preview bytes at the codec boundary. Layout and input are Chromium's.
            const longSurfaceBundle = join(temporaryDirectory, 'long-djvu.js');
            await build({
                bundle: true,
                stdin: {
                    resolveDir: process.cwd(),
                    contents: `
                    import * as Vue from 'vue';
                    import { useDocumentPageSourceRuntime } from '@app/modules/document-viewer/page-source-renderer/useDocumentPageSourceRuntime';
                    import { createDocumentViewerRuntime, documentViewerRuntimeKey } from '@app/modules/document-viewer/runtime/documentViewerRuntime';
                    Object.assign(globalThis, Vue);
                    const { createApp, defineComponent, h, provide, reactive, ref } = Vue;
                    const authority = createDocumentViewerRuntime(ref('djvu'));
                    const props = reactive({ continuousScroll: true, currentPage: 1,
                        isActive: true, isInteractionActive: true, isResizing: false,
                        viewMode: 'single', src: '/long.djvu', zoom: 10, zoomMode: 'custom' });
                    authority.openSurface.begin({ documentId: props.src,
                        documentRevision: 'long', provisional: true });
                    const Surface = defineComponent({ setup() {
                        const runtime = reactive(useDocumentPageSourceRuntime({
                            readProps: () => props,
                            emit: (event, value) => {
                                if (event === 'loadError') throw value;
                            },
                        }));
                        return () => h('div', [
                            h('input', { id: 'page-number', 'aria-label': 'Page',
                                onKeydown: event => { if (event.key === 'Enter') runtime.viewerExpose.scrollToPage(Number(event.target.value)); } }),
                            h('button', { id: 'zoom', onClick: () => { props.zoom = props.zoom === 10 ? 8 : 10; } }, 'Zoom'),
                            h('output', { id: 'indicator', 'data-lifecycle': authority.openSurface.viewportSession.value.lifecycle }, String(authority.currentPage.value)),
                            h('div', { id: 'track', style: { position: 'relative', ...runtime.surfaceStyle } },
                                runtime.mountedPages.map(pageNumber => {
                                    const surface = runtime.presentation.getSurface(pageNumber);
                                    return h('section', { key: pageNumber,
                                        ref: element => {
                                            runtime.setPageElement(pageNumber, element);
                                            if (pageNumber === authority.openSurface.snapshot.value.openingPageFrame?.pageNumber)
                                                authority.bindOpeningPageElement(element);
                                        },
                                        'data-testid': 'document-page-source-page',
                                        'data-open-surface-frame-owner': authority.openSurface.snapshot.value.openingPageFrame?.ownerId ?? '',
                                        'data-open-surface-generation': authority.openSurface.snapshot.value.generation,
                                        'data-page-number': pageNumber, 'data-document-page-number': pageNumber,
                                        style: { position: 'absolute', background: 'white', ...runtime.getPageStyle(pageNumber) } }, [
                                        h('span', 'DjVu page ' + pageNumber),
                                        surface ? h('img', { 'data-testid': 'document-page-source-image', src: surface, style: { width: '100%', height: '100%' },
                                            'data-page-render-generation': runtime.presentation.getRenderGeneration(pageNumber),
                                            'data-document-load-generation': runtime.loadGeneration,
                                            'data-open-surface-generation': runtime.activeOpenSurfaceGeneration ?? '',
                                            onLoad: event => runtime.presentation.handleSurfaceLoad(pageNumber, surface, event),
                                        }) : null,
                                    ]);
                                })),
                        ]);
                    }});
                    createApp(defineComponent({ setup() {
                        provide(documentViewerRuntimeKey, authority);
                        return () => h('div', { id: 'viewport', tabindex: 0,
                            ref: element => authority.bindViewportElement(element),
                            style: { width: '900px', height: 'calc(100vh - 150px)', overflow: 'auto', overflowAnchor: 'none' },
                            onScroll: event => authority.dispatchViewportEvent('scroll', event),
                        }, [h(Surface)]);
                    }})).mount('#app');
                `,
                },
                define: {
                    'process.env.NODE_ENV': '"production"',
                    'import.meta.client': 'true',
                    'import.meta.dev': 'false',
                },
                format: 'iife',
                outfile: longSurfaceBundle,
                platform: 'browser',
                tsconfig: resolve(process.cwd(), 'tsconfig.json'),
                plugins: [
                    {
                        name: 'controlled-djvu-preview',
                        setup(builder) {
                            builder.onResolve({ filter: /^@app\/platform\/browser-api\/public$/ }, () => ({
                                path: 'preview',
                                namespace: 'long-djvu',
                            }));
                            builder.onLoad(
                                {
                                    filter: /.*/,
                                    namespace: 'long-djvu',
                                },
                                () => ({
                                    contents: `
                        const size = { width: 600, height: 800, dpi: 72 };
                        export async function createDjvuPagePreviewSourceFromPath() {
                            return {
                                getPageSourceInfo: async pageNumber => ({ pageNumber, pageCount: 5010, pageSize: size }),
                                getPageSize: async () => size,
                                getPageSizes: async () => Array(5010).fill(size),
                                renderPageObjectUrl: async pageNumber => ({ renderedPx: 60,
                                    objectUrl: 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="60" height="80"><text y="40">' + pageNumber + '</text></svg>') }),
                                revokeObjectURL() {}, terminate() {},
                            };
                        }
                    `,
                                }),
                            );
                        },
                    },
                ],
            });
            const evidenceDirectory = join(temporaryDirectory, 'b03-long-djvu');
            await mkdir(evidenceDirectory, { recursive: true });
            const observations: unknown[] = [];
            const browser = await connectOrLaunchChromium();
            try {
                const page = await browser.newPage({
                    viewport: {
                        width: 1000,
                        height: 800,
                    },
                    recordVideo: { dir: evidenceDirectory },
                });
                const errors: string[] = [];
                page.on('console', (message) => {
                    if (message.type() === 'error') {
                        errors.push(message.text());
                    }
                });
                page.on('pageerror', (error) => errors.push(error.message));
                await page.route('http://long-djvu.test/', (route) =>
                    route.fulfill({
                        contentType: 'text/html',
                        body: '<style>body { margin: 0; } #page-number, #zoom, #indicator { position: fixed; top: 680px; } #zoom { left: 220px; } #indicator { left: 300px; }</style><div id="app"></div>',
                    }),
                );
                await page.goto('http://long-djvu.test/');
                await page.addScriptTag({ path: longSurfaceBundle });

                await page.locator('[data-page-number="1"] img').waitFor({
                    state: 'visible',
                    timeout: 10000,
                });
                await expect.poll(() => page.locator('#indicator').getAttribute('data-lifecycle')).toBe('ready');
                await page.getByRole('textbox', { name: 'Page' }).fill('5010');
                await page.getByRole('textbox', { name: 'Page' }).press('Enter');
                const read = () =>
                    page.evaluate(() => {
                        const viewport = document.querySelector<HTMLElement>('#viewport')!;
                        const view = viewport.getBoundingClientRect();
                        const last = document.querySelector<HTMLElement>('[data-page-number="5010"]');
                        const previous = document.querySelector<HTMLElement>('[data-page-number="5009"]');
                        const lastRect = last?.getBoundingClientRect();
                        return {
                            lastTop: lastRect ? lastRect.top - view.top : null,
                            previousTop: previous ? previous.getBoundingClientRect().top - view.top : null,
                            lastHeight: lastRect?.height ?? null,
                            physicalHeight: viewport.scrollHeight,
                            physicalTop: viewport.scrollTop,
                            indicator: document.querySelector('#indicator')!.textContent,
                        };
                    });
                try {
                    await expect.poll(async () => (await read()).lastTop).toBe(20);
                } catch (error) {
                    observations.push({
                        checkpoint: 'last-page-jump-failed',
                        ...(await read()),
                    });
                    throw error;
                }
                await expect.poll(async () => (await read()).indicator).toBe('5010');
                const aligned = await read();
                observations.push({
                    checkpoint: 'last-page-jump',
                    ...aligned,
                });
                expect(aligned.lastHeight).toBe(8000);
                expect(aligned.previousTop).toBe(-8000);
                expect(aligned.physicalHeight).toBeLessThan(8_400_000);
                await page.screenshot({ path: join(evidenceDirectory, 'last-page.png') });
                await page.locator('#viewport').hover();
                await page.mouse.wheel(0, 1200);
                await expect.poll(async () => (await read()).lastTop).toBe(-1180);
                await expect.poll(async () => (await read()).indicator).toBe('5010');
                observations.push({
                    checkpoint: 'last-page-wheel',
                    ...(await read()),
                });
                // Toolbar zoom preserves the page point under the viewport center.
                const beforeZoom = await read();
                await page
                    .getByRole('button', {
                        name: 'Zoom',
                        exact: true,
                    })
                    .click();
                const afterZoomTop = 325 - (325 - beforeZoom.lastTop!) * 0.8;
                await expect.poll(async () => (await read()).lastTop).toBe(afterZoomTop);
                observations.push({
                    checkpoint: 'last-page-zoom',
                    ...(await read()),
                });
                await page
                    .getByRole('button', {
                        name: 'Zoom',
                        exact: true,
                    })
                    .click();
                await expect.poll(async () => (await read()).lastTop).toBe(beforeZoom.lastTop);
                // A viewport resize uses the same logical anchor in a late segment.
                await page.setViewportSize({
                    width: 1000,
                    height: 750,
                });
                await expect.poll(async () => (await read()).lastTop).toBe(beforeZoom.lastTop! - 25);
                observations.push({
                    checkpoint: 'last-page-resize',
                    ...(await read()),
                });
                // Crossing a physical segment end keeps document-space movement.
                await page.getByRole('textbox', { name: 'Page' }).fill('1');
                await page.getByRole('textbox', { name: 'Page' }).press('Enter');
                await expect
                    .poll(async () =>
                        page
                            .locator('[data-page-number="1"]')
                            .evaluate(
                                (element) =>
                                    element.getBoundingClientRect().top - document.querySelector('#viewport')!.getBoundingClientRect().top,
                            ),
                    )
                    .toBe(20);
                await page.getByRole('textbox', { name: 'Page' }).fill('1046');
                await page.getByRole('textbox', { name: 'Page' }).press('Enter');
                await expect
                    .poll(async () =>
                        page
                            .locator('[data-page-number="1046"]')
                            .evaluate(
                                (element) =>
                                    element.getBoundingClientRect().top - document.querySelector('#viewport')!.getBoundingClientRect().top,
                            ),
                    )
                    .toBe(20);
                await page.locator('#viewport').hover();
                expect((await read()).physicalTop).toBeGreaterThan(8_000_000);
                await page.mouse.wheel(0, 7000);
                await expect
                    .poll(async () =>
                        page
                            .locator('[data-page-number="1046"]')
                            .evaluate(
                                (element) =>
                                    element.getBoundingClientRect().top - document.querySelector('#viewport')!.getBoundingClientRect().top,
                            ),
                    )
                    .toBe(-6980);
                expect((await read()).physicalTop).toBeLessThan(5_000_000);
                observations.push({
                    checkpoint: 'segment-wheel',
                    ...(await read()),
                });
                expect(errors).toEqual([]);
            } finally {
                await closeChromiumBrowser(browser);
                await writeFile(join(evidenceDirectory, 'observations.json'), JSON.stringify(observations, null, 2));
            }
        },
        BROWSER_TEST_TIMEOUT_MS,
    );
});

describe('stencil mask painting in Chromium', () => {
    it(
        'tints a 300 dpi page mask at device size with the pixels of the full-size tint',
        async () => {
            // A stencil mask paints the fill colour through its alpha. Tinting
            // after reduction must match the full-size tinted image that the
            // previous path reduced: the same production downsample, as an image.
            const bundle = join(temporaryDirectory, 'stencil-mask.js');
            await build({
                bundle: true,
                stdin: {
                    resolveDir: process.cwd(),
                    contents: `
                    import { paintPdfPageImage } from '@app/modules/pdf-viewer/runtime/rendering/paintPdfPageImage';
                    const width = 2480, height = 3508, ink = [24, 38, 128];
                    function scan(tint) {
                        const pixels = new Uint8ClampedArray(width * height * 4);
                        let seed = 7;
                        const random = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff;
                        for (let line = 0; line < 70; line++) {
                            const top = 200 + line * 44;
                            for (let x = 200; x < width - 200; x++) {
                                if (random() < 0.55) continue;
                                const stroke = 8 + Math.floor(random() * 24);
                                for (let y = top; y < top + stroke; y++) {
                                    const i = (y * width + x) * 4;
                                    pixels.set(tint ? [...ink, 255] : [255, 255, 255, 255], i);
                                }
                            }
                        }
                        return createImageBitmap(new ImageData(pixels, width, height));
                    }
                    globalThis.compareStencilMask = async (scales) => {
                        const [mask, tinted] = await Promise.all([scan(false), scan(true)]);
                        const results = [];
                        for (const scale of scales) {
                            const pageWidth = Math.round(595 * scale), pageHeight = Math.round(842 * scale);
                            const paint = (bitmap, isMask) => {
                                const ctx = new OffscreenCanvas(pageWidth, pageHeight).getContext('2d');
                                ctx.fillStyle = '#fff';
                                ctx.fillRect(0, 0, pageWidth, pageHeight);
                                ctx.setTransform(scale, 0, 0, -scale, 0, pageHeight);
                                ctx.fillStyle = 'rgb(' + ink.join(',') + ')';
                                paintPdfPageImage(ctx, { op: 'image', resource: 'Im0', width, height, matrix: [595, 0, 0, 842, 0, 0], mask: isMask }, bitmap);
                                return ctx.getImageData(0, 0, pageWidth, pageHeight).data;
                            };
                            const actual = paint(mask, true), expected = paint(tinted, false);
                            let maxDiff = 0, inked = 0;
                            for (let i = 0; i < actual.length; i++) {
                                maxDiff = Math.max(maxDiff, Math.abs(actual[i] - expected[i]));
                                if ((i & 3) === 0 && actual[i] < 128) inked++;
                            }
                            results.push({ scale, maxDiff, inked });
                        }
                        return results;
                    };
                `,
                },
                format: 'iife',
                outfile: bundle,
                platform: 'browser',
                tsconfig: resolve(process.cwd(), 'tsconfig.json'),
            });
            const browser = await connectOrLaunchChromium();
            try {
                const page = await browser.newPage();
                await page.route('http://stencil-mask.test/', (route) =>
                    route.fulfill({ contentType: 'text/html', body: '<!doctype html>' }),
                );
                await page.goto('http://stencil-mask.test/');
                await page.addScriptTag({ path: bundle });
                // Rail thumbnail, fit width and 100% on a 2x display.
                const results = await page.evaluate(
                    (scales) =>
                        (
                            Reflect.get(globalThis, 'compareStencilMask') as (
                                scales: number[],
                            ) => Promise<{ scale: number; maxDiff: number; inked: number }[]>
                        )(scales),
                    [0.4, 1.5, 2.67],
                );
                for (const { maxDiff, inked } of results) {
                    expect(inked).toBeGreaterThan(1000);
                    // 8-bit premultiplied alpha rounds the two orders differently.
                    expect(maxDiff).toBeLessThanOrEqual(2);
                }
            } finally {
                await closeChromiumBrowser(browser);
            }
        },
        BROWSER_TEST_TIMEOUT_MS,
    );

    it(
        'renders a real PDF shared stencil mask via the display-list route matching the Rust tile reference',
        async () => {
            const make1BitMaskBytes = (width: number, height: number, predicate: (x: number, y: number) => boolean) => {
                const rowBytes = Math.ceil(width / 8);
                const out = new Uint8Array(rowBytes * height);
                out.fill(0xff);
                for (let y = 0; y < height; y += 1) {
                    for (let x = 0; x < width; x += 1) {
                        if (predicate(x, y)) {
                            out[y * rowBytes + (x >> 3)]! &= ~(0x80 >> (x & 7));
                        }
                    }
                }
                return out;
            };
            const doc = await PDFDocument.create();
            const { context } = doc;
            const sharedBits = make1BitMaskBytes(
                16,
                16,
                (x, y) => x < 3 || x >= 13 || y < 3 || y >= 13 || (x >= 6 && x <= 9) || (y >= 6 && y <= 9),
            );
            const blackBits = make1BitMaskBytes(
                16,
                16,
                (x, y) =>
                    (x >= 2 && x <= 13 && (y === 2 || y === 13)) || (y >= 2 && y <= 13 && (x === 2 || x === 13)) || Math.abs(x - y) <= 1,
            );
            const imShared = context.register(
                context.flateStream(sharedBits, {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 16,
                    Height: 16,
                    ImageMask: true,
                    BitsPerComponent: 1,
                }),
            );
            const imBlack = context.register(
                context.flateStream(blackBits, {
                    Type: 'XObject',
                    Subtype: 'Image',
                    Width: 16,
                    Height: 16,
                    ImageMask: true,
                    BitsPerComponent: 1,
                }),
            );
            const pdfPage = doc.addPage([240, 160]);
            pdfPage.node.set(PDFName.of('Resources'), context.obj({ XObject: { ImShared: imShared, ImBlack: imBlack } }));
            pdfPage.node.set(
                PDFName.of('Contents'),
                context.register(
                    context.flateStream(
                        [
                            'q 16 0 0 16 12 120 cm 0 0 0 rg /ImShared Do Q',
                            'q 32 0 0 32 48 112 cm 0.85 0.1 0.15 rg /ImShared Do Q',
                            'q 48 0 0 48 104 104 cm 0 0 0 rg /ImShared Do Q',
                            'q 24 0 0 24 12 24 cm 0 0 0 rg /ImBlack Do Q',
                            'q 48 0 0 48 64 24 cm 0 0 0 rg /ImBlack Do Q',
                            'q 0 0 0 rg q 0 0.6 0.2 rg Q 32 0 0 32 140 24 cm /ImBlack Do Q',
                        ].join('\n'),
                    ),
                ),
            );
            const pdfBytes = await doc.save();

            const tileWasm = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm')));
            const { commands, decodedImages } = await withNodeEngineWorker(async ({ tryRunBrowserPageOpsWithWasm, createRangeBlob }) => {
                const rangeBlob = createRangeBlob(pdfBytes);
                const displayListResult = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', {
                    source: rangeBlob,
                    pageNumber: 1,
                });
                if (!displayListResult || !('commands' in displayListResult) || !Array.isArray(displayListResult.commands)) {
                    throw new Error('Expected display list commands for shared stencil mask PDF');
                }
                const cmds = displayListResult.commands as Array<Record<string, unknown>>;
                const maskDraws = cmds.filter((entry) => entry.op === 'image' && entry.mask === true);
                expect(maskDraws).toHaveLength(6);
                const imgs: Record<string, number[]> = {};
                for (const resource of ['ImShared', 'ImBlack']) {
                    const decoded = (await tryRunBrowserPageOpsWithWasm('decodePageImage', {
                        source: rangeBlob,
                        request: { pageNumber: 1, resource, width: 16, height: 16 },
                    })) as { pixels: Uint8Array | null };
                    expect(decoded.pixels).not.toBeNull();
                    imgs[resource] = Array.from(decoded.pixels!);
                }
                return { commands: cmds, decodedImages: imgs };
            });

            const width = 480;
            const height = 320;
            const tilePixels = renderPdfPageTile(new WebAssembly.Module(tileWasm), pdfBytes, {
                width,
                height,
                matrix: [2, 0, 0, -2, 0, height],
                opaque: true,
            });

            const bundle = join(temporaryDirectory, 'shared-stencil-painter.js');
            await build({
                bundle: true,
                stdin: {
                    resolveDir: process.cwd(),
                    contents: `
                    import * as Vue from 'vue';
                    Object.assign(globalThis, Vue);
                    import { createPdfPagePainter } from '@app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter';
                    import { recordPdfDocumentLoadedRevision } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
                    import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
                    import { requireDocumentRef } from '@contracts/documentRef';
                    import { requireDocumentRevisionToken } from '@contracts/documentRevision';

                    globalThis.runSharedStencilPainter = async (cmds, imgs) => {
                        const docProxy = {};
                        const rev = requireDocumentRevisionToken('shared-stencil-rev');
                        const path = requireDocumentRef('/managed/shared-stencil-mask.pdf');
                        recordPdfDocumentLoadedRevision(docProxy, rev);
                        let fallbackCalls = 0;
                        let imageFetches = 0;
                        globalThis.__sharedStencilCap = {
                            getPdfPageDisplayList: async () => ({ commands: cmds }),
                            getPdfPageImage: async (_p, { request }) => {
                                imageFetches += 1;
                                const raw = imgs[request.resource];
                                return { pixels: raw ? new Uint8Array(raw) : null };
                            },
                        };
                        const canvas = document.createElement('canvas');
                        canvas.width = 480;
                        canvas.height = 320;
                        const paint = createPdfPagePainter(() => ({
                            document: docProxy,
                            source: new Blob(['PDF']),
                            path,
                            revision: rev,
                        }));
                        const pageProxy = {
                            pageNumber: 1,
                            render: () => {
                                fallbackCalls += 1;
                                return { promise: Promise.resolve(), cancel() {} };
                            },
                        };
                        await paint(pageProxy, {
                            canvas,
                            viewport: createPdfPageViewport({ viewBox: [0, 0, 240, 160], scale: 2, rotation: 0 }),
                        }).promise;
                        const ctx = canvas.getContext('2d');
                        return {
                            fallbackCalls,
                            imageFetches,
                            data: Array.from(ctx.getImageData(0, 0, 480, 320).data),
                        };
                    };
                `,
                },
                format: 'iife',
                outfile: bundle,
                platform: 'browser',
                tsconfig: resolve(process.cwd(), 'tsconfig.json'),
                plugins: [
                    {
                        name: 'mock-platform-documents',
                        setup(builder) {
                            builder.onResolve({ filter: /^@app\/utils\/platformDocuments$/ }, () => ({
                                path: 'mock-platform-documents',
                                namespace: 'shared-stencil',
                            }));
                            builder.onLoad({ filter: /.*/, namespace: 'shared-stencil' }, () => ({
                                contents: 'export function getDocumentFilesCapability() { return globalThis.__sharedStencilCap; }',
                            }));
                        },
                    },
                ],
            });

            const browser = await connectOrLaunchChromium();
            try {
                const browserPage = await browser.newPage();
                await browserPage.route('http://shared-stencil.test/', (route) =>
                    route.fulfill({ contentType: 'text/html', body: '<!doctype html>' }),
                );
                await browserPage.goto('http://shared-stencil.test/');
                await browserPage.addScriptTag({ path: bundle });
                const actual = await browserPage.evaluate(
                    ({ cmds, imgs }) =>
                        (
                            Reflect.get(globalThis, 'runSharedStencilPainter') as (
                                c: unknown,
                                i: unknown,
                            ) => Promise<{ fallbackCalls: number; imageFetches: number; data: number[] }>
                        )(cmds, imgs),
                    { cmds: commands, imgs: decodedImages },
                );
                expect(actual.fallbackCalls).toBe(0);
                expect(actual.imageFetches).toBe(2);

                let maxDiff = 0;
                let redPixels = 0;
                let blackPixels = 0;
                for (let i = 0; i < tilePixels.length; i += 4) {
                    const diff = Math.max(
                        Math.abs(actual.data[i]! - tilePixels[i]!),
                        Math.abs(actual.data[i + 1]! - tilePixels[i + 1]!),
                        Math.abs(actual.data[i + 2]! - tilePixels[i + 2]!),
                    );
                    if (diff > maxDiff) {
                        maxDiff = diff;
                    }
                    if (actual.data[i]! > 180 && actual.data[i + 1]! < 60 && actual.data[i + 2]! < 60) {
                        redPixels += 1;
                    }
                    if (actual.data[i]! < 20 && actual.data[i + 1]! < 20 && actual.data[i + 2]! < 20) {
                        blackPixels += 1;
                    }
                }
                expect(redPixels).toBeGreaterThan(500);
                expect(blackPixels).toBeGreaterThan(3000);
                expect(maxDiff).toBeLessThanOrEqual(2);

                // Negative control: altering the red fill color must produce a large pixel diff against tilePixels.
                const wrongColorCommands = commands.map((entry) =>
                    entry.op === 'setFillColor' && Array.isArray(entry.rgb) && (entry.rgb[0] as number) > 150
                        ? { ...entry, rgb: [0, 180, 255] }
                        : entry,
                );
                const negative = await browserPage.evaluate(
                    ({ cmds, imgs }) =>
                        (
                            Reflect.get(globalThis, 'runSharedStencilPainter') as (
                                c: unknown,
                                i: unknown,
                            ) => Promise<{ fallbackCalls: number; imageFetches: number; data: number[] }>
                        )(cmds, imgs),
                    { cmds: wrongColorCommands, imgs: decodedImages },
                );
                let negativeMaxDiff = 0;
                for (let i = 0; i < tilePixels.length; i += 4) {
                    const diff = Math.max(
                        Math.abs(negative.data[i]! - tilePixels[i]!),
                        Math.abs(negative.data[i + 1]! - tilePixels[i + 1]!),
                        Math.abs(negative.data[i + 2]! - tilePixels[i + 2]!),
                    );
                    if (diff > negativeMaxDiff) {
                        negativeMaxDiff = diff;
                    }
                }
                expect(negativeMaxDiff).toBeGreaterThan(150);
            } finally {
                await closeChromiumBrowser(browser);
            }
        },
        BROWSER_TEST_TIMEOUT_MS,
    );

    it(
        'downsamples soft-masked images without leaking transparent RGB into painted pixels',
        async () => {
            const width = 64;
            const height = 32;
            const pageWidth = 32;
            const pageHeight = 16;
            const buildPdf = async (hiddenRgb: readonly [number, number, number], withSoftMask: boolean) => {
                const pdf = await PDFDocument.create();
                const page = pdf.addPage([pageWidth, pageHeight]);
                const rgbBytes = new Uint8Array(width * height * 3);
                const maskBytes = new Uint8Array(width * height);
                for (let y = 0; y < height; y++) {
                    for (let x = 0; x < width; x++) {
                        const i = y * width + x;
                        const isHidden = (x & 1) === 0;
                        const rgb = isHidden ? hiddenRgb : ([0, 0, 255] as const);
                        rgbBytes[i * 3] = rgb[0];
                        rgbBytes[i * 3 + 1] = rgb[1];
                        rgbBytes[i * 3 + 2] = rgb[2];
                        maskBytes[i] = isHidden ? 0 : 255;
                    }
                }
                const smaskRef = withSoftMask
                    ? pdf.context.register(
                          pdf.context.stream(deflateSync(maskBytes), {
                              Type: PDFName.of('XObject'),
                              Subtype: PDFName.of('Image'),
                              Width: PDFNumber.of(width),
                              Height: PDFNumber.of(height),
                              ColorSpace: PDFName.of('DeviceGray'),
                              BitsPerComponent: PDFNumber.of(8),
                              Filter: PDFName.of('FlateDecode'),
                          }),
                      )
                    : undefined;
                const imageRef = pdf.context.register(
                    pdf.context.stream(deflateSync(rgbBytes), {
                        Type: PDFName.of('XObject'),
                        Subtype: PDFName.of('Image'),
                        Width: PDFNumber.of(width),
                        Height: PDFNumber.of(height),
                        ColorSpace: PDFName.of('DeviceRGB'),
                        BitsPerComponent: PDFNumber.of(8),
                        Filter: PDFName.of('FlateDecode'),
                        ...(smaskRef ? { SMask: smaskRef } : {}),
                    }),
                );
                page.node.set(
                    PDFName.of('Resources'),
                    pdf.context.obj({
                        XObject: {
                            Im0: imageRef,
                        },
                    }),
                );
                page.node.set(
                    PDFName.of('Contents'),
                    pdf.context.register(pdf.context.stream(Buffer.from(`q ${pageWidth} 0 0 ${pageHeight} 0 0 cm /Im0 Do Q`))),
                );
                return new Uint8Array(await pdf.save({ useObjectStreams: false }));
            };

            const fixtures = [
                { name: 'hidden-red', bytes: await buildPdf([255, 0, 0], true) },
                { name: 'hidden-green', bytes: await buildPdf([0, 255, 0], true) },
                { name: 'opaque-red-blue', bytes: await buildPdf([255, 0, 0], false) },
            ] as const;

            const prepared = await withNodeEngineWorker(async ({ tryRunBrowserPageOpsWithWasm, createRangeBlob }) => {
                const results: Array<{ name: string; commands: Array<Record<string, unknown>>; pixels: number[]; byteLength: number }> = [];
                for (const fixture of fixtures) {
                    const rangeBlob = createRangeBlob(fixture.bytes);
                    const displayListResult = await tryRunBrowserPageOpsWithWasm('readPageDisplayList', {
                        source: rangeBlob,
                        pageNumber: 1,
                    });
                    if (!displayListResult || !('commands' in displayListResult) || !Array.isArray(displayListResult.commands)) {
                        throw new Error(`Expected display list commands for ${fixture.name}`);
                    }
                    const commands = displayListResult.commands as Array<Record<string, unknown>>;
                    const decoded = (await tryRunBrowserPageOpsWithWasm('decodePageImage', {
                        source: rangeBlob,
                        request: {
                            pageNumber: 1,
                            resource: 'Im0',
                            width,
                            height,
                            targetWidth: pageWidth,
                            targetHeight: pageHeight,
                        },
                    })) as { pixels: Uint8Array | null };
                    expect(decoded.pixels).not.toBeNull();
                    expect(decoded.pixels!.byteLength).toBe(pageWidth * pageHeight * 4);
                    results.push({
                        name: fixture.name,
                        commands,
                        pixels: Array.from(decoded.pixels!),
                        byteLength: decoded.pixels!.byteLength,
                    });
                }
                return results;
            });

            const bundle = join(temporaryDirectory, 'soft-mask-downsample-painter.js');
            await build({
                bundle: true,
                stdin: {
                    resolveDir: process.cwd(),
                    contents: `
                    import * as Vue from 'vue';
                    Object.assign(globalThis, Vue);
                    import { createPdfPagePainter } from '@app/modules/pdf-viewer/runtime/rendering/createPdfPagePainter';
                    import { recordPdfDocumentLoadedRevision } from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
                    import { createPdfPageViewport } from '@app/modules/pdf-viewer/engine/pdf-page-scale/pdfPageViewport';
                    import { requireDocumentRef } from '@contracts/documentRef';
                    import { requireDocumentRevisionToken } from '@contracts/documentRevision';

                    globalThis.runSoftMaskDownsamplePainter = async (name, cmds, rawPixels) => {
                        const docProxy = {};
                        const rev = requireDocumentRevisionToken('smask-downsample-' + name);
                        const path = requireDocumentRef('/managed/smask-' + name + '.pdf');
                        recordPdfDocumentLoadedRevision(docProxy, rev);
                        let fallbackCalls = 0;
                        let requestedTarget = null;
                        globalThis.__smaskDownsampleCap = {
                            getPdfPageDisplayList: async () => ({ commands: cmds }),
                            getPdfPageImage: async (_p, { request }) => {
                                requestedTarget = {
                                    width: request.width,
                                    height: request.height,
                                    targetWidth: request.targetWidth,
                                    targetHeight: request.targetHeight,
                                };
                                return { pixels: new Uint8Array(rawPixels) };
                            },
                        };
                        const canvas = document.createElement('canvas');
                        canvas.width = ${pageWidth};
                        canvas.height = ${pageHeight};
                        const paint = createPdfPagePainter(() => ({
                            document: docProxy,
                            source: new Blob(['PDF']),
                            path,
                            revision: rev,
                        }));
                        const pageProxy = {
                            pageNumber: 1,
                            render: () => {
                                fallbackCalls += 1;
                                return { promise: Promise.resolve(), cancel() {} };
                            },
                        };
                        await paint(pageProxy, {
                            canvas,
                            viewport: createPdfPageViewport({ viewBox: [0, 0, ${pageWidth}, ${pageHeight}], scale: 1, rotation: 0 }),
                        }).promise;
                        const data = Array.from(canvas.getContext('2d').getImageData(0, 0, ${pageWidth}, ${pageHeight}).data);
                        const idx = (3 * ${pageWidth} + 3) * 4;
                        return {
                            fallbackCalls,
                            requestedTarget,
                            pixelAt3x3: data.slice(idx, idx + 4),
                            data,
                        };
                    };
                `,
                },
                format: 'iife',
                outfile: bundle,
                platform: 'browser',
                tsconfig: resolve(process.cwd(), 'tsconfig.json'),
                plugins: [
                    {
                        name: 'mock-platform-documents',
                        setup(builder) {
                            builder.onResolve({ filter: /^@app\/utils\/platformDocuments$/ }, () => ({
                                path: 'mock-platform-documents',
                                namespace: 'smask-downsample',
                            }));
                            builder.onLoad({ filter: /.*/, namespace: 'smask-downsample' }, () => ({
                                contents: 'export function getDocumentFilesCapability() { return globalThis.__smaskDownsampleCap; }',
                            }));
                        },
                    },
                ],
            });

            const browser = await connectOrLaunchChromium();
            try {
                const browserPage = await browser.newPage();
                await browserPage.route('http://smask-downsample.test/', (route) =>
                    route.fulfill({ contentType: 'text/html', body: '<!doctype html>' }),
                );
                await browserPage.goto('http://smask-downsample.test/');
                await browserPage.addScriptTag({ path: bundle });
                const painted: Record<
                    string,
                    {
                        fallbackCalls: number;
                        requestedTarget: { width: number; height: number; targetWidth?: number; targetHeight?: number } | null;
                        pixelAt3x3: number[];
                        data: number[];
                    }
                > = {};
                for (const fixture of prepared) {
                    painted[fixture.name] = await browserPage.evaluate(
                        ({ name, cmds, rawPixels }) =>
                            (
                                Reflect.get(globalThis, 'runSoftMaskDownsamplePainter') as (
                                    n: string,
                                    c: unknown,
                                    p: number[],
                                ) => Promise<{
                                    fallbackCalls: number;
                                    requestedTarget: { width: number; height: number; targetWidth?: number; targetHeight?: number } | null;
                                    pixelAt3x3: number[];
                                    data: number[];
                                }>
                            )(name, cmds, rawPixels),
                        { name: fixture.name, cmds: fixture.commands, rawPixels: fixture.pixels },
                    );
                }
                expect(painted['hidden-red']!.fallbackCalls).toBe(0);
                expect(painted['hidden-green']!.fallbackCalls).toBe(0);
                expect(painted['opaque-red-blue']!.fallbackCalls).toBe(0);
                expect(painted['hidden-red']!.requestedTarget).toEqual({
                    width,
                    height,
                    targetWidth: pageWidth,
                    targetHeight: pageHeight,
                });
                expect(painted['hidden-red']!.pixelAt3x3).toEqual([127, 127, 255, 255]);
                expect(painted['hidden-green']!.pixelAt3x3).toEqual([127, 127, 255, 255]);
                expect(painted['hidden-red']!.data).toEqual(painted['hidden-green']!.data);
                expect(painted['opaque-red-blue']!.pixelAt3x3).toEqual([128, 0, 128, 255]);
            } finally {
                await closeChromiumBrowser(browser);
            }
        },
        BROWSER_TEST_TIMEOUT_MS,
    );
});
