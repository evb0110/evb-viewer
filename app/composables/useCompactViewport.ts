// CI timing probe: app/renderer PR (4/4)
import { computed, onScopeDispose, ref, type Ref } from 'vue';
import { isElectronRoutePath } from '@app/utils/platform';

export const COMPACT_SHELL_MEDIA_QUERY = '(max-width: 640px), (pointer: coarse) and (max-height: 500px)';

let sharedMediaQuery: MediaQueryList | null = null;
let sharedMatches: Ref<boolean> | null = null;
let subscriberCount = 0;

function handleCompactMediaChange(event: MediaQueryListEvent) {
    if (sharedMatches) {
        sharedMatches.value = event.matches;
    }
}

function acquireSharedCompactMedia(): Ref<boolean> {
    if (!sharedMatches) {
        if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
            sharedMediaQuery = window.matchMedia(COMPACT_SHELL_MEDIA_QUERY);
            sharedMatches = ref(sharedMediaQuery.matches);
            sharedMediaQuery.addEventListener('change', handleCompactMediaChange);
        } else {
            sharedMatches = ref(false);
        }
    }
    subscriberCount += 1;
    onScopeDispose(() => {
        subscriberCount -= 1;
        if (subscriberCount <= 0) {
            subscriberCount = 0;
            sharedMediaQuery?.removeEventListener('change', handleCompactMediaChange);
            sharedMediaQuery = null;
            sharedMatches = null;
        }
    });
    return sharedMatches;
}

/**
 * Sets or removes `data-shell-layout="compact"` on `<html>`.
 * `server/utils/staticDocumentHead.ts` seeds it before first paint on browser
 * shells; `app.vue` is the sole runtime writer after boot.
 */
export function applyDocumentCompactLayout(active: boolean) {
    if (typeof document === 'undefined') {
        return;
    }
    if (active) {
        document.documentElement.setAttribute('data-shell-layout', 'compact');
    } else if (document.documentElement.getAttribute('data-shell-layout') === 'compact') {
        document.documentElement.removeAttribute('data-shell-layout');
    }
}

export function useCompactViewport() {
    const route = useRoute();
    const matches = acquireSharedCompactMedia();
    const isCompactViewport = computed(() => !isElectronRoutePath(route.path) && matches.value);
    return { isCompactViewport };
}
