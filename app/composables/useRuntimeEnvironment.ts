import { hasElectronAPI, shouldPreferDesktopPlatform } from '@app/utils/platform';
import { logicNot } from '@vueuse/math';

export const useRuntimeEnvironment = () => {
    const route = useRoute();
    const hasDesktopBridge =
        typeof useState === 'function' ? useState('runtime:has-desktop-bridge', hasElectronAPI) : ref(hasElectronAPI());
    const isDesktopRuntime = computed(() => shouldPreferDesktopPlatform(route.path, false, hasDesktopBridge.value));

    return {
        isDesktopRuntime,
        isBrowserRuntime: logicNot(isDesktopRuntime),
    };
};
