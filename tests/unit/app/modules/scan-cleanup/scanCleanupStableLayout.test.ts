// @vitest-environment happy-dom

import type * as TViMockOriginalModule from '@app/composables/useTypedI18n';

import { afterEach, describe, expect, it, vi } from 'vitest';
import { createApp, defineComponent, h, nextTick, ref, type Component } from 'vue';
import { requirePageNumber } from '@contracts/pageNumbers';
import { LOCALE_MESSAGES } from '@i18n-app';
import { createScanCleanupPageOverride } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import type { IScanCleanupPageFacts } from '@app/modules/scan-cleanup/runtime/describeScanCleanupPage';
import type { IScanCleanupActivity } from '@app/modules/scan-cleanup/runtime/resolveScanCleanupActivity';
import ScanCleanupActivityMeter from '@app/modules/scan-cleanup/components/ScanCleanupActivityMeter.vue';
import ScanCleanupToolbar from '@app/modules/scan-cleanup/components/ScanCleanupToolbar.vue';
import ZoneEditorControls from '@app/modules/scan-cleanup/components/preview/ZoneEditorControls.vue';
import ScanCleanupPageFindings from '@app/modules/scan-cleanup/components/settings/ScanCleanupPageFindings.vue';
import ScanCleanupSettingLabel from '@app/modules/scan-cleanup/components/settings/ScanCleanupSettingLabel.vue';

const translations: Record<string, string> = {
    'common.cancel': 'Cancel',
    'androidShell.foregroundJobHint': LOCALE_MESSAGES.en.androidShell.foregroundJobHint,
    'scanCleanup.activity.rechecked': '{count} pages re-checked',
    'scanCleanup.activity.elapsed': '{time} elapsed',
    'scanCleanup.activity.etaMinutes': 'about {minutes} min left',
    'scanCleanup.activity.etaSeconds': 'about {seconds} s left',
    'scanCleanup.activity.detail.detect': 'Detecting page layout',
    'scanCleanup.activity.cleanupQueued': 'Cleanup queued',
    'scanCleanup.runCount': '{completed} of {total} pages',
    'scanCleanup.runStatus': '{phase} · {counter}',
    'scanCleanup.otherDocumentRun.label': 'Running in {document}',
    'scanCleanup.otherDocumentRun.show': 'Show',
    'scanCleanup.otherDocumentRun.showLabel': 'Show the cleanup of {document}',
    'scanCleanup.otherDocumentRun.cancelLabel': 'Cancel the cleanup of {document}',
    'scanCleanup.canceling': 'Canceling…',
    'scanCleanup.pages.classification.spread': 'Spread',
    'scanCleanup.pages.lowConfidenceHint':
        'Detected as "{classification}" with low layout confidence — check this page and set its layout manually if wrong.',
    'scanCleanup.pages.textAxisHint': 'Text appears sideways — set rotation (90° or 270°).',
    'scanCleanup.pages.size.fittedWidth': 'This page was scaled down to fit the matched width.',
    'scanCleanup.pages.size.setsWidth': "This page's crop sets the matched width.",
    'scanCleanup.pages.findingSummary.checkLayout': 'Check layout',
    'scanCleanup.pages.findingSummary.checkRotation': 'Check rotation',
    'scanCleanup.pages.findingSummary.checkCrop': 'Check crop',
    'scanCleanup.pages.findingSummary.pageReduced': 'Page reduced',
};

const isAndroidAppMock = vi.hoisted(() => vi.fn(() => false));
vi.mock('@app/utils/platform', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@app/utils/platform')>()),
    isInstalledAndroidApp: isAndroidAppMock,
}));

vi.mock('@app/composables/useTypedI18n', async (importOriginal) => ({
    ...(await importOriginal<typeof TViMockOriginalModule>()),
    useTypedI18n: () => ({
        t: (key: string, parameters?: Record<string, string | number>) =>
            Object.entries(parameters ?? {}).reduce(
                (value, [parameter, replacement]) => value.replace(`{${parameter}}`, String(replacement)),
                translations[key] ?? key,
            ),
    }),
}));

const ButtonStub = defineComponent({
    inheritAttrs: false,
    props: {
        disabled: Boolean,
        label: {
            type: String,
            default: '',
        },
    },
    setup:
        (props, { attrs }) =>
        () =>
            h('button', { ...attrs, disabled: props.disabled }, props.label),
});
const SelectStub = defineComponent({
    inheritAttrs: false,
    props: { modelValue: { type: String, default: '' } },
    emits: ['update:modelValue'],
    setup:
        (props, { attrs, emit }) =>
        () =>
            h('select', {
                ...attrs,
                'data-select': '',
                value: props.modelValue,
                onChange: (event: Event) => emit('update:modelValue', (event.target as HTMLSelectElement).value),
            }),
});
const TooltipStub = defineComponent({
    props: {
        text: {
            type: String,
            default: '',
        },
        usefulness: {
            type: String,
            default: 'auto',
        },
    },
    setup:
        (props, { slots }) =>
        () =>
            h('span', { 'data-tooltip-text': props.text, 'data-tooltip-usefulness': props.usefulness }, slots.default?.()),
});
const SlotStub = defineComponent({
    setup:
        (_props, { slots }) =>
        () =>
            h('span', [slots.default?.(), slots.content?.(), slots.body?.()]),
});
const IconStub = defineComponent({ setup: () => () => h('span', { 'data-ui-icon': '' }) });

const unmounts = new Set<() => void>();
afterEach(() => {
    unmounts.forEach((unmount) => unmount());
    unmounts.clear();
    isAndroidAppMock.mockReturnValue(false);
});

function mount(component: Component) {
    const host = document.createElement('div');
    document.body.append(host);
    const app = createApp(component);
    app.component('AppTooltip', TooltipStub);
    app.component('AppButton', ButtonStub);
    app.component('AppIcon', IconStub);
    app.component('AppPopover', SlotStub);
    app.component('AppModal', SlotStub);
    app.component('AppSelect', SelectStub);
    app.mount(host);
    unmounts.add(() => {
        app.unmount();
        host.remove();
    });
    return host;
}

describe('Scan cleanup stable layout', () => {
    it('keeps the Processing pass slot in the zone toolbar whether or not a picture zone is selected (UI-24)', async () => {
        const selectedLayer = ref<'painter2' | 'eraser1' | null>(null);
        const update = vi.fn();
        const host = mount(
            defineComponent({
                setup: () => () =>
                    h(ZoneEditorControls, {
                        outputMode: 'mixed',
                        selectedLayer: selectedLayer.value,
                        zoneCount: 1,
                        zoneKind: 'picture',
                        'onUpdate:selectedLayer': update,
                    }),
            }),
        );
        const slot = () => host.querySelector<HTMLElement>('[data-testid="scan-cleanup-zone-layer-slot"]')!;
        const children = () => [...host.querySelector('.zone-editor-controls')!.children];

        const unselected = children();
        expect(slot().querySelector('[data-select]')).not.toBeNull();
        expect(slot().classList.contains('is-reserved')).toBe(true);
        expect(slot().getAttribute('aria-hidden')).toBe('true');
        expect(slot().inert).toBe(true);
        // A reserved select never writes a layer onto a zone nobody selected.
        slot().querySelector('select')!.dispatchEvent(new Event('change'));
        expect(update).not.toHaveBeenCalled();

        selectedLayer.value = 'painter2';
        await nextTick();
        // Selecting a zone mounts and unmounts nothing in the bar.
        expect(children()).toHaveLength(unselected.length);
        children().forEach((child, index) => expect(child).toBe(unselected[index]));
        expect(slot().classList.contains('is-reserved')).toBe(false);
        expect(slot().hasAttribute('aria-hidden')).toBe(false);
        expect(slot().inert).toBe(false);
    });

    it('gives Reset a fixed slot before Link, so an override never moves Link (UI-60)', async () => {
        const overridden = ref(false);
        const host = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupSettingLabel, { control: 'margins', label: 'Margins', overridden: overridden.value }, () =>
                        h('button', { 'data-margins-link': '' }),
                    ),
            }),
        );
        const affordances = () => [...host.querySelector('.scan-cleanup-setting-label-affordances')!.children];

        expect(
            affordances().map((element) => element.hasAttribute('data-reset-slot') || element.hasAttribute('data-margins-link')),
        ).toEqual([true, true]);
        expect(affordances().at(-1)!.hasAttribute('data-margins-link')).toBe(true);
        expect(host.querySelector('[data-reset-override]')).toBeNull();
        expect(host.querySelector('[data-reset-slot]')!.getAttribute('aria-hidden')).toBe('true');

        overridden.value = true;
        await nextTick();
        expect(affordances()).toHaveLength(2);
        expect(affordances()[0]!.querySelector('[data-reset-override="margins"]')).not.toBeNull();
        expect(affordances().at(-1)!.hasAttribute('data-margins-link')).toBe(true);
    });

    it('reserves no Reset slot on a label that cannot carry an override', () => {
        const host = mount(defineComponent({ setup: () => () => h(ScanCleanupSettingLabel, { label: 'Reading order' }) }));
        expect(host.querySelector('[data-reset-slot]')).toBeNull();
    });

    describe('page findings (UI-64)', () => {
        const facts = (sideways: boolean): IScanCleanupPageFacts => ({
            classification: 'two-page-spread',
            diagnostics: undefined,
            layoutConfidence: 0.4,
            override: createScanCleanupPageOverride(),
            recommendedOutputMode: undefined,
            recommendedOutputModeConfidence: undefined,
            recommendedOutputModeReason: undefined,
            textAxis: sideways ? { sideways: true, confidence: 0.98 } : undefined,
        });

        function mountFindings(pageFacts: IScanCleanupPageFacts | (() => IScanCleanupPageFacts), pageNumber = ref(1)) {
            return mount(
                defineComponent({
                    setup: () => () =>
                        h(ScanCleanupPageFindings, {
                            facts: typeof pageFacts === 'function' ? pageFacts() : pageFacts,
                            pageNumber: pageNumber.value,
                            part: 'hints',
                        }),
                }),
            );
        }

        it('summarizes late findings on one line and opens their answers on click', async () => {
            const sideways = ref(false);
            const pageNumber = ref(1);
            const host = mountFindings(() => facts(sideways.value), pageNumber);
            const summary = () => host.querySelector<HTMLButtonElement>('[data-page-findings-summary]');

            expect(host.querySelector('[data-page-findings="1"]')).not.toBeNull();
            expect(summary()!.getAttribute('aria-expanded')).toBe('false');
            expect(summary()!.querySelector('.scan-cleanup-page-findings-summary-text')?.textContent).toBe('Check layout');
            const descriptionId = summary()!.getAttribute('aria-describedby');
            expect(descriptionId).toBeTruthy();
            expect(document.getElementById(descriptionId!)?.textContent).toContain('low layout confidence');
            expect(host.querySelector('[data-page-finding]')).toBeNull();
            expect(host.querySelector('[data-page-finding-action]')).toBeNull();

            // A second finding arriving later joins the same line.
            sideways.value = true;
            await nextTick();
            expect(summary()!.querySelector('.scan-cleanup-page-findings-summary-text')?.textContent).toBe('Check layout');
            expect(summary()!.textContent).toContain('+1');
            expect(document.getElementById(descriptionId!)?.textContent).toContain('Text appears sideways');
            expect(host.querySelector('[data-page-finding]')).toBeNull();

            summary()!.click();
            await nextTick();
            expect(summary()!.getAttribute('aria-expanded')).toBe('true');
            expect([...host.querySelectorAll<HTMLElement>('[data-page-finding]')].map((card) => card.dataset.pageFinding)).toEqual([
                'low-confidence-layout',
                'sideways-text',
            ]);
            expect(host.querySelector('[data-page-finding-action="rotate-left"]')).not.toBeNull();

            // Another page opens summarized again.
            pageNumber.value = 2;
            await nextTick();
            expect(host.querySelector('[data-page-finding]')).toBeNull();
        });

        it('opens the answers when the review jump focuses the findings', async () => {
            const host = mountFindings(facts(true));
            host.querySelector<HTMLElement>('[data-page-findings="1"]')!.focus();
            await nextTick();
            expect(host.querySelector('[data-page-findings-summary]')!.getAttribute('aria-expanded')).toBe('true');
            expect(host.querySelectorAll('[data-page-finding]')).toHaveLength(2);
        });

        it('keeps the summary line reserved on a page with no findings', () => {
            const host = mountFindings({ ...facts(false), layoutConfidence: 0.99 });
            const root = host.querySelector('[data-page-findings="1"]');
            expect(root).not.toBeNull();
            expect(root!.querySelector('[data-page-findings-summary]')).toBeNull();
            expect(root!.querySelector('.scan-cleanup-page-findings-summary.is-empty')?.getAttribute('aria-hidden')).toBe('true');
        });

        it.each([
            [
                'matched-size fitted-to-canvas',
                {
                    ...facts(false),
                    layoutConfidence: 0.99,
                    sizeReview: {
                        axes: 'width',
                        half: 'left',
                        heightPoints: 600,
                        pageNumber: requirePageNumber(1),
                        role: 'fitted-to-canvas',
                        widthPoints: 500,
                    },
                } satisfies IScanCleanupPageFacts,
                'Page reduced',
                'This page was scaled down to fit the matched width.',
            ],
            [
                'matched-size sets-size',
                {
                    ...facts(false),
                    layoutConfidence: 0.99,
                    sizeReview: {
                        axes: 'width',
                        half: 'left',
                        heightPoints: 600,
                        pageNumber: requirePageNumber(1),
                        role: 'sets-size',
                        widthPoints: 500,
                    },
                } satisfies IScanCleanupPageFacts,
                'Check crop',
                "This page's crop sets the matched width.",
            ],
            [
                'sideways-text',
                {
                    ...facts(true),
                    layoutConfidence: 0.99,
                } satisfies IScanCleanupPageFacts,
                'Check rotation',
                'Text appears sideways — set rotation (90° or 270°).',
            ],
        ] as const)('shows a concise topic with full screen-reader description for %s', (_label, pageFacts, topic, fullText) => {
            const host = mountFindings(pageFacts);
            const summary = host.querySelector<HTMLButtonElement>('[data-page-findings-summary]')!;
            expect(summary.querySelector('.scan-cleanup-page-findings-summary-text')?.textContent).toBe(topic);
            const descriptionId = summary.getAttribute('aria-describedby');
            expect(descriptionId).toBeTruthy();
            expect(document.getElementById(descriptionId!)?.textContent).toBe(fullText);
        });
    });

    it.each([true, false])('shows the foreground hint for cleanup but not automatic analysis (%s)', async (installed) => {
        isAndroidAppMock.mockReturnValue(installed);
        const activity = ref<IScanCleanupActivity>({
            run: false,
            queuedRun: false,
            phase: 'analyze',
            step: 'detect',
            detail: 'detect',
            count: null,
            fraction: null,
            steps: [],
        });
        const host = mount(
            defineComponent({ setup: () => () => h(ScanCleanupActivityMeter, { activity: activity.value, compact: true }) }),
        );
        const hint = LOCALE_MESSAGES.en.androidShell.foregroundJobHint;
        const details = host.querySelector('.scan-cleanup-activity-details')!;
        expect(details.textContent).not.toContain(hint);

        activity.value = { ...activity.value, run: true, queuedRun: true };
        await nextTick();
        expect(details.textContent).not.toContain(hint);

        activity.value = { ...activity.value, queuedRun: false, phase: 'clean', step: 'clean', detail: 'rendering' };
        await nextTick();
        expect(details.textContent?.includes(hint)).toBe(installed);
        expect(host.querySelector('[role="status"]')?.textContent).not.toContain(hint);
    });

    it('reserves the re-check count width from the job page bound (UI-63)', () => {
        const activity: IScanCleanupActivity = {
            run: false,
            queuedRun: false,
            phase: 'analyze',
            step: 'compare',
            detail: 'compare',
            count: { completed: 3, bound: 148 },
            fraction: null,
            steps: [],
        };
        const host = mount(defineComponent({ setup: () => () => h(ScanCleanupActivityMeter, { activity }) }));
        const count = host.querySelector('.scan-cleanup-activity-count')!;
        expect(count.querySelector('.scan-cleanup-stable-width-sizer')!.textContent).toBe('148 pages re-checked');
        expect(count.querySelector('.scan-cleanup-stable-width-value')!.textContent).toBe('3 pages re-checked');
    });

    it('reserves only elapsed clock width until ETA arrives, aligns time to the end, and attaches an overflow tooltip', async () => {
        const activity = ref<IScanCleanupActivity>({
            run: true,
            queuedRun: true,
            phase: 'analyze',
            step: 'detect',
            detail: 'detect',
            count: { completed: 26, total: 120 },
            fraction: 26 / 120,
            steps: [],
        });
        const host = mount(defineComponent({ setup: () => () => h(ScanCleanupActivityMeter, { activity: activity.value }) }));
        const time = () => host.querySelector('.scan-cleanup-activity-time')!;
        expect(time().classList.contains('is-align-end')).toBe(true);
        expect(time().querySelector('.scan-cleanup-stable-width-sizer')!.textContent).toBe('88:88 elapsed');
        const tooltip = host.querySelector<HTMLElement>('[data-tooltip-usefulness]')!;
        expect(tooltip.dataset.tooltipUsefulness).toBe('overflow');
        expect(tooltip.dataset.tooltipText).toContain('Detecting page layout · 26 of 120 pages');
        expect(tooltip.dataset.tooltipText).toContain('Cleanup queued');

        activity.value = { ...activity.value, etaSeconds: 125 };
        await nextTick();
        expect(time().querySelector('.scan-cleanup-stable-width-sizer')!.textContent).toBe('88:88 · about 99 min left');

        activity.value = { ...activity.value, etaSeconds: 6500 };
        await nextTick();
        expect(time().querySelector('.scan-cleanup-stable-width-sizer')!.textContent).toBe('88:88 · about 999 min left');
    });

    it("names another document's run with Show and Cancel instead of a dead end (JOB-11)", async () => {
        const show = vi.fn();
        const cancelOther = vi.fn();
        const otherDocumentRun = ref({
            cancelable: true,
            canceling: false,
            documentName: 'Ledger 1898.pdf',
            finishing: false,
            showable: true,
        });
        const host = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupToolbar, {
                        canRun: false,
                        cancelRequested: false,
                        detectionCancelRequested: false,
                        detectionError: '',
                        isDetecting: false,
                        isRunning: false,
                        outputEstimate: '',
                        runLabel: 'Clean up',
                        runDisabledReason: 'Another document is being cleaned up.',
                        otherDocumentRun: otherDocumentRun.value,
                        onShowOtherDocumentRun: show,
                        onCancelOtherDocumentRun: cancelOther,
                    }),
            }),
        );
        const notice = host.querySelector<HTMLElement>('[data-other-document-run]')!;
        expect(notice.textContent).toContain('Running in Ledger 1898.pdf');
        expect(host.querySelector('[data-run-disabled-reason]')).toBeNull();

        notice.querySelector<HTMLButtonElement>('[data-other-document-run-show]')!.click();
        expect(show).toHaveBeenCalledOnce();
        const cancel = () => notice.querySelector<HTMLButtonElement>('[data-other-document-run-cancel]')!;
        expect(cancel().getAttribute('aria-label')).toBe('Cancel the cleanup of Ledger 1898.pdf');
        cancel().click();
        expect(cancelOther).toHaveBeenCalledOnce();

        otherDocumentRun.value = { ...otherDocumentRun.value, canceling: true };
        await nextTick();
        expect(cancel().disabled).toBe(true);
        expect(cancel().textContent).toBe('Canceling…');

        otherDocumentRun.value = { ...otherDocumentRun.value, canceling: false, showable: false };
        await nextTick();
        expect(notice.querySelector('[data-other-document-run-show]')).toBeNull();
        expect(cancel().disabled).toBe(false);
    });

    it('keeps another document run cancelable even when this view has an analysis error (JOB-11)', async () => {
        const show = vi.fn();
        const cancelOther = vi.fn();
        const otherDocumentRun = ref<{
            cancelable: boolean;
            canceling: boolean;
            documentName: string;
            finishing: boolean;
            showable: boolean;
        } | null>({
            cancelable: true,
            canceling: false,
            documentName: 'Closed Book.pdf',
            finishing: false,
            showable: false,
        });
        const host = mount(
            defineComponent({
                setup: () => () =>
                    h(ScanCleanupToolbar, {
                        canRun: false,
                        cancelRequested: false,
                        detectionCancelRequested: false,
                        detectionError: 'Analysis failed on page 3',
                        isDetecting: false,
                        isRunning: false,
                        outputEstimate: '',
                        runLabel: 'Clean up',
                        runDisabledReason: 'Another document is being cleaned up.',
                        otherDocumentRun: otherDocumentRun.value,
                        onShowOtherDocumentRun: show,
                        onCancelOtherDocumentRun: cancelOther,
                    }),
            }),
        );

        const notice = () => host.querySelector<HTMLElement>('[data-other-document-run]');
        expect(notice()?.textContent).toContain('Running in Closed Book.pdf');
        expect(notice()?.querySelector('[data-other-document-run-show]')).toBeNull();
        notice()!.querySelector<HTMLButtonElement>('[data-other-document-run-cancel]')!.click();
        expect(cancelOther).toHaveBeenCalledOnce();

        otherDocumentRun.value = { ...otherDocumentRun.value!, showable: true };
        await nextTick();
        notice()!.querySelector<HTMLButtonElement>('[data-other-document-run-show]')!.click();
        expect(show).toHaveBeenCalledOnce();

        otherDocumentRun.value = null;
        await nextTick();
        expect(notice()).toBeNull();
        expect(host.querySelector('.scan-cleanup-toolbar-error')?.textContent).toBe('Analysis failed on page 3');
    });
});
