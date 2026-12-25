// @vitest-environment happy-dom
import type * as TViMockOriginalModule from '@app/modules/pdf-viewer/engine/pdf-region-capture/capturePdfRegionAsPngBlob';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, inject, nextTick, reactive, ref, watch } from 'vue';
import { usePdfRegionSnip, pdfRegionSnipKeyboardKey } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePdfRegionSnip';
import {
    capturePdfRegionAsPngBlob,
    freezePdfRegionCapture,
} from '@app/modules/pdf-viewer/engine/pdf-region-capture/capturePdfRegionAsPngBlob';
import type { ISnipPointerPayload } from '@app/modules/pdf-viewer/engine/pdfRegionDrag';
import type { IFailurePresentation } from '@app/composables/useFailureToast';

const output = vi.hoisted(() => ({
    clipboard: null as Blob | null,
    failures: [] as IFailurePresentation[],
}));
vi.mock('@app/composables/useFailureToast', () => ({
    useFailureToast: () => ({
        presentFailureToast: (failure: IFailurePresentation) => output.failures.push(failure),
        presentNoticeToast: () => {},
    }),
    isFailurePresentation: () => false,
}));
vi.mock('@app/modules/pdf-viewer/engine/pdf-region-capture/capturePdfRegionAsPngBlob', async (original) => ({
    ...(await original<typeof TViMockOriginalModule>()),
    capturePdfRegionAsPngBlob: vi.fn(),
    freezePdfRegionCapture: vi.fn(() => ({
        outputRect: {
            left: 10,
            top: 10,
            right: 40,
            bottom: 40,
        },
        fragments: [],
    })),
}));
vi.mock('@app/modules/pdf-viewer/engine/pdf-region-clipboard/writePngBlobToClipboard', () => ({
    writePngBlobToClipboard: async (blob: Blob) => {
        output.clipboard = blob;
    },
}));
function createDeferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((done) => {
        resolve = done;
    });
    return {
        promise,
        resolve,
    };
}
function createPayload(clientX: number, clientY: number): ISnipPointerPayload {
    return {
        clientX,
        clientY,
        overlayRect: {
            left: 0,
            top: 0,
            width: 100,
            height: 100,
        },
    };
}
function mountSnip(options?: { prepare?: () => void | Promise<void> }) {
    let snip!: ReturnType<typeof usePdfRegionSnip>;
    const viewerContainer = document.createElement('div');
    document.body.append(viewerContainer);
    const host = document.createElement('div');
    document.body.append(host);
    const viewState = reactive({
        viewRotation: 0 as const,
        equalizePageWidths: false,
        isActive: true,
    });
    const view = defineComponent({
        setup() {
            const controller = inject(pdfRegionSnipKeyboardKey)!;
            return () =>
                controller.state.value === 'idle'
                    ? null
                    : h(
                          'div',
                          {
                              ref: (element) => {
                                  if (element instanceof Element) {
                                      element.getBoundingClientRect = () => new DOMRect(10, 10, 30, 30);
                                  }
                                  controller.setCropTarget(element instanceof Element ? element : null);
                              },
                              role: 'status',
                          },
                          controller.state.value,
                      );
        },
    });
    const app = createApp(
        defineComponent({
            setup() {
                snip = usePdfRegionSnip({
                    viewerContainer: ref(viewerContainer),
                    document: {
                        captureFence: () => ({
                            loadToken: 1,
                            documentVersion: 1,
                            documentRevision: null,
                            openSurfaceGeneration: 1,
                        }),
                        isCurrent: () => true,
                        subscribe: () => () => {},
                        registerDisposable: () => {},
                    },
                    prepare: options?.prepare ?? (async () => {}),
                    viewState,
                });
                return () => h(view);
            },
        }),
    );
    app.mount(host);
    async function selectOnly() {
        const ready = new Promise<void>((resolve, reject) => {
            const stop = watch(
                snip.state,
                (value) => {
                    if (value === 'confirming') {
                        stop();
                        resolve();
                    } else if (value === 'idle') {
                        stop();
                        reject(new Error('Region capture ended before confirmation'));
                    }
                },
                { flush: 'sync' },
            );
        });
        snip.onPointerStart(createPayload(10, 10));
        snip.onPointerEnd(createPayload(40, 40));
        await ready;
        await nextTick();
    }
    async function selectAndConfirm() {
        await selectOnly();
        snip.handleKeyboardKey(new KeyboardEvent('keydown', { key: 'Enter' }));
    }
    return {
        app,
        snip,
        viewerContainer,
        viewState,
        selectOnly,
        selectAndConfirm,
        host,
    };
}
describe('usePdfRegionSnip', () => {
    afterEach(() => {
        vi.clearAllMocks();
        vi.mocked(freezePdfRegionCapture).mockReset();
        vi.mocked(capturePdfRegionAsPngBlob).mockReset();
        output.clipboard = null;
        output.failures.length = 0;
        document.body.replaceChildren();
    });
    it('keeps the previous clipboard image and settles false after pending capture is cancelled', async () => {
        const capture = createDeferred<NonNullable<Awaited<ReturnType<typeof capturePdfRegionAsPngBlob>>>>();
        vi.mocked(capturePdfRegionAsPngBlob).mockReturnValue(capture.promise);
        const previous = new Blob(['previous PNG'], { type: 'image/png' });
        output.clipboard = previous;
        const { app, snip, selectAndConfirm, host } = mountSnip();
        const session = snip.startCaptureSession();
        await selectAndConfirm();
        snip.cancelCapture();
        await expect(session).resolves.toBe(false);
        capture.resolve({
            blob: new Blob(['late PNG'], { type: 'image/png' }),
            outputRect: {
                left: 10,
                top: 10,
                right: 40,
                bottom: 40,
            },
        });
        await nextTick();
        await nextTick();
        expect(output.clipboard).toBe(previous);
        expect(host.textContent).not.toContain('success');
        expect(output.failures).toEqual([]);
        app.unmount();
    });

    it('invalidates an active capture plan when equalizePageWidths changes', async () => {
        const { app, snip, viewState, selectOnly } = mountSnip();
        const session = snip.startCaptureSession();
        await selectOnly();
        expect(snip.state.value).toBe('confirming');

        viewState.equalizePageWidths = true;
        await nextTick();

        expect(snip.state.value).toBe('idle');
        await expect(session).resolves.toBe(false);
        app.unmount();
    });

    it('freezes page canvases after preparation replaces a canvas in place', async () => {
        const renderLayer = document.createElement('div');
        renderLayer.className = 'page_canvas__render-layer';
        let activeCanvas = document.createElement('canvas');
        activeCanvas.width = 400;
        activeCanvas.height = 500;
        activeCanvas.getBoundingClientRect = () => new DOMRect(10, 10, 30, 30);
        renderLayer.append(activeCanvas);

        const settle = createDeferred<void>();
        const { app, snip, viewerContainer } = mountSnip({
            prepare: async () => {
                await settle.promise;
                activeCanvas.width = 0;
                activeCanvas.height = 0;
                activeCanvas.remove();
                const refined = document.createElement('canvas');
                refined.width = 800;
                refined.height = 1000;
                refined.getBoundingClientRect = () => new DOMRect(10, 10, 30, 30);
                renderLayer.append(refined);
                activeCanvas = refined;
            },
        });
        viewerContainer.getBoundingClientRect = () => new DOMRect(0, 0, 100, 100);
        viewerContainer.append(renderLayer);
        vi.mocked(freezePdfRegionCapture).mockImplementation(() => ({
            outputRect: { left: 10, top: 10, right: 40, bottom: 40 },
            fragments: [
                {
                    canvas: activeCanvas,
                    canvasRect: { left: 10, top: 10, right: 40, bottom: 40 },
                    intersection: { left: 10, top: 10, right: 40, bottom: 40 },
                },
            ],
        }));

        const hadElectronApi = Object.prototype.hasOwnProperty.call(window, 'electronAPI');
        const previousElectronApi: unknown = Reflect.get(window, 'electronAPI');
        Reflect.set(window, 'electronAPI', {});
        vi.mocked(capturePdfRegionAsPngBlob).mockImplementation(async (request) => {
            request.assertCurrent();
            return {
                blob: new Blob(['settled PNG'], { type: 'image/png' }),
                outputRect: { left: 10, top: 10, right: 40, bottom: 40 },
            };
        });
        try {
            const capturePromise = snip.captureApi.captureVisibleRegionAsPng({ left: 10, top: 10, right: 40, bottom: 40 });
            await nextTick();
            expect(snip.state.value).toBe('preparing');

            settle.resolve();
            const result = await capturePromise;
            expect(result?.blob.size).toBeGreaterThan(0);
            expect(activeCanvas.width).toBe(800);
        } finally {
            if (hadElectronApi) {
                Reflect.set(window, 'electronAPI', previousElectronApi);
            } else {
                Reflect.deleteProperty(window, 'electronAPI');
            }
            app.unmount();
        }
    });

    it('keeps capture current when a background quality refine replaces the page canvas at the same rect mid-capture', async () => {
        const renderLayer = document.createElement('div');
        renderLayer.className = 'page_canvas__render-layer';
        const previewCanvas = document.createElement('canvas');
        previewCanvas.width = 400;
        previewCanvas.height = 500;
        previewCanvas.getBoundingClientRect = () => new DOMRect(10, 10, 30, 30);
        renderLayer.append(previewCanvas);

        const { app, snip, viewerContainer } = mountSnip();
        viewerContainer.getBoundingClientRect = () => new DOMRect(0, 0, 100, 100);
        viewerContainer.append(renderLayer);
        vi.mocked(freezePdfRegionCapture).mockImplementation(() => ({
            outputRect: { left: 10, top: 10, right: 40, bottom: 40 },
            fragments: [
                {
                    canvas: previewCanvas,
                    canvasRect: { left: 10, top: 10, right: 40, bottom: 40 },
                    intersection: { left: 10, top: 10, right: 40, bottom: 40 },
                },
            ],
        }));

        const hadElectronApi = Object.prototype.hasOwnProperty.call(window, 'electronAPI');
        const previousElectronApi: unknown = Reflect.get(window, 'electronAPI');
        Reflect.set(window, 'electronAPI', {});
        vi.mocked(capturePdfRegionAsPngBlob).mockImplementation(async (request) => {
            // Simulate canvas-only-refine swapping the 1x preview canvas for a 2x canvas at the same CSS rect.
            previewCanvas.width = 0;
            previewCanvas.height = 0;
            previewCanvas.remove();
            const refined = document.createElement('canvas');
            refined.width = 800;
            refined.height = 1000;
            refined.getBoundingClientRect = () => new DOMRect(10, 10, 30, 30);
            renderLayer.append(refined);
            request.assertCurrent();
            return {
                blob: new Blob(['refined PNG'], { type: 'image/png' }),
                outputRect: { left: 10, top: 10, right: 40, bottom: 40 },
            };
        });
        try {
            const result = await snip.captureApi.captureVisibleRegionAsPng({ left: 10, top: 10, right: 40, bottom: 40 });
            expect(result?.blob.size).toBeGreaterThan(0);
        } finally {
            if (hadElectronApi) {
                Reflect.set(window, 'electronAPI', previousElectronApi);
            } else {
                Reflect.deleteProperty(window, 'electronAPI');
            }
            app.unmount();
        }
    });

    it('aborts capture if a page canvas is evicted or shifts rect mid-capture', async () => {
        const renderLayer = document.createElement('div');
        renderLayer.className = 'page_canvas__render-layer';
        const previewCanvas = document.createElement('canvas');
        previewCanvas.width = 400;
        previewCanvas.height = 500;
        previewCanvas.getBoundingClientRect = () => new DOMRect(10, 10, 30, 30);
        renderLayer.append(previewCanvas);

        const { app, snip, viewerContainer } = mountSnip();
        viewerContainer.getBoundingClientRect = () => new DOMRect(0, 0, 100, 100);
        viewerContainer.append(renderLayer);
        vi.mocked(freezePdfRegionCapture).mockImplementation(() => ({
            outputRect: { left: 10, top: 10, right: 40, bottom: 40 },
            fragments: [
                {
                    canvas: previewCanvas,
                    canvasRect: { left: 10, top: 10, right: 40, bottom: 40 },
                    intersection: { left: 10, top: 10, right: 40, bottom: 40 },
                },
            ],
        }));

        const hadElectronApi = Object.prototype.hasOwnProperty.call(window, 'electronAPI');
        const previousElectronApi: unknown = Reflect.get(window, 'electronAPI');
        Reflect.set(window, 'electronAPI', {});
        vi.mocked(capturePdfRegionAsPngBlob).mockImplementation(async (request) => {
            previewCanvas.remove();
            request.assertCurrent();
            return null;
        });
        try {
            await expect(snip.captureApi.captureVisibleRegionAsPng({ left: 10, top: 10, right: 40, bottom: 40 })).rejects.toThrow(
                'The initiating capture view changed',
            );
        } finally {
            if (hadElectronApi) {
                Reflect.set(window, 'electronAPI', previousElectronApi);
            } else {
                Reflect.deleteProperty(window, 'electronAPI');
            }
            app.unmount();
        }
    });

    it('aborts capture if the viewer scrolls while preparation is running', async () => {
        const settle = createDeferred<void>();
        const { app, snip, viewerContainer } = mountSnip({
            prepare: () => settle.promise,
        });
        viewerContainer.getBoundingClientRect = () => new DOMRect(0, 0, 100, 100);
        vi.mocked(freezePdfRegionCapture).mockImplementation(() => ({
            outputRect: { left: 10, top: 10, right: 40, bottom: 40 },
            fragments: [],
        }));

        const hadElectronApi = Object.prototype.hasOwnProperty.call(window, 'electronAPI');
        const previousElectronApi: unknown = Reflect.get(window, 'electronAPI');
        Reflect.set(window, 'electronAPI', {});
        try {
            const capturePromise = snip.captureApi.captureVisibleRegionAsPng({ left: 10, top: 10, right: 40, bottom: 40 });
            await nextTick();
            viewerContainer.scrollTop = 120;
            settle.resolve();

            await expect(capturePromise).rejects.toThrow('The initiating capture view changed');
        } finally {
            if (hadElectronApi) {
                Reflect.set(window, 'electronAPI', previousElectronApi);
            } else {
                Reflect.deleteProperty(window, 'electronAPI');
            }
            app.unmount();
        }
    });
});
