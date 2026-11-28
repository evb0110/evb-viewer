<template>
    <div
        class="zone-editor-controls"
        role="group"
        :aria-label="t('scanCleanup.zones.controlsLabel')"
    >
        <ScanCleanupSegmented
            :model-value="zoneKind"
            :items="kindItems"
            :group-label="t('scanCleanup.zones.kindLabel')"
            @update:model-value="emit('update:zoneKind', $event as TScanCleanupZoneKind)"
        />
        <p
            v-if="outputMode !== undefined && outputMode !== 'mixed'"
            class="zone-editor-message"
        >
            {{ t('scanCleanup.zones.mixedNote') }}
            <UButton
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
        <USelect
            v-if="selectedLayer !== null"
            class="zone-editor-layer"
            size="sm"
            :model-value="selectedLayer"
            :items="layerItems"
            :aria-label="t('scanCleanup.zones.advanced.layerLabel')"
            @update:model-value="updateLayer"
        />
    </div>
</template>

<script setup lang="ts">
import type {TScanCleanupOutputMode, TScanCleanupPictureZoneLayer} from '@contracts/scan-cleanup/electronApiScanCleanup';
import ScanCleanupSegmented from '@app/modules/scan-cleanup/components/ScanCleanupSegmented.vue';
import type {TScanCleanupZoneKind} from '@app/modules/scan-cleanup/geometry/zoneGeometry';

const {outputMode, selectedLayer, zoneCount, zoneKind} = defineProps<{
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
const {t} = useTypedI18n();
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

function updateLayer(value: string | number) {
    if (value === 'eraser1' || value === 'painter2' || value === 'eraser3') {
        emit('update:selectedLayer', value);
    }
}
</script>

<style scoped>
.zone-editor-controls {
    display: flex;
    flex: none;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm) var(--app-space-7xl);
    border-block-end: var(--app-hairline-height) solid var(--ui-border);
    padding: var(--app-space-sm) var(--app-space-12xl);
}

.zone-editor-message {
    display: flex;
    min-width: 0;
    flex: 1 1 16rem;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--app-space-sm);
    margin: 0;
    color: var(--ui-text-muted);
    font-size: var(--app-text-size-kicker);
}

.zone-editor-layer {
    max-width: 100%;
}
</style>
