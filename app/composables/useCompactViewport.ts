import { useMediaQuery } from '@vueuse/core';
import { isElectronRoutePath } from '@app/utils/platform';

export const COMPACT_SHELL_MEDIA_QUERY = '(max-width: 640px), (pointer: coarse) and (max-height: 500px)';

export function useCompactViewport() {
    const route = useRoute();
    const matches = useMediaQuery(COMPACT_SHELL_MEDIA_QUERY);
    const mounted = ref(false);
    onMounted(() => {
        mounted.value = true;
    });
    const isCompactViewport = computed(() => mounted.value && !isElectronRoutePath(route.path) && matches.value);
    return { isCompactViewport };
}
