<template>
    <!-- The page's shared PdfNoteTooltip presents this marker's tooltip. -->
    <button
        type="button"
        class="pdf-annotation-editor-entity pdf-annotation-editor-note"
        :class="{ 'is-selected': selected }"
        :style="noteStyle"
        :data-annotation-id="entity.identity.id"
        :data-stable-key="`ann:${entity.pageIndex}:${entity.identity.pdfRef ?? entity.identity.id}`"
        data-annotation-kind="note"
        data-annotation-screen-sized
        data-grace-area-trigger
        :aria-label="t('annotations.openNote')"
        @mousedown.stop
        @pointerdown.stop="emit('pointer-down', $event)"
        @click.stop="handleActivate"
        @keydown.enter.stop.prevent="emit('activate')"
        @keydown.space.stop.prevent="emit('activate')"
    >
        <AppIcon name="i-ph-chat-circle-text" />
    </button>
</template>

<script setup lang="ts">
import type { AnnotationId, INoteEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import type { IAnnotationMarkerRect } from '@app/types/annotations';

const { t } = useTypedI18n();

const { entity, selected, transientRects } = defineProps<{
    entity: INoteEntity;
    selected: boolean;
    /** Gesture geometry by entity; this marker reads only its own entry. */
    transientRects: ReadonlyMap<AnnotationId, IAnnotationMarkerRect>;
}>();
const emit = defineEmits<{
    'pointer-down': [event: PointerEvent];
    activate: [];
}>();

const noteStyle = computed(() => {
    const position = transientRects.get(entity.identity.id) ?? entity.position;
    return {
        '--annotation-note-color': entity.color ?? 'var(--app-warning)',
        left: `${(position.left + position.width / 2) * 100}%`,
        top: `${(position.top + position.height / 2) * 100}%`,
    };
});

function handleActivate(event: MouseEvent) {
    if (!event.shiftKey) {
        emit('activate');
    }
}
</script>
