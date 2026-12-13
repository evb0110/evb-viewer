<template>
    <div
        class="optimize-preview"
        data-testid="optimize-pdf-preview"
    >
        <div class="optimize-preview-toolbar">
            <USelectMenu
                v-if="!draft && pageItems.length > 1"
                :model-value="pageNumber"
                :items="pageItems"
                value-key="value"
                :search-input="false"
                size="xs"
                class="optimize-preview-page-select"
                :aria-label="t('optimizePdf.preview.page')"
                data-testid="optimize-pdf-preview-page"
                @update:model-value="selectPage"
            />
            <span
                v-else
                class="app-inspector-note optimize-preview-page-label"
            >
                {{
                    draft
                        ? t('optimizePdf.preview.draftPage', { page: draft.pageNumber })
                        : t('optimizePdf.preview.pageOption', { page: pageNumber })
                }}
            </span>

            <div class="optimize-preview-controls">
                <AppSegmentedControl
                    class="optimize-preview-segmented"
                    :model-value="layout"
                    :items="layoutItems"
                    :group-label="t('optimizePdf.preview.layout')"
                    @update:model-value="selectLayout"
                />

                <AppSegmentedControl
                    v-if="layout === 'beforeAfter'"
                    class="optimize-preview-segmented"
                    :model-value="side"
                    :items="sideItems"
                    :group-label="t('optimizePdf.preview.beforeAfter')"
                    @update:model-value="selectSide"
                />

                <AppSegmentedControl
                    class="optimize-preview-segmented"
                    :model-value="zoom"
                    :items="zoomItems"
                    :group-label="t('optimizePdf.preview.zoom')"
                    @update:model-value="selectZoom"
                />
            </div>
        </div>

        <p
            v-if="draft"
            class="app-inspector-note optimize-preview-note"
        >
            {{ t('optimizePdf.preview.draftSample') }}
            <template v-if="draftUsesSavedRevision"> · {{ t('optimizePdf.preview.draftSavedRevision') }} </template>
        </p>

        <!-- One stage of one size for loading, unavailable, fit and actual size; only its contents change. -->
        <div
            class="optimize-preview-stage"
            :aria-busy="status === 'loading'"
            data-testid="optimize-pdf-preview-stage"
        >
            <figure
                v-for="pane in stagePanes"
                :key="pane"
                class="optimize-preview-figure"
            >
                <figcaption
                    v-if="layout === 'sideBySide'"
                    class="app-inspector-note optimize-preview-caption"
                >
                    {{ pane === 'before' ? t('optimizePdf.preview.before') : t('optimizePdf.preview.after') }}
                </figcaption>
                <div :class="['optimize-preview-viewport', { 'optimize-preview-viewport-actual': zoom === 'actual' }]">
                    <img
                        v-if="images"
                        :src="pane === 'before' ? images.before : images.after"
                        :width="images.width"
                        :height="images.height"
                        :alt="
                            t(pane === 'before' ? 'optimizePdf.preview.beforeAlt' : 'optimizePdf.preview.afterAlt', {
                                page: images.pageNumber,
                            })
                        "
                        :class="['optimize-preview-image', { 'optimize-preview-image-actual': zoom === 'actual' }]"
                        :data-testid="`optimize-pdf-preview-${pane}`"
                    />
                </div>
            </figure>

            <div
                v-if="status === 'loading'"
                :class="['optimize-preview-state', { 'optimize-preview-state-over-image': images }]"
                data-testid="optimize-pdf-preview-loading"
            >
                <UIcon
                    name="i-ph-circle-notch"
                    class="optimize-preview-spinner animate-spin motion-reduce:animate-none"
                    aria-hidden="true"
                />
                <span>{{ t('optimizePdf.preview.loading') }}</span>
            </div>
            <div
                v-else-if="!images"
                class="optimize-preview-state"
                data-testid="optimize-pdf-preview-unavailable"
            >
                <UIcon
                    name="i-ph-image"
                    class="optimize-preview-spinner"
                    aria-hidden="true"
                />
                <span>{{ t('optimizePdf.preview.unavailable') }}</span>
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import type { IPdfOptimizePreviewPair } from '@contracts/electronApiDocuments';
import type { IPdfOptimizeDraft } from '@app/types/pdfOptimizeDraft';
import { BrowserLogger } from '@app/utils/browserLogger';

const {
    pageNumbers = [],
    load,
    draft,
    draftUsesSavedRevision,
} = defineProps<{
    /** Pages the reader may compare, first one shown first. */
    pageNumbers?: readonly number[];
    load?: (pageNumber: number) => Promise<IPdfOptimizePreviewPair | null>;
    draft?: IPdfOptimizeDraft;
    draftUsesSavedRevision?: boolean;
}>();

const { t } = useTypedI18n();

type TLayout = 'sideBySide' | 'beforeAfter';
type TZoom = 'fit' | 'actual';
type TSide = 'before' | 'after';

interface IPreviewImages {
    pageNumber: number;
    width: number;
    height: number;
    before: string;
    after: string;
}

const selectedPageNumber = ref<number | null>(null);
const pageNumber = computed<number>({
    get: () => selectedPageNumber.value ?? pageNumbers[0] ?? 1,
    set: (value) => {
        selectedPageNumber.value = value;
    },
});
const layout = ref<TLayout>('sideBySide');
const zoom = ref<TZoom>('fit');
const side = ref<TSide>('after');
const status = ref<'loading' | 'ready' | 'unavailable'>('loading');
const images = shallowRef<IPreviewImages | null>(null);
// The draft frame the images show, so a loading draft that carries it on keeps them.
let shownDraftFrame: IPdfOptimizeDraft['frame'] = null;
const stagePanes = computed<readonly TSide[]>(() => (layout.value === 'sideBySide' ? ['before', 'after'] : [side.value]));
// Each request is a generation; a page picked meanwhile wins.
let loadGeneration = 0;

const pageItems = computed(() =>
    pageNumbers.map((page) => ({
        label: t('optimizePdf.preview.pageOption', { page }),
        value: page,
    })),
);
const layoutItems = computed(() => [
    {
        value: 'sideBySide',
        label: t('optimizePdf.preview.sideBySide'),
        attrs: { 'data-testid': 'optimize-pdf-preview-layout-sideBySide' },
    },
    {
        value: 'beforeAfter',
        label: t('optimizePdf.preview.beforeAfter'),
        attrs: { 'data-testid': 'optimize-pdf-preview-layout-beforeAfter' },
    },
]);
const zoomItems = computed(() => [
    {
        value: 'fit',
        label: t('optimizePdf.preview.fit'),
        attrs: { 'data-testid': 'optimize-pdf-preview-zoom-fit' },
    },
    {
        value: 'actual',
        label: t('optimizePdf.preview.actualSize'),
        attrs: { 'data-testid': 'optimize-pdf-preview-zoom-actual' },
    },
]);
const sideItems = computed(() => [
    {
        value: 'before',
        label: t('optimizePdf.preview.before'),
        attrs: { 'data-testid': 'optimize-pdf-preview-side-before' },
    },
    {
        value: 'after',
        label: t('optimizePdf.preview.after'),
        attrs: { 'data-testid': 'optimize-pdf-preview-side-after' },
    },
]);

function selectLayout(value: string) {
    if (value === 'sideBySide' || value === 'beforeAfter') {
        layout.value = value;
    }
}

function selectZoom(value: string) {
    if (value === 'fit' || value === 'actual') {
        zoom.value = value;
    }
}

function selectSide(value: string) {
    if (value === 'before' || value === 'after') {
        side.value = value;
    }
}

function releaseImages() {
    const current = images.value;
    images.value = null;
    shownDraftFrame = null;
    if (current) {
        URL.revokeObjectURL(current.before);
        URL.revokeObjectURL(current.after);
    }
}

function showImages(
    geometry: Pick<IPreviewImages, 'pageNumber' | 'width' | 'height'>,
    before: Uint8Array,
    after: Uint8Array,
    afterType: 'image/png' | 'image/jpeg',
) {
    images.value = {
        pageNumber: geometry.pageNumber,
        width: geometry.width,
        height: geometry.height,
        before: URL.createObjectURL(new Blob([before.slice()], { type: 'image/png' })),
        after: URL.createObjectURL(new Blob([after.slice()], { type: afterType })),
    };
}

async function loadPage(page: number) {
    loadGeneration += 1;
    const generation = loadGeneration;
    releaseImages();
    status.value = 'loading';
    try {
        const pair = await load?.(page);
        if (generation !== loadGeneration) {
            return;
        }
        if (!pair) {
            status.value = 'unavailable';
            return;
        }
        showImages(pair, pair.originalPng, pair.optimizedPng, 'image/png');
        status.value = 'ready';
    } catch (error) {
        if (generation !== loadGeneration) {
            return;
        }
        BrowserLogger.warn('pdf-optimize-preview', 'Failed to render an Optimize PDF preview page', {
            pageNumber: page,
            error,
        });
        status.value = 'unavailable';
    }
}

function selectPage(value: number | undefined) {
    if (typeof value === 'number' && value !== pageNumber.value) {
        pageNumber.value = value;
    }
}

watch(
    [() => load, pageNumber],
    ([currentLoad, page]) => {
        if (currentLoad) {
            void loadPage(page);
        }
    },
    { immediate: true },
);
// A loading draft that still carries the shown frame keeps it under the
// loading indicator; one without a frame (another page, or none) clears the
// stage, which keeps its size.
watch(
    () => draft,
    (current) => {
        if (!current) {
            return;
        }
        status.value = current.status;
        if (!current.frame) {
            releaseImages();
        } else if (current.frame !== shownDraftFrame) {
            releaseImages();
            const { sample, jpeg } = current.frame;
            showImages(sample, sample.png, jpeg, 'image/jpeg');
            shownDraftFrame = current.frame;
        }
    },
    { immediate: true, flush: 'sync' },
);

onBeforeUnmount(() => {
    loadGeneration += 1;
    releaseImages();
});
</script>

<style lang="scss" scoped>
.optimize-preview {
    container-type: inline-size;
    display: flex;
    flex-direction: column;
    gap: var(--app-space-3xl);
    min-inline-size: 0;
}

.optimize-preview-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--app-space-3xl);
    min-inline-size: 0;
}

.optimize-preview-page-select {
    min-inline-size: var(--app-start-search-min-width);
}

.optimize-preview-page-label {
    font-size: var(--app-text-size-kicker);
    font-variant-numeric: tabular-nums;
    color: var(--ui-text-muted);
}

.optimize-preview-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-3xl);
    min-inline-size: 0;
    max-inline-size: 100%;
}

.optimize-preview-segmented {
    display: flex;
    flex: 0 1 auto;
    max-inline-size: 100%;
}

.optimize-preview-segmented :deep(.app-segmented-option) {
    flex: 1 1 auto;
    white-space: nowrap;
}

.optimize-preview-note {
    margin: 0;
    font-size: var(--app-text-size-kicker);
    color: var(--ui-text-muted);
}

.optimize-preview-state {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-md);
    font-size: var(--app-text-size-body-sm);
    color: var(--ui-text-muted);
}

.optimize-preview-state-over-image {
    background: color-mix(in srgb, var(--ui-bg) 60%, transparent);
    color: var(--ui-text);
}

.optimize-preview-spinner {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
}

/* The stage's size depends only on the dialog's width and the window's height. */
.optimize-preview-stage {
    position: relative;
    display: grid;
    grid-auto-columns: minmax(0, 1fr);
    grid-auto-flow: column;
    gap: var(--app-space-9xl);
    block-size: clamp(12rem, 45vh, 28rem);
    padding: var(--app-space-9xl);
    border-radius: var(--app-control-radius);
    background: var(--ui-bg-muted);
}

.optimize-preview-figure {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    min-width: 0;
    min-height: 0;
    margin: 0;
}

.optimize-preview-caption {
    text-align: center;
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    color: var(--ui-text-muted);
}

.optimize-preview-viewport {
    display: flex;
    flex: 1;
    align-items: center;
    justify-content: center;
    min-height: 0;
    overflow: auto;
}

.optimize-preview-viewport-actual {
    align-items: flex-start;
    justify-content: flex-start;
}

.optimize-preview-image {
    display: block;
    max-width: 100%;
    max-height: 100%;
    width: auto;
    height: auto;
    object-fit: contain;
}

.optimize-preview-image-actual {
    max-width: none;
    max-height: none;
}

@container (max-width: 24rem) {
    .optimize-preview-controls {
        inline-size: 100%;
    }

    .optimize-preview-segmented {
        flex: 1 1 auto;
    }

    .optimize-preview-segmented :deep(.app-segmented-option) {
        white-space: normal;
        overflow-wrap: break-word;
    }
}

@media (forced-colors: active) {
    .optimize-preview-stage {
        border: var(--app-hairline-height) solid currentcolor;
    }
}
</style>
