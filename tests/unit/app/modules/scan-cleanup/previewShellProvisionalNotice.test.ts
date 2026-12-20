// @vitest-environment happy-dom

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, reactive, type VNode } from 'vue';
import PreviewShell from '@app/modules/scan-cleanup/components/preview/PreviewShell.vue';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IScanCleanupPreviewResult } from '@contracts/scan-cleanup/electronApiScanCleanup';

const PassThroughStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});

const EmptyStub = defineComponent({ setup: () => () => null });

const ButtonStub = defineComponent({
    props: {
        label: String,
        disabled: Boolean,
    },
    setup:
        (props, { attrs, slots }) =>
        () =>
            h('button', { ...attrs, disabled: props.disabled }, [slots.default?.(), props.label]),
});

const cleanups = new Set<() => void>();

function createPreviewResult(pageNumber = 1): IScanCleanupPreviewResult {
    return {
        pageNumber: requirePageNumber(pageNumber),
        totalPages: 116,
        rawImageData: new Uint8Array([137, 80, 78, 71]),
        rawWidthPx: 1000,
        rawHeightPx: 700,
        outputs: [
            {
                imageData: new Uint8Array([137, 80, 78, 71]),
                metadata: {
                    half: 'full',
                    outputMode: 'bw',
                    layoutClassification: 'single-uncut-page',
                    layoutConfidence: 0.95,
                    manualSkew: false,
                    sourceRegion: { xPx: 0, yPx: 0, widthPx: 1000, heightPx: 700 },
                    contentBox: { xPx: 80, yPx: 60, widthPx: 840, heightPx: 580 },
                    cropRect: { xPx: 50, yPx: 30, widthPx: 900, heightPx: 640 },
                    appliedMargins: { leftPx: 30, topPx: 30, rightPx: 30, bottomPx: 30 },
                    outputWidthPx: 500,
                    outputHeightPx: 700,
                    intrinsicRasterWidthPx: 500,
                    intrinsicRasterHeightPx: 700,
                    canvasWidthPx: 500,
                    canvasHeightPx: 700,
                    canvasPolicy: 'strict-maximum',
                    canvasOverflow: false,
                    matchedCanvasTargetWidthPx: 500,
                    matchedCanvasTargetHeightPx: 700,
                    matchedCanvasTargetWidthPoints: 400,
                    matchedCanvasTargetHeightPoints: 560,
                    matchedCanvasContentWidthPx: 440,
                    matchedCanvasContentHeightPx: 640,
                    matchedCanvasOpticalPlacement: true,
                    matchedCanvasOpticalContentLeftPx: 30,
                    matchedCanvasOpticalContentRightPx: 470,
                    matchedCanvasIntrinsicOverflowLeftPx: 0,
                    matchedCanvasIntrinsicOverflowRightPx: 0,
                    matchedCanvasIntrinsicOverflowTopPx: 0,
                    foldClipLeftPx: 0,
                    foldClipRightPx: 0,
                    placementOffsetXPx: 0,
                    placementOffsetYPx: 0,
                    forwardTransform: null,
                    cutterXPx: null,
                    inputWidthPx: 1000,
                    inputHeightPx: 700,
                    rotationDegrees: 0,
                    canvasScope: 'document',
                    resamplePasses: 0,
                    rasterScaleLimited: false,
                    warnings: [],
                },
            },
        ],
        pageMetadata: {
            layoutClassification: 'single-uncut-page',
            layoutConfidence: 0.95,
            cutterXPx: null,
            rotationDegrees: 0,
            canvasScope: 'document',
            excluded: false,
            blankOutputsSkipped: 0,
            tier1Verdict: 'single-uncut-page',
            reconciled: false,
            clusterAgreement: 1,
        },
    };
}

function mountPreviewShell(initialProps: Record<string, unknown>) {
    const state = reactive({
        result: createPreviewResult(1),
        resultCurrent: true,
        resultPresentationKey: 'key-open',
        loading: false,
        error: '',
        viewMode: 'cleaned' as const,
        matchPageSize: true,
        alignment: 'ink' as const,
        pageNumber: 1,
        totalPages: 116,
        manualSplit: null,
        readingOrder: 'ltr' as const,
        disabled: false,
        lossless: false,
        layoutDetectionComplete: false,
        layoutDetectionInterrupted: false,
        rotationDegrees: 0 as const,
        activity: null,
        activityTimeline: null,
        ...initialProps,
    });
    const host = document.createElement('div');
    document.body.append(host);
    const render = (): VNode => h(PreviewShell, state as never);
    const app = createApp(defineComponent({ setup: () => render }));
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.component('AppButton', ButtonStub);
    app.component('AppTooltip', PassThroughStub);
    app.component('AppSegmentedControl', EmptyStub);
    app.mount(host);
    cleanups.add(() => {
        app.unmount();
        host.remove();
    });
    return { host, state };
}

async function flushIncomingFrameLoad(host: HTMLElement) {
    await nextTick();
    for (const img of host.querySelectorAll<HTMLImageElement>('img.preview-cleaned-pixel-preload')) {
        img.dispatchEvent(new Event('load'));
    }
    await nextTick();
}

describe('PreviewShell provisional matched-size notice', () => {
    afterEach(() => {
        for (const cleanup of cleanups) {
            cleanup();
        }
        cleanups.clear();
        vi.restoreAllMocks();
    });

    it('clears the provisional notice during an active cleanup run once layout detection has completed', async () => {
        vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:preview-frame');
        vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});

        const { host, state } = mountPreviewShell({
            disabled: false,
            layoutDetectionComplete: false,
        });
        await flushIncomingFrameLoad(host);

        const caption = () => host.querySelector<HTMLElement>('.preview-viewport-caption');
        expect(caption()?.dataset.canvasNotice).toBe('provisional');
        expect(caption()?.textContent).toContain('scanCleanup.preview.matchedCanvasProvisional');

        // Pausing preview while detection is still incomplete keeps the notice.
        state.disabled = true;
        await nextTick();
        expect(caption()?.dataset.canvasNotice).toBe('provisional');

        // Once every page has been analyzed and the cleanup run is active, the
        // paused preview must no longer claim that analysis is incomplete.
        state.layoutDetectionComplete = true;
        await nextTick();
        expect(caption()?.dataset.canvasNotice).toBe('');
        expect(caption()?.textContent).not.toContain('scanCleanup.preview.matchedCanvasProvisional');

        // Returning to idle before a settled frame replaces the provisional one
        // keeps the provisional indicator until the settled frame arrives.
        state.disabled = false;
        await nextTick();
        expect(caption()?.dataset.canvasNotice).toBe('provisional');
    });
});
