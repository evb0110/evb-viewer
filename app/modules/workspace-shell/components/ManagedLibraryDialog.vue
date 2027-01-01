<template>
    <AppModal
        open
        :title="t('localPdf.library')"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :dismissible="!busy"
        :close="{ disabled: busy }"
        close-class="library-touch-button"
        @update:open="dismiss"
    >
        <template #description>
            <span class="app-visually-hidden">{{ t('localPdf.description') }}</span>
        </template>
        <template #body>
            <div
                class="library-body"
                :aria-busy="busy"
            >
                <p class="library-text">{{ t('localPdf.description') }}</p>
                <p
                    v-if="files === null && busy"
                    role="status"
                    >{{ t('common.loading') }}</p
                >
                <p
                    v-else-if="files?.length === 0"
                    role="status"
                    >{{ t('localPdf.empty') }}</p
                >
                <ul
                    v-else-if="files"
                    class="library-list"
                >
                    <li
                        v-for="file in files"
                        :key="file.ref"
                        class="library-row"
                    >
                        <button
                            type="button"
                            data-library-document
                            class="library-document"
                            :aria-label="t('localPdf.open', { name: file.name })"
                            :disabled="busy"
                            @click="openDocument(file)"
                        >
                            <bdi class="library-document-name">{{ file.name }}</bdi>
                            <span class="library-document-size">{{ formatBytes(file.size, { t, locale }) }}</span>
                        </button>
                        <AppDropdownMenu
                            :items="fileActions(file)"
                            :open="menuRef === file.ref"
                            content-class="library-menu"
                            @update:open="menuRef = $event ? file.ref : null"
                        >
                            <AppButton
                                data-library-more
                                icon="i-ph-dots-three"
                                color="neutral"
                                variant="ghost"
                                :aria-label="t('localPdf.more', { name: file.name })"
                                :disabled="busy"
                                class="library-touch-button"
                            />
                        </AppDropdownMenu>
                    </li>
                </ul>
            </div>
        </template>

        <template #footer>
            <p
                v-if="errorKey"
                role="alert"
                class="library-error"
                >{{ t(errorKey) }}</p
            >
            <AppButton
                v-if="files === null"
                class="library-touch-button"
                :disabled="busy"
                :label="t('common.retry')"
                @click="load"
            />
            <AppButton
                v-else
                data-library-import
                icon="i-ph-file-plus"
                :label="t('localPdf.import')"
                :disabled="busy"
                class="library-touch-button library-wrap-button"
                @click="importPdf"
            />
        </template>
    </AppModal>
    <AppModal
        :open="!!deleting"
        :title="t('localPdf.deleteTitle')"
        :dismissible="!busy"
        :close="false"
        @update:open="cancelDelete"
    >
        <template #description
            ><span class="app-visually-hidden">{{ deleting?.name }}. {{ t('localPdf.deleteDescription') }}</span></template
        >
        <template #body>
            <bdi class="library-document-name library-delete-name">{{ deleting?.name }}</bdi>
            <p class="library-text library-delete-text">{{ t('localPdf.deleteDescription') }}</p>
        </template>
        <template #footer>
            <AppButton
                :label="t('common.cancel')"
                class="library-touch-button"
                color="neutral"
                variant="outline"
                :disabled="busy"
                @click="cancelDelete"
            />
            <AppButton
                data-library-confirm
                :label="t('annotations.delete')"
                class="library-touch-button"
                color="error"
                :loading="busy"
                @click="confirmDelete"
            />
        </template>
    </AppModal>
</template>

<script setup lang="ts">
import type { IAppMenuItem } from '@app/types/controls';
import type { TTranslationKey } from '@i18n-app';
import type { IManagedDocuments, IManagedPdf } from '@app/utils/managedDocuments';
import { formatBytes } from '@app/utils/formatters';
import { useBackDismissal } from '@app/composables/androidBackStack';

const { documents } = defineProps<{ documents: IManagedDocuments }>();
const emit = defineEmits<{ close: [] }>();
const { t, locale } = useTypedI18n();
const { isCompactViewport } = useCompactViewport();
const files = shallowRef<IManagedPdf[] | null>(null);
const deleting = shallowRef<IManagedPdf | null>(null);
const menuRef = ref<IManagedPdf['ref'] | null>(null);
const busy = ref(false);
type TLibraryFailure = Extract<TTranslationKey, `localPdf.${string}Failed`> | 'localPdf.closeFirst';
const errorKey = ref<TLibraryFailure | null>(null);

function dismiss() {
    if (!busy.value) {
        emit('close');
    }
}

function cancelDelete() {
    if (!busy.value) {
        deleting.value = null;
    }
}

useBackDismissal(true, dismiss);
useBackDismissal(
    () => menuRef.value !== null,
    () => {
        menuRef.value = null;
    },
);
useBackDismissal(() => deleting.value !== null, cancelDelete);

async function run<T>(failure: TLibraryFailure, action: () => Promise<T>): Promise<T | undefined> {
    if (busy.value) {
        return undefined;
    }
    busy.value = true;
    errorKey.value = null;
    try {
        return await action();
    } catch (error) {
        errorKey.value =
            failure === 'localPdf.deleteFailed' && error instanceof DOMException && error.name === 'InvalidStateError'
                ? 'localPdf.closeFirst'
                : failure;
        return undefined;
    } finally {
        busy.value = false;
    }
}

function load() {
    return run('localPdf.listFailed', async () => {
        files.value = await documents.list();
    });
}

onMounted(load);

function openDocument(file: IManagedPdf) {
    return run('localPdf.openFailed', async () => {
        await documents.open(file.ref);
        emit('close');
    });
}

async function importPdf() {
    const imported = await run('localPdf.importFailed', () => documents.importPdf());
    if (imported) {
        // A successful import survives a failed open: expose the new file for retry.
        files.value = [imported, ...(files.value ?? [])];
        await openDocument(imported);
    }
}

async function confirmDelete() {
    const file = deleting.value;
    if (!file || busy.value) {
        return;
    }
    await run('localPdf.deleteFailed', async () => {
        await documents.remove(file.ref);
        files.value = files.value?.filter((item) => item.ref !== file.ref) ?? [];
    });
    deleting.value = null;
}

function fileActions(file: IManagedPdf): IAppMenuItem[][] {
    return [
        [
            {
                label: t('localPdf.exportSaved'),
                icon: 'i-ph-download-simple',
                onSelect: () => void run('localPdf.exportFailed', () => documents.exportPdf(file.ref)),
            },
            {
                label: t('localPdf.shareSaved'),
                icon: 'i-ph-share-network',
                onSelect: () => void run('localPdf.shareFailed', () => documents.sharePdf(file.ref)),
            },
        ],
        [
            {
                label: t('annotations.delete'),
                icon: 'i-ph-trash',
                color: 'error',
                onSelect: () => {
                    deleting.value = file;
                },
            },
        ],
    ];
}
</script>

<style scoped>
/* Library rows and actions keep touch-sized targets on every screen. */
:global(.library-touch-button) {
    justify-content: center;
    min-width: var(--app-compact-touch-target);
    min-height: var(--app-compact-touch-target);
}

.library-wrap-button {
    white-space: normal;
}

.library-body {
    display: flex;
    flex-direction: column;
    gap: var(--app-space-9xl);
}

.library-text,
.library-document-size {
    color: var(--app-text-muted);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

.library-delete-text {
    margin-top: var(--app-space-3xl);
}

.library-list > li + li {
    border-top: var(--app-hairline-height) solid var(--app-border);
}

.library-row {
    display: flex;
    align-items: center;
    gap: var(--app-space-3xl);
}

.library-document {
    flex: 1;
    min-width: 0;
    min-height: var(--app-compact-touch-target);
    padding-block: var(--app-space-3xl);
    border-radius: var(--app-radius-md);
    text-align: start;
}

.library-document:hover {
    color: var(--app-primary);
}

.library-document:focus-visible {
    outline: 2px solid var(--app-toolbar-focus-ring);
    outline-offset: 2px;
}

.library-document-name,
.library-document-size {
    display: block;
}

.library-document-name {
    overflow-wrap: anywhere;
}

.library-delete-name {
    font-weight: var(--app-font-weight-medium);
}

.library-error {
    width: 100%;
    color: var(--app-error);
    font-size: var(--app-font-size-sm);
    line-height: var(--app-line-height-sm);
}

:global(.library-menu .app-dropdown__item) {
    min-height: var(--app-compact-touch-target);
}

:global(.library-menu .app-dropdown-item__label) {
    white-space: normal;
}
</style>
