<template>
    <div
        class="pdf-annotation-editor-entity pdf-annotation-editor-stamp"
        :class="{
            'is-selected': selected,
            'is-original-appearance': originalAppearance,
        }"
        :style="rectStyle"
        :data-annotation-id="entity.identity.id"
        data-annotation-kind="placed-image"
        :aria-label="t('annotations.imageLabel')"
    >
        <img
            v-if="imageUrl"
            class="pdf-annotation-editor-stamp__image"
            :src="imageUrl"
            alt=""
            draggable="false"
        />
        <UIcon
            v-else
            name="i-ph-image"
            class="pdf-annotation-editor-stamp__fallback"
        />
    </div>
</template>

<script setup lang="ts">
import type { IPlacedImageEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { annotationEditorSurfaceKey } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { BrowserLogger } from '@app/utils/browserLogger';
import type { IAnnotationMarkerRect } from '@app/types/annotations';

const { entity, selected, originalAppearance, displayRect } = defineProps<{
    entity: IPlacedImageEntity;
    selected: boolean;
    originalAppearance?: boolean;
    displayRect?: IAnnotationMarkerRect | undefined;
}>();
const { t } = useTypedI18n();
const annotationEditorSurface = inject(annotationEditorSurfaceKey, null);
const imageUrl = shallowRef<string | null>(null);
let imageLoadGeneration = 0;

async function resolveImage(targetEntity: IPlacedImageEntity) {
    const generation = ++imageLoadGeneration;
    imageUrl.value = null;
    let resolved: string | null = null;
    try {
        resolved = (await annotationEditorSurface?.resolveStampImage?.(targetEntity)) ?? null;
    } catch (error) {
        BrowserLogger.warn('pdf-annotations', 'Failed to resolve canonical stamp image', error);
    }
    if (generation === imageLoadGeneration) {
        imageUrl.value = resolved;
    }
}

watch(
    () => entity.image,
    () => {
        void resolveImage(entity);
    },
    {
        immediate: true,
        deep: true,
    },
);

onBeforeUnmount(() => {
    imageLoadGeneration += 1;
});

const rectStyle = computed(() => ({
    left: `${(displayRect ?? entity.rect).left * 100}%`,
    top: `${(displayRect ?? entity.rect).top * 100}%`,
    width: `${(displayRect ?? entity.rect).width * 100}%`,
    height: `${(displayRect ?? entity.rect).height * 100}%`,
    transform: `rotate(${entity.rotation}deg)`,
}));
</script>

<style scoped>
.pdf-annotation-editor-stamp.is-original-appearance .pdf-annotation-editor-stamp__image,
.pdf-annotation-editor-stamp.is-original-appearance .pdf-annotation-editor-stamp__fallback {
    visibility: hidden;
}
</style>
