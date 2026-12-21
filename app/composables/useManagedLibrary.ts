import { inject, provide, ref, type InjectionKey } from 'vue';
import { getManagedDocuments } from '@app/utils/managedDocuments';

const openLibraryKey: InjectionKey<() => void> = Symbol('open-managed-library');

// A single shell owns the picker, even with several start tabs or split panes.
export function provideManagedLibrary() {
    const managedDocuments = getManagedDocuments();
    const libraryOpen = ref(false);
    if (managedDocuments) {
        provide(openLibraryKey, () => {
            libraryOpen.value = true;
        });
    }
    return { managedDocuments, libraryOpen };
}

export function useManagedLibrary() {
    return inject(openLibraryKey, null);
}
// ci-probe-app-3
