<template>
    <!-- The shell owns the paper, background and shadow. Keep the measured
         opening rect available to navigation without animating the page. -->
    <div
        class="document-page-skeleton"
        aria-hidden="true"
    />
</template>

<style scoped>
.document-page-skeleton {
    position: absolute;
    inset: 0;
    pointer-events: none;
    background: inherit;
    border-radius: inherit;
}
</style>
