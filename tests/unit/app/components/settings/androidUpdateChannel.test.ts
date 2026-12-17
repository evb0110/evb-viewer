// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick } from 'vue';
import { afterEach, beforeEach, expect, it, onTestFinished, vi } from 'vitest';
import type { IAppUpdateChannelState, IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import SettingsUpdatesPanel from '@app/components/settings/SettingsUpdatesPanel.vue';
import { androidUpdatesCapability } from '@app/platform/android/androidUpdatesCapability';
import { provideAppUpdates } from '@app/composables/useAppUpdates';
import { setBrowserPlatformApi } from '@app/utils/platform';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';

const stable = { supported: true, channel: 'stable', buildChannel: 'stable' } as const;
const nightly = '0.1.614-nightly.20261215.1';
const native = vi.hoisted(() => ({
    getUpdateState: vi.fn<() => Promise<IAppUpdateStatus>>(),
    getUpdateChannel: vi.fn<() => Promise<IAppUpdateChannelState>>(),
    setUpdateChannel: vi.fn<({ channel }: Pick<IAppUpdateChannelState, 'channel'>) => Promise<IAppUpdateChannelState>>(),
    checkUpdate: vi.fn(async () => ({ started: true })),
    installUpdate: vi.fn(async () => ({ started: true })),
    addListener: vi.fn(async (_event: string, _callback: (status: IAppUpdateStatus) => void) => ({ remove: vi.fn() })),
}));
vi.mock('@capacitor/core', async (importOriginal) => ({
    ...(await importOriginal<typeof import('@capacitor/core')>()),
    registerPlugin: () => native,
}));

beforeEach(() => {
    vi.stubGlobal('__EVB_ANDROID_SHELL__', true);
    vi.clearAllMocks();
    setBrowserPlatformApi(createElectronPlatformApiFixture({ updates: androidUpdatesCapability }));
    native.getUpdateChannel.mockReset().mockResolvedValue(stable);
    native.setUpdateChannel.mockReset().mockResolvedValue(stable);
});
afterEach(() => {
    setBrowserPlatformApi(null);
    vi.unstubAllGlobals();
});

const staged = { origin: 'auto', phase: 'downloaded', version: '0.1.613', androidPayload: 'apk', message: null, percent: 100 } as const;

async function mountUpdateSettings(version = '0.1.612') {
    const host = document.createElement('div');
    const results: unknown[] = [];
    let ui!: ReturnType<typeof provideAppUpdates>;
    const app = createApp(
        defineComponent({
            setup() {
                ui = provideAppUpdates();
                return () =>
                    h(SettingsUpdatesPanel, {
                        appVersion: version,
                        status: ui.status.value,
                        channelState: ui.channelState.value,
                        isCheckInProgress: ui.isCheckInProgress.value,
                        isChangingChannel: ui.isChangingChannel.value,
                        onChannel: async (channel: IAppUpdateChannelState['channel']) => {
                            results.push(await ui.setUpdateChannel(channel));
                        },
                        onCheck: ui.checkForUpdates,
                        onInstall: ui.installUpdateNow,
                        onDownload: ui.downloadUpdate,
                    });
            },
        }),
    );
    onTestFinished(() => app.unmount());
    app.component(
        'AppFormField',
        defineComponent({
            props: { help: String },
            setup:
                (props, { slots }) =>
                () =>
                    h('div', [slots.default?.(), props.help]),
        }),
    );
    app.component(
        'AppButton',
        defineComponent({
            props: { label: String },
            setup: (props) => () => h('button', props.label),
        }),
    );
    app.component(
        'AppBadge',
        defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('small', slots.default?.()),
        }),
    );
    app.mount(host);
    await ui.ensureInitialized();
    await nextTick();
    const radio = (label: 'stable' | 'nightly') =>
        host.querySelector<HTMLButtonElement>('[role=radio][aria-label="updates.' + label + '"]')!;
    const button = (label: string) => [...host.querySelectorAll('button')].find((candidate) => candidate.textContent === label);
    const publish = native.addListener.mock.calls[0]![1];
    return { host, radio, button, publish, results, ui };
}

it('keeps a staged Stable update while Android validates Nightly, and changes selection only on a native acceptance', async () => {
    native.getUpdateState.mockResolvedValue(staged);
    const { host, radio, button, publish, results, ui } = await mountUpdateSettings();
    expect(host.textContent).toContain('updates.androidChannelHelp');
    expect(radio('stable').getAttribute('aria-checked')).toBe('true');
    const attempt = Promise.withResolvers<IAppUpdateChannelState>();
    native.setUpdateChannel.mockReturnValueOnce(attempt.promise);
    radio('nightly').click();
    await nextTick();
    expect(native.setUpdateChannel).toHaveBeenCalledExactlyOnceWith({ channel: 'nightly' });
    expect(radio('stable').getAttribute('aria-checked')).toBe('true');
    expect(radio('nightly').disabled).toBe(true);
    expect(button('updates.systemInstallAction')?.disabled).toBe(true);
    await ui.installUpdateNow();
    expect(native.installUpdate).not.toHaveBeenCalled();

    attempt.resolve(stable);
    await vi.waitFor(() => expect(results).toEqual(['nightly-unavailable']));
    expect(radio('stable').getAttribute('aria-checked')).toBe('true');
    expect(button('updates.systemInstallAction')?.disabled).toBe(false);
    expect(ui.status.value).toEqual(staged);

    native.setUpdateChannel.mockImplementationOnce(async () => {
        publish({ ...staged, origin: 'manual', phase: 'checking', version: null });
        publish({ ...staged, origin: 'manual', phase: 'available', version: nightly, percent: null });
        return { ...stable, channel: 'nightly' };
    });
    radio('nightly').click();
    await vi.waitFor(() => expect(radio('nightly').getAttribute('aria-checked')).toBe('true'));
    expect(button('updates.downloadAction')?.disabled).toBe(false);
    expect(button('updates.systemInstallAction')).toBeUndefined();
    expect(ui.status.value.version).toBe(nightly);
    expect(native.checkUpdate).not.toHaveBeenCalled();
});

it('shows the installed Nightly badge and waits rather than offering an older Stable APK', async () => {
    const running = { supported: true, channel: 'nightly', buildChannel: 'nightly' } as const;
    native.getUpdateChannel.mockResolvedValue(running);
    native.getUpdateState.mockResolvedValue({ ...staged, version: nightly });
    const { host, radio, button, publish } = await mountUpdateSettings(nightly);
    expect(host.querySelector('small')?.textContent).toBe('updates.nightly');
    native.setUpdateChannel.mockImplementationOnce(async () => {
        publish({ ...staged, origin: 'manual', phase: 'no-update', version: nightly, percent: null });
        return { ...running, channel: 'stable' };
    });
    radio('stable').click();
    await vi.waitFor(() => expect(radio('stable').getAttribute('aria-checked')).toBe('true'));
    expect(host.textContent).toContain('updates.waitForStable');
    expect(host.querySelector('small')?.textContent).toBe('updates.nightly');
    expect(button('updates.downloadAction')).toBeUndefined();
    expect(button('updates.systemInstallAction')).toBeUndefined();
    expect(native.installUpdate).not.toHaveBeenCalled();
});
