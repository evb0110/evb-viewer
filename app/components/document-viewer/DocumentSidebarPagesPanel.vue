<template>
    <section
        class="document-sidebar-pages-panel"
        data-document-sidebar-pages-panel
    >
        <div
            class="document-sidebar-pages-panel__rail"
            :data-pdf-thumbnail-drop-target="acceptsExternalPdfDrop ? '' : undefined"
        >
            <slot />
        </div>
        <slot name="footer" />
    </section>
</template>

<script setup lang="ts">
const { acceptsExternalPdfDrop = false } = defineProps<{ acceptsExternalPdfDrop?: boolean | undefined }>();
</script>

<style scoped>
.document-sidebar-pages-panel {
    display: flex;
    width: 100%;
    height: 100%;
    min-height: 0;
    flex-direction: column;
}

.document-sidebar-pages-panel__rail {
    flex: 1 1 0;
    min-height: 0;
    overflow: hidden;
}
</style>
