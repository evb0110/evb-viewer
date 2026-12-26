// @vitest-environment happy-dom

import * as v from 'valibot';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, type VNode } from 'vue';
import ScanCleanupSettingsPanel from '@app/modules/scan-cleanup/components/settings/ScanCleanupSettingsPanel.vue';
import {
    scanCleanupPageFindings,
    scanCleanupPageSizeSentence,
    scanCleanupSizeReviewJumpText,
    selectScanCleanupPrincipalSizeEntry,
    type IScanCleanupPageFacts,
} from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import type { TTranslateFn } from '@i18n-app';
import { requirePageNumber } from '@contracts/pageNumbers';
import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { DEFAULT_SCAN_CLEANUP_PAGE_OVERRIDE } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import {
    SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA,
    type IScanCleanupMatchedSizeReview,
} from '@contracts/scan-cleanup/scanCleanupMatchedSizeReview';

const POINTS_PER_MM = 72 / 25.4;

function mmToPoints(mm: number) {
    return mm * POINTS_PER_MM;
}

const BaseIdentity = {
    ownerId: 'owner-1',
    documentRevision: 'rev-1',
    matchedSizeSignature: 'sig-1',
} as const;

function createMatchedSizeReview(overrides: Partial<IScanCleanupMatchedSizeReview> = {}): IScanCleanupMatchedSizeReview {
    return {
        identity: BaseIdentity,
        appliedPolicy: 'cropped-matched',
        settled: true,
        targetWidthPoints: mmToPoints(210),
        targetHeightPoints: mmToPoints(297),
        entries: [],
        totalCount: 0,
        ...overrides,
    };
}

function createSettings(overrides: Partial<IScanCleanupOptions> = {}): IScanCleanupOptions {
    return {
        preserveOriginalQuality: false,
        layoutMode: 'auto',
        readingOrder: 'ltr',
        outputMode: 'auto',
        crop: true,
        matchPageSize: false,
        pageAlignment: 'ink',
        skipBlankPages: false,
        thickness: 0,
        marginsMm: { topMm: 10, rightMm: 10, bottomMm: 10, leftMm: 10 },
        pageOverrides: {},
        ...overrides,
    };
}

function createPageFacts(overrides: Partial<IScanCleanupPageFacts> = {}): IScanCleanupPageFacts {
    return {
        classification: undefined,
        diagnostics: undefined,
        layoutConfidence: undefined,
        override: DEFAULT_SCAN_CLEANUP_PAGE_OVERRIDE,
        recommendedOutputMode: undefined,
        recommendedOutputModeConfidence: undefined,
        recommendedOutputModeReason: undefined,
        textAxis: undefined,
        ...overrides,
    };
}

const PassThroughStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () =>
            slots.default?.(),
});

const CollapsibleStub = defineComponent({
    inheritAttrs: false,
    setup:
        (_props, { slots }) =>
        () => [slots.default?.({ open: false }), slots.content?.()],
});

const EmptyStub = defineComponent({ setup: () => () => null });

const SelectStub = defineComponent({
    inheritAttrs: false,
    props: {
        wrapValue: Boolean,
    },
    setup:
        (props, { attrs }) =>
        () =>
            h('div', {
                ...attrs,
                'data-app-select': '',
                'data-wrap-value': props.wrapValue ? 'true' : 'false',
            }),
});

const CheckboxStub = defineComponent({
    props: {
        label: String,
        modelValue: Boolean,
    },
    setup: (props) => () => h('label', [h('input', { type: 'checkbox', checked: props.modelValue }), props.label]),
});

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

function mountPanel(props: Record<string, unknown>, onInspectPage?: (page: number) => void) {
    const host = document.createElement('div');
    document.body.append(host);
    const baseProps = {
        alignmentItems: [
            { value: 'ink', icon: 'i-ph-align-center-horizontal', label: 'Ink' },
            { value: 'top-center', icon: 'i-ph-align-top', label: 'Top center' },
        ],
        applyScopeItems: [],
        blankPageCount: 0,
        canRunSelection: false,
        changedSettings: [],
        contentBoxes: { mixed: false, value: {} },
        detectedSkewDegrees: undefined,
        hasDocumentOverrides: false,
        hasPageOverrides: false,
        layout: { mixed: false, value: 'auto' },
        layoutItems: [{ value: 'auto', label: 'Auto' }],
        manualSplit: { mixed: false, value: null },
        manualSkew: { mixed: false, value: undefined },
        margins: { mixed: false, value: { topMm: 10, rightMm: 10, bottomMm: 10, leftMm: 10 } },
        marginsLinked: true,
        matchedSizeReview: null,
        outputItems: [{ value: 'auto', label: 'Auto', fullLabel: 'Auto' }],
        outputModeOverride: { mixed: false, value: undefined },
        outputModeOverrideItems: [{ value: 'auto', label: 'Auto' }],
        overrideCounts: { layout: 0, margins: 0, outputMode: 0, placement: 0, rotation: 0 },
        pageFacts: null,
        pageNumber: 1,
        placementAlignment: { mixed: false, value: 'ink' },
        previewOutputMode: undefined,
        readingOrderItems: [{ value: 'ltr', label: 'LTR' }],
        rotation: { mixed: false, value: 0 },
        rotationItems: [{ value: '0', label: '0°' }],
        selectedCount: 1,
        selectionRunDisabledReason: '',
        selectionRunLabel: 'Run',
        settings: createSettings(),
        showReadingOrder: false,
        tab: 'document',
        totalPages: 10,
        onInspectPage,
        ...props,
    };
    const render = (): VNode => h(ScanCleanupSettingsPanel, baseProps as never);
    const app = createApp(defineComponent({ setup: () => render }));
    app.component('AppIcon', defineComponent({ setup: () => () => h('span') }));
    app.component('AppSelect', SelectStub);
    app.component('AppCheckbox', CheckboxStub);
    app.component('AppButton', ButtonStub);
    app.component('AppPopover', PassThroughStub);
    app.component('AppTooltip', PassThroughStub);
    app.component('AppCollapsible', CollapsibleStub);
    app.component('AppDropdownMenu', PassThroughStub);
    app.component('AppFormField', PassThroughStub);
    app.component('AppInputNumber', EmptyStub);
    app.component('AppSlider', EmptyStub);
    app.mount(host);
    cleanups.add(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

afterEach(async () => {
    for (const cleanup of cleanups) {
        cleanup();
    }
    cleanups.clear();
    await nextTick();
});

describe('SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA', () => {
    it('parses widthDriver and heightDriver cleanly', () => {
        const parsed = v.parse(SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA, {
            identity: BaseIdentity,
            appliedPolicy: 'cropped-matched',
            settled: true,
            targetWidthPoints: 500,
            targetHeightPoints: 700,
            referenceWidthPoints: 400,
            referenceHeightPoints: 600,
            widthDriver: {
                pageNumber: 3,
                half: 'left',
                widthPoints: 500,
                heightPoints: 610,
            },
            heightDriver: {
                pageNumber: 7,
                half: 'whole',
                widthPoints: 420,
                heightPoints: 700,
            },
            entries: [],
            totalCount: 0,
        });

        expect(parsed.widthDriver).toEqual({
            pageNumber: requirePageNumber(3),
            half: 'left',
            widthPoints: 500,
            heightPoints: 610,
        });
        expect(parsed.heightDriver).toEqual({
            pageNumber: requirePageNumber(7),
            half: 'whole',
            widthPoints: 420,
            heightPoints: 700,
        });
    });

    it('accepts omission of widthDriver and heightDriver', () => {
        const parsed = v.parse(SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA, {
            identity: BaseIdentity,
            appliedPolicy: 'paper-matched',
            settled: false,
            targetWidthPoints: 500,
            targetHeightPoints: 700,
            entries: [],
            totalCount: 0,
        });

        expect(parsed.widthDriver).toBeUndefined();
        expect(parsed.heightDriver).toBeUndefined();
    });

    it('accepts more than 64 entries and preserves real scalePercent values', () => {
        const entries = Array.from({ length: 75 }, (_, idx) => ({
            pageNumber: idx + 1,
            half: 'whole' as const,
            axes: 'width' as const,
            role: 'fitted-to-canvas' as const,
            widthPoints: 340,
            heightPoints: 420,
            scalePercent: 86.1,
        }));
        const parsed = v.parse(SCAN_CLEANUP_MATCHED_SIZE_REVIEW_SCHEMA, {
            identity: BaseIdentity,
            appliedPolicy: 'cropped-matched',
            settled: true,
            targetWidthPoints: 300,
            targetHeightPoints: 420,
            entries,
            totalCount: 75,
        });

        expect(parsed.entries).toHaveLength(75);
        expect(parsed.entries[74]?.scalePercent).toBe(86.1);
    });
});

describe('ScanCleanupSettingsPanel matched-size summary', () => {
    it('renders dimensions with typical size when target exceeds reference by at least 4%', () => {
        const review = createMatchedSizeReview({
            targetWidthPoints: mmToPoints(220),
            targetHeightPoints: mmToPoints(300),
            referenceWidthPoints: mmToPoints(200),
            referenceHeightPoints: mmToPoints(280),
        });
        const host = mountPanel({
            tab: 'document',
            settings: createSettings({ matchPageSize: true }),
            matchedSizeReview: review,
        });

        const summary = host.querySelector('[data-matched-size-summary]');
        const dimensions = host.querySelector('[data-matched-size-dimensions]');
        expect(summary).not.toBeNull();
        expect(dimensions?.textContent).toContain('scanCleanup.pageSize.dimensionsWithTypical');
    });

    it('renders plain dimensions without typical size when target is close to reference', () => {
        const review = createMatchedSizeReview({
            targetWidthPoints: mmToPoints(204),
            targetHeightPoints: mmToPoints(285),
            referenceWidthPoints: mmToPoints(200),
            referenceHeightPoints: mmToPoints(280),
        });
        const host = mountPanel({
            tab: 'document',
            settings: createSettings({ matchPageSize: true }),
            matchedSizeReview: review,
        });

        const dimensions = host.querySelector('[data-matched-size-dimensions]');
        expect(dimensions?.textContent).toContain('scanCleanup.pageSize.dimensions');
        expect(dimensions?.textContent).not.toContain('dimensionsWithTypical');
    });

    it('renders separate width and height driver buttons and emits inspect-page on click', () => {
        const onInspectPage = vi.fn();
        const review = createMatchedSizeReview({
            widthDriver: {
                pageNumber: requirePageNumber(4),
                half: 'left',
                widthPoints: mmToPoints(220),
                heightPoints: mmToPoints(280),
            },
            heightDriver: {
                pageNumber: requirePageNumber(9),
                half: 'whole',
                widthPoints: mmToPoints(200),
                heightPoints: mmToPoints(310),
            },
        });
        const host = mountPanel(
            {
                tab: 'document',
                settings: createSettings({ matchPageSize: true }),
                matchedSizeReview: review,
            },
            onInspectPage,
        );

        const widthButton = host.querySelector<HTMLButtonElement>('[data-matched-size-driver="width"]');
        const heightButton = host.querySelector<HTMLButtonElement>('[data-matched-size-driver="height"]');
        expect(widthButton).not.toBeNull();
        expect(heightButton).not.toBeNull();
        expect(host.querySelector('[data-matched-size-driver="both"]')).toBeNull();

        widthButton!.click();
        heightButton!.click();
        expect(onInspectPage.mock.calls).toEqual([[4], [9]]);
    });

    it('renders a single combined driver button when the same page and half drives both axes', () => {
        const onInspectPage = vi.fn();
        const review = createMatchedSizeReview({
            widthDriver: {
                pageNumber: requirePageNumber(5),
                half: 'right',
                widthPoints: mmToPoints(220),
                heightPoints: mmToPoints(310),
            },
            heightDriver: {
                pageNumber: requirePageNumber(5),
                half: 'right',
                widthPoints: mmToPoints(220),
                heightPoints: mmToPoints(310),
            },
        });
        const host = mountPanel(
            {
                tab: 'document',
                settings: createSettings({ matchPageSize: true }),
                matchedSizeReview: review,
            },
            onInspectPage,
        );

        const bothButton = host.querySelector<HTMLButtonElement>('[data-matched-size-driver="both"]');
        expect(bothButton).not.toBeNull();
        expect(host.querySelector('[data-matched-size-driver="width"]')).toBeNull();
        expect(host.querySelector('[data-matched-size-driver="height"]')).toBeNull();

        bothButton!.click();
        expect(onInspectPage).toHaveBeenCalledWith(5);
    });

    it('hides matched-size summary when matchPageSize is false or on the pages tab', () => {
        const review = createMatchedSizeReview();
        const disabledHost = mountPanel({
            tab: 'document',
            settings: createSettings({ matchPageSize: false }),
            matchedSizeReview: review,
        });
        expect(disabledHost.querySelector('[data-matched-size-summary]')).toBeNull();

        const pagesTabHost = mountPanel({
            tab: 'pages',
            settings: createSettings({ matchPageSize: true }),
            matchedSizeReview: review,
        });
        expect(pagesTabHost.querySelector('[data-matched-size-summary]')).toBeNull();
    });
});

describe('ScanCleanupSettingsPanel page output reason', () => {
    it('renders detected output mode and localized reason on a single page in auto mode', () => {
        const host = mountPanel({
            tab: 'pages',
            selectedCount: 1,
            settings: createSettings({ outputMode: 'auto' }),
            outputModeOverride: { mixed: false, value: undefined },
            pageFacts: createPageFacts({
                recommendedOutputMode: 'bw',
                recommendedOutputModeReason: 'bimodal-text',
            }),
        });

        const reason = host.querySelector('[data-page-output-reason]');
        expect(reason).not.toBeNull();
        expect(reason?.textContent).toContain('scanCleanup.output.bw');
        expect(reason?.textContent).toContain('scanCleanup.pages.diagnostics.modeReason.bimodal-text');
    });

    it('hides page output reason when page has an explicit override, document outputMode is not auto, or multiple pages are selected', () => {
        const pageFacts = createPageFacts({
            recommendedOutputMode: 'color',
            recommendedOutputModeReason: 'color-chroma',
        });

        const overrideHost = mountPanel({
            tab: 'pages',
            selectedCount: 1,
            settings: createSettings({ outputMode: 'auto' }),
            outputModeOverride: { mixed: false, value: 'grayscale' },
            pageFacts,
        });
        expect(overrideHost.querySelector('[data-page-output-reason]')).toBeNull();

        const nonAutoHost = mountPanel({
            tab: 'pages',
            selectedCount: 1,
            settings: createSettings({ outputMode: 'bw' }),
            outputModeOverride: { mixed: false, value: undefined },
            pageFacts,
        });
        expect(nonAutoHost.querySelector('[data-page-output-reason]')).toBeNull();

        const multiPageHost = mountPanel({
            tab: 'pages',
            selectedCount: 2,
            settings: createSettings({ outputMode: 'auto' }),
            outputModeOverride: { mixed: false, value: undefined },
            pageFacts,
        });
        expect(multiPageHost.querySelector('[data-page-output-reason]')).toBeNull();
    });
});

describe('ScanCleanupSettingsPanel binarization description', () => {
    it('explains every black-and-white method and wires aria-describedby and wrapping on the select', () => {
        for (const method of ['auto', 'otsu', 'sauvola', 'wolf'] as const) {
            const host = mountPanel({
                tab: 'document',
                settings: createSettings({ binarization: method }),
            });
            const note = host.querySelector('[data-binarization-description]');
            expect(note?.textContent).toBe(`scanCleanup.advanced.binarization.description.${method}`);
            expect(note?.id).toBeTruthy();

            const select = host.querySelector('[data-app-select][aria-label="scanCleanup.advanced.binarization.label"]');
            expect(select?.getAttribute('aria-describedby')).toBe(note?.id);
            expect(select?.getAttribute('data-wrap-value')).toBe('true');
        }
    });
});

describe('scan-cleanup matched-size findings and scale notices', () => {
    const mockT: TTranslateFn = (key, ...args) => {
        const params = args[0];
        if (!params || typeof params !== 'object') {
            return key;
        }
        return `${key}:${Object.entries(params)
            .map(([name, value]) => `${name}=${String(value)}`)
            .join(',')}`;
    };

    it('routes crop and height outliers to matched-size while uncut spreads stay layout-size', () => {
        const base = createPageFacts({ classification: 'single-uncut-page', layoutConfidence: 0.95 });
        const mildCrop = {
            pageNumber: requirePageNumber(10),
            half: 'whole' as const,
            axes: 'width' as const,
            role: 'fitted-to-canvas' as const,
            widthPoints: 116,
            heightPoints: 150,
            scalePercent: 86.2,
        };
        const heightOutlier = {
            pageNumber: requirePageNumber(10),
            half: 'whole' as const,
            axes: 'height' as const,
            role: 'fitted-to-canvas' as const,
            widthPoints: 100,
            heightPoints: 250,
            scalePercent: 60,
        };
        const uncutSpread = {
            pageNumber: requirePageNumber(10),
            half: 'whole' as const,
            axes: 'width' as const,
            role: 'fitted-to-canvas' as const,
            widthPoints: 200,
            heightPoints: 150,
            scalePercent: 50,
        };

        expect(scanCleanupPageFindings({ ...base, sizeReview: mildCrop })).toEqual(['matched-size']);
        expect(scanCleanupPageFindings({ ...base, sizeReview: heightOutlier })).toEqual(['matched-size']);
        expect(scanCleanupPageFindings({ ...base, sizeReview: uncutSpread })).toEqual(['layout-size']);
    });

    it('formats real scale percentages including near-100% reductions and picks the offending spread half', () => {
        const nearFull = {
            pageNumber: requirePageNumber(12),
            half: 'whole' as const,
            axes: 'width' as const,
            role: 'fitted-to-canvas' as const,
            widthPoints: 100.6,
            heightPoints: 150,
            scalePercent: 99.4,
        };
        expect(
            scanCleanupPageSizeSentence(mockT, { ...nearFull, pageNumber: requirePageNumber(4), paperFit: true, scalePercent: 66.7 }, 'de'),
        ).toBe('scanCleanup.preview.sizeReview.fittedBothPercent:page=4,percent=66,7');
        expect(scanCleanupPageSizeSentence(mockT, nearFull, 'de')).toContain('percent=99,4');
        expect(scanCleanupPageSizeSentence(mockT, nearFull)).toBe('scanCleanup.pages.size.fittedWidthPercent:percent=99.4');
        expect(
            scanCleanupSizeReviewJumpText(mockT, {
                page: 12,
                entry: nearFull,
                count: 1,
                uniqueDriver: false,
            }).message,
        ).toBe('scanCleanup.preview.sizeReview.fittedWidthPercent:page=12,percent=99.4');

        const principal = selectScanCleanupPrincipalSizeEntry(
            [
                {
                    pageNumber: requirePageNumber(4),
                    half: 'left' as const,
                    axes: 'width' as const,
                    role: 'fitted-to-canvas' as const,
                    widthPoints: 100,
                    heightPoints: 150,
                    scalePercent: 71.4,
                },
                {
                    pageNumber: requirePageNumber(4),
                    half: 'right' as const,
                    axes: 'width' as const,
                    role: 'fitted-to-canvas' as const,
                    widthPoints: 140,
                    heightPoints: 100,
                    scalePercent: 71.4,
                },
            ],
            { targetWidthPoints: 100, targetHeightPoints: 150 },
        );
        expect(principal?.half).toBe('right');
        const mixed = selectScanCleanupPrincipalSizeEntry([
            { ...nearFull, half: 'left' as const, scalePercent: 85.7 },
            { ...nearFull, half: 'right' as const, scalePercent: 64.3, paperFit: true, widthPoints: 144 },
        ]);
        if (!mixed) {
            throw new Error('Missing spread review');
        }
        const text = scanCleanupPageSizeSentence(mockT, mixed);
        expect(text).toContain('page=12 (scanCleanup.pageSize.halfLeft),percent=85.7');
        expect(text).toContain('page=12 (scanCleanup.pageSize.halfRight),percent=64.3');
        expect(scanCleanupSizeReviewJumpText(mockT, { page: 12, entry: mixed, count: 1, uniqueDriver: false }).message).toBe(text);
    });
});
