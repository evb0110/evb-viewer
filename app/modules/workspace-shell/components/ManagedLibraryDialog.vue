<template>
    <UModal
        open
        :title="t('localPdf.library')"
        :fullscreen="isCompactViewport"
        :transition="!isCompactViewport"
        :dismissible="!busy"
        :close="{ disabled: busy }"
        :ui="{ close: 'min-h-(--app-compact-touch-target) min-w-(--app-compact-touch-target) justify-center' }"
        @update:open="dismiss"
    >
        <template #description>
            <span class="sr-only">{{ t('localPdf.description') }}</span>
        </template>
        <template #body>
            <div
                class="flex flex-col gap-3"
                :aria-busy="busy"
            >
                <p class="text-sm text-muted">{{ t('localPdf.description') }}</p>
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
                    class="divide-y divide-default"
                >
                    <li
                        v-for="file in files"
                        :key="file.ref"
                        class="flex items-center gap-2"
                    >
                        <button
                            type="button"
                            data-library-document
                            class="min-h-(--app-compact-touch-target) min-w-0 flex-1 rounded-md py-2 text-start hover:text-primary focus-visible:outline-2 focus-visible:outline-primary"
                            :aria-label="t('localPdf.open', { name: file.name })"
                            :disabled="busy"
                            @click="openDocument(file)"
                        >
                            <bdi class="block wrap-anywhere">{{ file.name }}</bdi>
                            <span class="block text-sm text-muted">{{ formatBytes(file.size, { t, locale }) }}</span>
                        </button>
                        <UDropdownMenu
                            :items="fileActions(file)"
                            :open="menuRef === file.ref"
                            :ui="{ item: 'min-h-(--app-compact-touch-target)', itemLabel: 'whitespace-normal' }"
                            @update:open="menuRef = $event ? file.ref : null"
                        >
                            <UButton
                                data-library-more
                                icon="i-ph-dots-three"
                                color="neutral"
                                variant="ghost"
                                :aria-label="t('localPdf.more', { name: file.name })"
                                :disabled="busy"
                                class="min-h-(--app-compact-touch-target) min-w-(--app-compact-touch-target) justify-center"
                            />
                        </UDropdownMenu>
                    </li>
                </ul>
            </div>
        </template>

        <template #footer>
            <p
                v-if="errorKey"
                role="alert"
                class="w-full text-sm text-error"
                >{{ t(errorKey) }}</p
            >
            <UButton
                v-if="files === null"
                class="min-h-(--app-compact-touch-target)"
                :disabled="busy"
                :label="t('common.retry')"
                @click="load"
            />
            <UButton
                v-else
                data-library-import
                icon="i-ph-file-plus"
                :label="t('localPdf.import')"
                :disabled="busy"
                class="min-h-(--app-compact-touch-target) justify-center whitespace-normal"
                @click="importPdf"
            />
        </template>
    </UModal>
    <UModal
        :open="!!deleting"
        :title="t('localPdf.deleteTitle')"
        :dismissible="!busy"
        :close="false"
        @update:open="cancelDelete"
    >
        <template #description
            ><span class="sr-only">{{ deleting?.name }}. {{ t('localPdf.deleteDescription') }}</span></template
        >
        <template #body>
            <bdi class="block wrap-anywhere font-medium">{{ deleting?.name }}</bdi>
            <p class="mt-2 text-sm text-muted">{{ t('localPdf.deleteDescription') }}</p>
        </template>
        <template #footer>
            <UButton
                :label="t('common.cancel')"
                class="min-h-(--app-compact-touch-target)"
                color="neutral"
                variant="outline"
                :disabled="busy"
                @click="cancelDelete"
            />
            <UButton
                data-library-confirm
                :label="t('localPdf.delete')"
                class="min-h-(--app-compact-touch-target)"
                color="error"
                :loading="busy"
                @click="confirmDelete"
            />
        </template>
    </UModal>
</template>

<script setup lang="ts">
import type { DropdownMenuItem } from '@nuxt/ui';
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

function fileActions(file: IManagedPdf): DropdownMenuItem[][] {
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
                label: t('localPdf.delete'),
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
