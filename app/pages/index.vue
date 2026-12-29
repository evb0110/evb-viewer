<template>
    <AppShellRoot />
</template>

<script setup lang="ts">
import { AppShellRoot } from '@app/modules/workspace-shell/public/component-exports/appShellRoot';
import { isBrowserExtensionPage } from '@app/utils/isBrowserExtensionPage';
import { useWebSeo } from '@app/composables/useWebSeo';

definePageMeta({ keepalive: true });
// The extension's page is not a web page anyone finds or shares.
if (!isBrowserExtensionPage()) {
    useWebSeo();
}
</script>
