import { effectScope, nextTick, ref } from 'vue';
import { expect, it, onTestFinished } from 'vitest';
import { useImmersiveScrollChrome } from '@app/modules/workspace-shell/composables/useImmersiveScrollChrome';

it('ignores authored scrolling, uses directional hysteresis, and reveals when blocked or near an edge', async () => {
    const scope = effectScope();
    onTestFinished(() => scope.stop());
    const locked = ref(false);
    const chrome = scope.run(() => useImmersiveScrollChrome(() => locked.value))!;
    const sample = (top: number, interactionEpoch: number) => chrome.sample({ top, interactionEpoch, max: 500 });

    sample(20, 1);
    sample(150, 1);
    expect(chrome.hidden.value).toBe(false);
    sample(43, 2);
    sample(68, 3);
    expect(chrome.hidden.value).toBe(true);
    sample(50, 4);
    expect(chrome.hidden.value).toBe(true);
    sample(44, 5);
    expect(chrome.hidden.value).toBe(false);
    sample(100, 6);
    expect(chrome.hidden.value).toBe(true);
    sample(456, 7);
    expect(chrome.hidden.value).toBe(false);
    sample(60, 8);
    sample(120, 9);
    expect(chrome.hidden.value).toBe(true);
    locked.value = true;
    await nextTick();
    expect(chrome.hidden.value).toBe(false);
});
