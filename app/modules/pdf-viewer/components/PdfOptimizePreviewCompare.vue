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
                class="min-w-32"
                :aria-label="t('optimizePdf.preview.page')"
                data-testid="optimize-pdf-preview-page"
                @update:model-value="selectPage"
            />
            <span
                v-else
                class="optimize-preview-page-label"
            >
                {{
                    draft
                        ? t('optimizePdf.preview.draftPage', {page: draft.pageNumber})
                        : t('optimizePdf.preview.pageOption', {page: pageNumber})
                }}
            </span>

            <div
                class="optimize-preview-segment"
                role="group"
                :aria-label="t('optimizePdf.preview.layout')"
            >
                <UButton
                    v-for="option in layoutOptions"
                    :key="option.value"
                    size="xs"
                    :color="layout === option.value ? 'primary' : 'neutral'"
                    :variant="layout === option.value ? 'soft' : 'ghost'"
                    :aria-pressed="layout === option.value"
                    :icon="option.icon"
                    :data-testid="`optimize-pdf-preview-layout-${option.value}`"
                    @click="layout = option.value"
                >
                    {{ option.label }}
                </UButton>
            </div>

            <div
                class="optimize-preview-segment"
                role="group"
                :aria-label="t('optimizePdf.preview.zoom')"
            >
                <UButton
                    v-for="option in zoomOptions"
                    :key="option.value"
                    size="xs"
                    :color="zoom === option.value ? 'primary' : 'neutral'"
                    :variant="zoom === option.value ? 'soft' : 'ghost'"
                    :aria-pressed="zoom === option.value"
                    :data-testid="`optimize-pdf-preview-zoom-${option.value}`"
                    @click="zoom = option.value"
                >
                    {{ option.label }}
                </UButton>
            </div>
        </div>

        <p
            v-if="draft"
            class="optimize-preview-page-label"
        >
            {{ t('optimizePdf.preview.draftSample') }}
            <template v-if="draftUsesSavedRevision"> · {{ t('optimizePdf.preview.draftSavedRevision') }} </template>
        </p>

        <div
            v-if="status === 'loading'"
            class="optimize-preview-state min-h-48"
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
            v-else-if="status === 'unavailable' || !images"
            class="optimize-preview-state min-h-48"
            data-testid="optimize-pdf-preview-unavailable"
        >
            <UIcon
                name="i-ph-image"
                class="optimize-preview-spinner"
                aria-hidden="true"
            />
            <span>{{ t('optimizePdf.preview.unavailable') }}</span>
        </div>

        <div
            v-else-if="layout === 'sideBySide'"
            class="optimize-preview-pair"
        >
            <figure class="optimize-preview-figure">
                <figcaption class="optimize-preview-caption">{{ t('optimizePdf.preview.before') }}</figcaption>
                <div
                    class="optimize-preview-stage"
                    :class="{'optimize-preview-stage-actual': zoom === 'actual'}"
                >
                    <img
                        :src="images.before"
                        :width="images.width"
                        :height="images.height"
                        :alt="t('optimizePdf.preview.beforeAlt', {page: images.pageNumber})"
                        :class="['optimize-preview-image', {'optimize-preview-image-actual': zoom === 'actual'}]"
                        data-testid="optimize-pdf-preview-before"
                    />
                </div>
            </figure>
            <figure class="optimize-preview-figure">
                <figcaption class="optimize-preview-caption">{{ t('optimizePdf.preview.after') }}</figcaption>
                <div
                    class="optimize-preview-stage"
                    :class="{'optimize-preview-stage-actual': zoom === 'actual'}"
                >
                    <img
                        :src="images.after"
                        :width="images.width"
                        :height="images.height"
                        :alt="t('optimizePdf.preview.afterAlt', {page: images.pageNumber})"
                        :class="['optimize-preview-image', {'optimize-preview-image-actual': zoom === 'actual'}]"
                        data-testid="optimize-pdf-preview-after"
                    />
                </div>
            </figure>
        </div>

        <div
            v-else
            class="optimize-preview-figure"
        >
            <div
                class="optimize-preview-segment"
                role="group"
                :aria-label="t('optimizePdf.preview.beforeAfter')"
            >
                <UButton
                    v-for="option in sideOptions"
                    :key="option.value"
                    size="xs"
                    :color="side === option.value ? 'primary' : 'neutral'"
                    :variant="side === option.value ? 'soft' : 'ghost'"
                    :aria-pressed="side === option.value"
                    :data-testid="`optimize-pdf-preview-side-${option.value}`"
                    @click="side = option.value"
                >
                    {{ option.label }}
                </UButton>
            </div>
            <div
                class="optimize-preview-stage"
                :class="{'optimize-preview-stage-actual': zoom === 'actual'}"
            >
                <img
                    :src="side === 'before' ? images.before : images.after"
                    :width="images.width"
                    :height="images.height"
                    :alt="
                        t(side === 'before' ? 'optimizePdf.preview.beforeAlt' : 'optimizePdf.preview.afterAlt', {page: images.pageNumber})
                    "
                    :class="['optimize-preview-image', {'optimize-preview-image-actual': zoom === 'actual'}]"
                    :data-testid="`optimize-pdf-preview-${side}`"
                />
            </div>
        </div>
    </div>
</template>

<script setup lang="ts">
import type {IPdfOptimizePreviewPair} from '@contracts/electronApiDocuments';
import type {IPdfOptimizeDraft} from '@app/types/pdfOptimizeDraft';
import {BrowserLogger} from '@app/utils/browserLogger';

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

const {t} = useTypedI18n();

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

const pageNumber = ref(pageNumbers[0] ?? 1);
const layout = ref<TLayout>('sideBySide');
const zoom = ref<TZoom>('fit');
const side = ref<TSide>('after');
const status = ref<'loading' | 'ready' | 'unavailable'>('loading');
const images = shallowRef<IPreviewImages | null>(null);
// Each request is a generation; a page picked meanwhile wins.
let loadGeneration = 0;

const pageItems = computed(() =>
    pageNumbers.map((page) => ({
        label: t('optimizePdf.preview.pageOption', {page}),
        value: page,
    })),
);
const layoutOptions = computed(
    () =>
        [
            {
                value: 'sideBySide',
                label: t('optimizePdf.preview.sideBySide'),
                icon: 'i-ph-square-split-horizontal',
            },
            {
                value: 'beforeAfter',
                label: t('optimizePdf.preview.beforeAfter'),
                icon: 'i-ph-arrows-clockwise',
            },
        ] satisfies Array<{
            value: TLayout;
            label: string;
            icon: string;
        }>,
);
const zoomOptions = computed(
    () =>
        [
            {
                value: 'fit',
                label: t('optimizePdf.preview.fit'),
            },
            {
                value: 'actual',
                label: t('optimizePdf.preview.actualSize'),
            },
        ] satisfies Array<{
            value: TZoom;
            label: string;
        }>,
);
const sideOptions = computed(
    () =>
        [
            {
                value: 'before',
                label: t('optimizePdf.preview.before'),
            },
            {
                value: 'after',
                label: t('optimizePdf.preview.after'),
            },
        ] satisfies Array<{
            value: TSide;
            label: string;
        }>,
);

function releaseImages() {
    const current = images.value;
    images.value = null;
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
        before: URL.createObjectURL(new Blob([before.slice()], {type: 'image/png'})),
        after: URL.createObjectURL(new Blob([after.slice()], {type: afterType})),
    };
    status.value = 'ready';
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

if (load) {
    watch(pageNumber, (page) => void loadPage(page), {immediate: true});
}
watch(
    () => draft,
    (current) => {
        if (current) {
            releaseImages();
            status.value = current.status;
            if (current.frame) {
                const {sample, jpeg} = current.frame;
                showImages(sample, sample.png, jpeg, 'image/jpeg');
            }
        }
    },
    {immediate: true, flush: 'sync'},
);

onBeforeUnmount(() => {
    loadGeneration += 1;
    releaseImages();
});
</script>

<style scoped>
.optimize-preview {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-lg);
}

.optimize-preview-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-lg);
}

.optimize-preview-page-label {
    font-size: var(--app-text-size-body-sm);
    color: var(--ui-text-muted);
}

.optimize-preview-segment {
    display: inline-flex;
    gap: var(--app-space-2xs);
    padding: var(--app-space-3xs);
    border: 1px solid var(--ui-border);
    border-radius: var(--app-radius-md);
}

.optimize-preview-state {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: var(--app-space-md);
    border: 1px dashed var(--ui-border);
    border-radius: var(--app-radius-md);
    font-size: var(--app-text-size-body-sm);
    color: var(--ui-text-muted);
}

.optimize-preview-spinner {
    width: var(--app-icon-size-sm);
    height: var(--app-icon-size-sm);
}

.optimize-preview-pair {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--app-space-lg);
}

.optimize-preview-figure {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-sm);
    min-width: 0;
    margin: 0;
}

.optimize-preview-caption {
    font-size: var(--app-text-size-kicker);
    font-weight: var(--app-font-weight-medium);
    color: var(--ui-text-muted);
}

.optimize-preview-stage {
    display: flex;
    justify-content: center;
    max-height: 50vh;
    overflow: auto;
    border: 1px solid var(--ui-border);
    border-radius: var(--app-radius-md);
    background: var(--ui-bg-muted);
}

.optimize-preview-stage-actual {
    justify-content: flex-start;
}

.optimize-preview-image {
    display: block;
    max-width: 100%;
    height: auto;
    object-fit: contain;
}

.optimize-preview-image-actual {
    max-width: none;
}
</style>
