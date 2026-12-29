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
});
