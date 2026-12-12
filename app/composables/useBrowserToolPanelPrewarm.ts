import { watch } from 'vue';
import { requestBrowserToolPanelPrewarm } from '@app/utils/platform';
import type { TBrowserToolPanel } from '@app/platform/browser/browserToolWasmPaths';

export function useBrowserToolPanelPrewarm(panel: TBrowserToolPanel, isVisible: () => boolean) {
    watch(
        isVisible,
        (visible, _previous, onCleanup) => {
            if (visible) {
                const controller = new AbortController();
                onCleanup(() => controller.abort());
                requestBrowserToolPanelPrewarm(panel, controller.signal);
            }
        },
        { immediate: true, flush: 'post' },
    );
}
