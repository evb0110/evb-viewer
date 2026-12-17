<template>
    <div
        v-if="visual === 'none'"
        class="document-source-viewer__pending-frame"
        data-document-page-visual="pending"
    />
    <div
        v-if="(visual !== 'fresh' || !surface) && visual !== 'error' && !hostOwnsSkeleton"
        class="document-source-viewer__skeleton"
        data-document-page-visual="skeleton"
        aria-hidden="true"
    >
        <DocumentPageSkeleton
            :deferred="deferSkeleton"
            :content-height="contentHeight"
        />
    </div>
    <div
        v-if="visual === 'error'"
        class="document-source-viewer__error"
        data-document-page-visual="error"
        role="alert"
    >
        <span>{{ errorPresentation ? formatFailurePresentationDescription(errorPresentation, t) : errorMessage }}</span>
        <AppButton
            color="neutral"
            variant="outline"
            :label="t('common.retry')"
            @click="emit('retry')"
        />
    </div>
    <img
        v-if="surface"
        :key="surface"
        :src="surface"
        class="document-source-viewer__image"
        :class="{ 'document-page-visual--committed': visual === 'fresh' }"
        alt=""
        draggable="false"
        data-testid="document-page-source-image"
        :data-document-page-visual="visual === 'fresh' ? 'committed' : 'pending'"
        :data-page-render-generation="renderGeneration"
        :data-document-load-generation="documentLoadGeneration"
        :data-open-surface-generation="openSurfaceGeneration ?? ''"
        @load="emit('surfaceLoad', surface, $event)"
        @error="emit('surfaceError', surface, $event)"
    />
    <DocumentPageSourceSearchLayer
        v-if="visual === 'fresh' && searchResults.length > 0"
        :page-number="pageNumber"
        :entries="searchResults"
        :current-result-index="currentSearchResultIndex"
    />
</template>

<script setup lang="ts">
import { useTypedI18n } from '@app/composables/useTypedI18n';
import { formatFailurePresentationDescription, type IFailurePresentation } from '@app/composables/useFailureToast';
import type { IDocumentPageSourceSearchMatchEntry } from '@app/modules/document-viewer/page-source-renderer/resolveDocumentPageSourceSearchHighlights';
import DocumentPageSkeleton from '@app/components/document-viewer/DocumentPageSkeleton.vue';
import DocumentPageSourceSearchLayer from '@app/modules/document-viewer/page-source-renderer/DocumentPageSourceSearchLayer.vue';
import type { TDocumentPageSourceVisual } from '@app/modules/document-viewer/page-source-renderer/documentPageSourcePresentation';

const {
    contentHeight,
    currentSearchResultIndex,
    deferSkeleton = false,
    documentLoadGeneration,
    errorMessage,
    errorPresentation = null,
    hostOwnsSkeleton = false,
    openSurfaceGeneration,
    pageNumber,
    renderGeneration,
    searchResults,
    surface,
    visual,
} = defineProps<{
    contentHeight: number;
    currentSearchResultIndex: number;
    deferSkeleton?: boolean;
    documentLoadGeneration: number;
    errorMessage: string;
    errorPresentation?: IFailurePresentation | null;
    hostOwnsSkeleton?: boolean;
    openSurfaceGeneration: number | null;
    pageNumber: number;
    renderGeneration: number | '';
    searchResults: readonly IDocumentPageSourceSearchMatchEntry[];
    surface: string | null;
    visual: TDocumentPageSourceVisual;
}>();

const emit = defineEmits<{
    retry: [];
    surfaceLoad: [surface: string, event: Event];
    surfaceError: [surface: string, event: Event];
}>();

const { t } = useTypedI18n();
</script>

<style scoped>
.document-source-viewer__image {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: fill;
    visibility: hidden;
}

.document-source-viewer__image.document-page-visual--committed {
    visibility: inherit;
}

.document-source-viewer__pending-frame,
.document-source-viewer__skeleton,
.document-source-viewer__error {
    position: absolute;
    inset: 0;
    background: var(--app-document-page-bg);
    border-radius: inherit;
}

.document-source-viewer__pending-frame {
    z-index: var(--app-z-local-overlay);
}

.document-source-viewer__skeleton {
    box-shadow: none;
}

.document-source-viewer__error {
    z-index: var(--app-z-local-overlay);
    display: grid;
    place-items: center;
    padding: var(--app-document-page-error-padding);
    color: var(--app-error);
    text-align: center;
}
</style>
