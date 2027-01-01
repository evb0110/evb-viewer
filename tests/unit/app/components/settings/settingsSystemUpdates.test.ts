// @vitest-environment happy-dom

import { createApp, defineComponent, h, nextTick, ref } from 'vue';
import { expect, it, onTestFinished, vi } from 'vitest';
import type { IAppUpdateChannelState, IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import SettingsUpdatesPanel from '@app/components/settings/SettingsUpdatesPanel.vue';
import { provideAppUpdates } from '@app/composables/useAppUpdates';
import { setBrowserPlatformApi } from '@app/utils/platform';
import { createPlatformApiFixture } from '@tests/helpers/createPlatformApiFixture';

it('checks beyond a staged web update and leaves the system install retry under user control', async () => {
    vi.stubGlobal('__EVB_ANDROID_SHELL__', true);
    const base: IAppUpdateStatus = { origin: 'manual', phase: 'downloaded', version: '2.0.0', percent: null, message: null };
    let publish!: (value: IAppUpdateStatus) => void;
    const check = vi.fn(async () => ({ started: true }));
    const download = vi.fn(async () => ({ started: true }));
    const defer = vi.fn(async () => {});
    const install = vi.fn(async () => ({ started: true }));
    const setChannel = vi.fn();
    const getState = vi.fn(async () => ({ ...base, origin: 'auto' as const }));
    setBrowserPlatformApi(
        createPlatformApiFixture({
            overrides: {
                updates: {
                    getState,
                    check,
                    download,
                    install,
                    defer,
                    onStatus(callback: (value: IAppUpdateStatus) => void) {
                        publish = callback;
                        return () => {};
                    },
                },
            },
        }),
    );
    const host = document.createElement('div');
    document.body.append(host);
    const scroll = vi.spyOn(HTMLElement.prototype, 'scrollIntoView').mockImplementation(() => {});
    const focusUpdates = ref(false);
    let ui!: ReturnType<typeof provideAppUpdates>;
    const app = createApp(
        defineComponent({
            setup() {
                ui = provideAppUpdates();
                return () =>
                    ui.isUpdateSupported.value
                        ? h(SettingsUpdatesPanel, {
                              channelState: { supported: true, channel: 'stable', buildChannel: 'stable' },
                              status: ui.status.value,
                              focusUpdates: focusUpdates.value,
                              isCheckInProgress: ui.isCheckInProgress.value,
                              onChannel: setChannel,
                              onCheck: ui.checkForUpdates,
                              onDownload: ui.downloadUpdate,
                              onInstall: ui.installUpdateNow,
                              onDefer: ui.deferUpdate,
                          })
                        : null;
            },
        }),
    );
    onTestFinished(() => {
        app.unmount();
        host.remove();
        scroll.mockRestore();
        setBrowserPlatformApi(null);
        vi.unstubAllGlobals();
    });
    app.component('AppBadge', { render: () => null });
    app.component(
        'AppFormField',
        defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('div', slots.default?.()),
        }),
    );
    app.component(
        'AppButton',
        defineComponent({
            props: { label: String },
            setup: (props) => () => h('button', props.label),
        }),
    );
    app.mount(host);
    const button = (key: string) => {
        const node = [...host.querySelectorAll('button')].find((el) => el.textContent === key);
        expect(node, key).toBeDefined();
        return node!;
    };
    const status = () => host.querySelector('[role="status"]')?.textContent;
    const nightlyChannel = () => {
        const node = host.querySelector<HTMLButtonElement>('[aria-label="updates.nightly"]');
        expect(node, 'updates.nightly').not.toBeNull();
        return node!;
    };
    const push = async (patch: Partial<IAppUpdateStatus>) => {
        publish({ ...base, ...patch });
        await nextTick();
    };
    await ui.ensureInitialized();
    await nextTick();
    expect(scroll).not.toHaveBeenCalled();
    focusUpdates.value = true;
    await nextTick();
    expect(document.activeElement).toBe(host.querySelector('fieldset'));
    expect(scroll).toHaveBeenCalledOnce();
    expect(check).not.toHaveBeenCalled();
    expect(download).not.toHaveBeenCalled();
    expect(install).not.toHaveBeenCalled();
    button('settings.checkForUpdates').click();
    await vi.waitFor(() => expect(check).toHaveBeenCalledOnce());
    expect(scroll).toHaveBeenCalledOnce();
    expect(install).not.toHaveBeenCalled();
    await push({ phase: 'checking' });
    expect(status()).toBe('updates.checkingStatus');
    expect(nightlyChannel().disabled).toBe(true);
    expect(button('assistant.checking').disabled).toBe(true);
    button('assistant.checking').click();
    await push({ phase: 'checking', origin: 'auto', requestedHere: false });
    expect(status()).toBe('updates.checkingStatus');
    expect(nightlyChannel().disabled).toBe(true);
    nightlyChannel().click();
    expect(setChannel).not.toHaveBeenCalled();
    expect(button('settings.checkForUpdates').disabled).toBe(false);
    button('settings.checkForUpdates').click();
    await vi.waitFor(() => expect(check).toHaveBeenCalledTimes(2));
    await push({ phase: 'downloading', origin: 'auto', androidPayload: 'web', percent: 12 });
    expect(host.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBe('12');
    button('settings.checkForUpdates').click();
    await vi.waitFor(() => expect(check).toHaveBeenCalledTimes(3));
    await push({ phase: 'available' });
    button('updates.downloadAction').click();
    expect(download).toHaveBeenCalledOnce();
    await push({ phase: 'downloading', percent: 37 });
    expect(host.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBe('37');
    expect(host.querySelector('.settings-updates-actions button')).toBeNull();
    await push({ phase: 'downloading', androidPayload: 'apk', androidCanCancel: true, percent: 37 });
    button('androidShell.cancel').click();
    expect(defer).toHaveBeenCalledOnce();
    expect(install).not.toHaveBeenCalled();
    await push({ phase: 'available', androidPayload: 'apk', requestedHere: false });
    expect(ui.dialogOpen.value).toBe(false);
    button('updates.downloadAction').click();
    expect(download).toHaveBeenCalledTimes(2);
    await push({ androidPayload: 'web', origin: 'auto' });
    expect(status()).toBe('updates.readyDescription:{"version":"2.0.0"}');
    button('updates.installAction');
    await push({ androidPayload: 'web', reason: 'restart-held', requestedHere: true });
    expect(status()).toBe('updates.restartHeldDescription');
    expect(ui.dialogOpen.value).toBe(false);
    await push({ androidPayload: 'apk', reason: 'restart-held', requestedHere: true });
    expect(status()).toBe('updates.systemInstallHeld');
    expect(ui.dialogOpen.value).toBe(false);
    await push({ androidPayload: 'apk', requestedHere: true });
    expect(ui.dialogOpen.value).toBe(true);
    expect(status()).toBe('updates.systemReadyDescription:{"version":"2.0.0"}');
    button('updates.systemInstallAction').click();
    expect(install).toHaveBeenCalledOnce();
    await push({ reason: 'install-permission-denied', requestedHere: false });
    expect(status()).toBe('updates.systemInstallPermission');
    expect(ui.dialogOpen.value).toBe(false);
    await push({ requestedHere: false });
    expect(status()).toBe('updates.systemReadyDescription:{"version":"2.0.0"}');
    expect(ui.dialogOpen.value).toBe(false);
    expect(install).toHaveBeenCalledOnce();
    button('updates.systemInstallAction').click();
    await push({ phase: 'installing' });
    expect(status()).toBe('updates.systemInstalling');
    await push({ reason: 'install-failed', requestedHere: false });
    expect(ui.dialogOpen.value).toBe(false);
    expect(getState).toHaveBeenCalledOnce();
    expect(install).toHaveBeenCalledTimes(2);
    expect(status()).toBe('updates.systemInstallRetry');
    button('updates.systemInstallAction').click();
    expect(install).toHaveBeenCalledTimes(3);
    await push({ phase: 'unsupported', reason: 'runtime-unsupported' });
    expect(status()).toBe('updates.unsupportedDescription');
    button('settings.checkForUpdates');
    await push({ phase: 'unsupported', reason: 'signed-build-required' });
    expect(host.querySelector('.settings-updates-actions button')).toBeNull();
});

it('only shows the channel picker on supported desktop builds and explains why Stable cannot downgrade', async () => {
    const state = ref<IAppUpdateChannelState>({ supported: false, channel: 'nightly', buildChannel: 'nightly' });
    const status = ref<IAppUpdateStatus>({ origin: 'manual', phase: 'idle', version: null, percent: null, message: null });
    const change = vi.fn();
    const host = document.createElement('div');
    const version = '1.0.1-nightly.20261215.2';
    const app = createApp({
        render: () =>
            h(SettingsUpdatesPanel, {
                channelState: state.value,
                appVersion: version,
                status: status.value,
                isCheckInProgress: status.value.phase === 'checking',
                onChannel: change,
            }),
    });
    onTestFinished(() => app.unmount());
    app.component(
        'AppBadge',
        defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('small', slots.default?.()),
        }),
    );
    app.component(
        'AppFormField',
        defineComponent({
            setup:
                (_, { slots }) =>
                () =>
                    h('div', slots.default?.()),
        }),
    );
    app.component('AppButton', { render: () => h('button') });
    app.mount(host);
    expect(host.querySelector('[role="radiogroup"]')).toBeNull();
    state.value.supported = true;
    await nextTick();
    const stable = host.querySelector<HTMLButtonElement>('[aria-label="updates.stable"]');
    expect(host.querySelector('small')?.textContent).toBe('updates.nightly');
    expect(stable?.getAttribute('aria-checked')).toBe('false');
    stable?.click();
    expect(change).toHaveBeenCalledExactlyOnceWith('stable');
    state.value.channel = 'stable';
    status.value.phase = 'no-update';
    await nextTick();
    expect(host.querySelector('[role="status"]')?.textContent).toBe(`updates.waitForStable:{"version":"${version}"}`);
    for (const phase of ['checking', 'downloading', 'installing'] as const) {
        status.value.phase = phase;
        await nextTick();
        expect(stable?.disabled).toBe(true);
    }
});
