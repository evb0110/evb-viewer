<template>
    <div
        class="zone-editor-controls"
        role="group"
        :aria-label="t('scanCleanup.zones.controlsLabel')"
    >
        <AppSegmentedControl
            class="zone-editor-kind"
            :model-value="zoneKind"
            :items="kindItems"
            :group-label="t('scanCleanup.zones.kindLabel')"
            @update:model-value="updateZoneKind"
        />
        <!-- The Processing pass keeps its slot while no picture zone is
             selected, so pressing an unselected zone to drag it never mounts a
             control, rewraps this bar and moves the preview under the pointer. -->
        <div
            class="zone-editor-layer"
            :class="{ 'is-reserved': selectedLayer === null }"
            :aria-hidden="selectedLayer === null ? 'true' : undefined"
            :inert="selectedLayer === null"
            data-testid="scan-cleanup-zone-layer-slot"
        >
            <AppSelect
                size="sm"
                :model-value="selectedLayer ?? 'painter2'"
                :items="layerItems"
                :aria-label="t('scanCleanup.zones.advanced.layerLabel')"
                @update:model-value="updateLayer"
            />
        </div>
        <p
            v-if="outputMode !== undefined && outputMode !== 'mixed'"
            class="zone-editor-message"
        >
            {{ t('scanCleanup.zones.mixedNote') }}
            <AppButton
                type="button"
                color="primary"
                variant="link"
                size="xs"
                :label="t('scanCleanup.zones.useMixedOutput')"
                @click="emit('use-mixed-output')"
            />
        </p>
        <p
            v-else-if="zoneCount === 0"
            class="zone-editor-message"
        >
            {{ t('scanCleanup.zones.emptyHint') }}
        </p>
    </div>
</template>

<script setup lang="ts">
import type { TScanCleanupOutputMode, TScanCleanupPictureZoneLayer } from '@contracts/scan-cleanup/electronApiScanCleanup';
import AppSegmentedControl from '@app/components/AppSegmentedControl.vue';
import type { TScanCleanupZoneKind } from '@app/modules/scan-cleanup/geometry/zoneGeometry';

const { outputMode, selectedLayer, zoneCount, zoneKind } = defineProps<{
    /** Undefined while the page's output mode is still being resolved. */
    outputMode: TScanCleanupOutputMode | undefined;
    selectedLayer: TScanCleanupPictureZoneLayer | null;
    zoneCount: number;
    zoneKind: TScanCleanupZoneKind;
}>();
const emit = defineEmits<{
    'update:selectedLayer': [value: TScanCleanupPictureZoneLayer];
    'update:zoneKind': [value: TScanCleanupZoneKind];
    'use-mixed-output': [];
}>();
const { t } = useTypedI18n();
const kindItems = computed(() => [
    {
        label: t('scanCleanup.zones.picture'),
        value: 'picture' as const,
    },
    {
        label: t('scanCleanup.zones.fill'),
        value: 'fill' as const,
    },
]);
const layerItems = computed(() =>
    (['eraser1', 'painter2', 'eraser3'] as const).map((value) => ({
        label: t(`scanCleanup.zones.advanced.layers.${value}`),
        value,
    })),
);

function updateZoneKind(value: string) {
    if (value === 'picture' || value === 'fill') {
        emit('update:zoneKind', value);
    }
}

function updateLayer(value: string | number) {
    if (selectedLayer !== null && (value === 'eraser1' || value === 'painter2' || value === 'eraser3')) {
        emit('update:selectedLayer', value);
    }
}
</script>

<style scoped>
/* Fixed grid slots: the bar's height never depends on whether a picture zone
   is selected. */
.zone-editor-controls {
    display: grid;
    flex: none;
    grid-template-areas: 'kind message layer';
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--app-space-sm) var(--app-space-7xl);
    border-block-end: var(--app-hairline-height) solid var(--app-border);
    background: var(--app-bg);
    padding: var(--app-space-sm) var(--app-space-12xl);
}

.zone-editor-kind {
    grid-area: kind;
}

.zone-editor-message {
    display: flex;
    min-width: 0;
    flex-wrap: wrap;
    grid-area: message;
    align-items: center;
    gap: var(--app-space-sm);
    margin: 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-kicker);
}

.zone-editor-layer {
    min-width: 0;
    max-width: 100%;
    grid-area: layer;
    justify-self: end;
}

.zone-editor-layer.is-reserved {
    visibility: hidden;
}

/* Stack the message below the controls once the reserved pass slot would
   squeeze the note into a narrow column; the pass slot stays reserved in row 1. */
@container (width <= 48rem) {
    .zone-editor-controls {
        grid-template-areas:
            'kind layer'
            'message message';
        grid-template-columns: auto minmax(0, 1fr);
    }
}

@container (width <= 34rem) {
    .zone-editor-controls {
        padding-inline: var(--app-space-lg);
    }
}

/* stylelint-disable-next-line media-feature-range-notation -- Match compact browser support for older Safari. */
@media (max-width: 640px), (pointer: coarse) and (max-height: 500px) {
    html[data-shell-runtime='browser'] .zone-editor-controls :deep(button) {
        min-inline-size: var(--app-compact-touch-target);
        min-block-size: var(--app-compact-touch-target);
        height: auto;
        white-space: normal;
        line-height: var(--app-line-height-text);
    }

    html[data-shell-runtime='browser'] .zone-editor-controls :deep([data-slot='label']) {
        overflow: visible;
        white-space: normal;
        text-overflow: clip;
    }
}
</style>
