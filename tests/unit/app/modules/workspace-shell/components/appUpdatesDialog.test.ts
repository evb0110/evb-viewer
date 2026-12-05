// @vitest-environment happy-dom

import {createApp, defineComponent, effectScope, h, nextTick, ref} from 'vue';
import {afterEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';
import type {IUpdateDialogState} from '@app/composables/useAppUpdates';
import AppUpdateStatusItem from '@app/modules/workspace-shell/components/AppUpdateStatusItem.vue';
import AppUpdateToolbarButton from '@app/modules/workspace-shell/components/AppUpdateToolbarButton.vue';
import AppUpdatesDialog from '@app/modules/workspace-shell/components/AppUpdatesDialog.vue';
import {useAppShellUpdatesDialog} from '@app/modules/workspace-shell/composables/useAppShellUpdatesDialog';

const UModal = defineComponent({
    props: {
        open: Boolean,
        title: String,
    },
    emits: ['update:open'],
    setup(props, {emit, slots}) {
        return () =>
            h('section', {class: 'modal-stub'}, [
                h('h1', props.title),
                h(
                    'button',
                    {
                        class: 'close-modal',
                        onClick: () => emit('update:open', false),
                    },
                    'Close modal',
                ),
                slots.body?.(),
                slots.footer?.({close: () => emit('update:open', false)}),
            ]);
    },
});

const UButton = defineComponent({
    props: {label: String},
    emits: ['click'],
    setup(props, {emit}) {
        return () => h('button', {onClick: () => emit('click')}, props.label);
    },
});

afterEach(() => {
    vi.unstubAllGlobals();
});

describe('AppUpdatesDialog', () => {
    it.each([
        ['checking', false, true],
        ['downloading', false, false],
        ['unsupported', false, false],
        ['no-update', false, false],
        ['downloading', true, false],
    ] as const)('shows progress only while checking: %s', (phase, ready, expected) => {
        vi.stubGlobal('useTypedI18n', () => ({t: (key: string) => key}));
        const host = document.createElement('div');
        const close = vi.fn();
        const app = createApp(AppUpdatesDialog, {
            open: true,
            title: phase,
            description: phase,
            phase,
            available: false,
            ready,
            'onUpdate:open': close,
        });
        app.component('UModal', UModal);
        app.component('UButton', UButton);
        app.component('UProgress', {render: () => h('progress')});
        app.mount(host);
        onTestFinished(() => app.unmount());
        expect(Boolean(host.querySelector('progress'))).toBe(expected);
        if (phase === 'unsupported') {
            [...host.querySelectorAll('button')].find((button) => button.textContent === 'settings.close')?.click();
            expect(close).toHaveBeenCalledWith(false);
        }
    });

    it('renders update actions and forwards each dialog event', () => {
        vi.stubGlobal('useTypedI18n', () => ({t: (key: string) => key}));
        const events = {
            close: vi.fn(),
            defer: vi.fn(),
            download: vi.fn(),
            skip: vi.fn(),
            install: vi.fn(),
        };
        const host = document.createElement('div');
        document.body.append(host);
        const app = createApp(AppUpdatesDialog, {
            open: true,
            title: 'Update available',
            description: 'Version 2.0.0 is ready.',
            progressPercent: null,
            available: true,
            ready: false,
            phase: 'available',
            'onUpdate:open': events.close,
            onDefer: events.defer,
            onDownload: events.download,
            onSkip: events.skip,
            onInstall: events.install,
        });
        app.component('UModal', UModal);
        app.component('UButton', UButton);
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });

        expect(host.querySelector('h1')?.textContent).toBe('Update available');
        expect(host.textContent).toContain('Version 2.0.0 is ready.');
        const buttons = [...host.querySelectorAll('button')];
        const click = (label: string) => buttons.find((button) => button.textContent === label)?.click();

        click('updates.deferAction');
        click('updates.skipAction');
        click('updates.downloadAction');
        click('Close modal');

        expect(events.defer).toHaveBeenCalledOnce();
        expect(events.skip).toHaveBeenCalledOnce();
        expect(events.download).toHaveBeenCalledOnce();
        expect(events.install).not.toHaveBeenCalled();
        expect(events.close).toHaveBeenCalledWith(false);
    });
});

describe('AppUpdateToolbarButton', () => {
    const AppTooltip = defineComponent({
        props: {
            text: String,
            delayDuration: Number,
        },
        setup(_props, {slots}) {
            return () => slots.default?.();
        },
    });
    const UIcon = defineComponent({
        props: {name: String},
        setup(props) {
            return () => h('span', {'data-icon': props.name});
        },
    });

    it('renders only the available and ready states, leaving download progress to the status bar', () => {
        const onDownload = vi.fn();
        const onOpenReady = vi.fn();
        const mountWithPhase = (status: {
            phase: 'idle' | 'available' | 'downloading' | 'downloaded' | 'error';
            percent: number | null;
            reason?: 'download-failed';
        }) => {
            const host = document.createElement('div');
            const app = createApp(AppUpdateToolbarButton, {
                status: {
                    origin: 'auto',
                    version: '2.0.0',
                    message: null,
                    ...status,
                },
                onDownload,
                onOpenReady,
            });
            app.component('AppTooltip', AppTooltip);
            app.component('UIcon', UIcon);
            app.mount(host);
            onTestFinished(() => app.unmount());
            return host;
        };

        expect(
            mountWithPhase({
                phase: 'idle',
                percent: null,
            }).querySelector('button'),
        ).toBeNull();

        const availableHost = mountWithPhase({
            phase: 'available',
            percent: null,
        });
        const availableButton = availableHost.querySelector('button')!;
        expect(availableButton.disabled).toBe(false);
        expect(availableButton.getAttribute('aria-label')).toContain('updates.toolbarAvailableTooltip');
        availableButton.click();
        expect(onDownload).toHaveBeenCalledTimes(1);

        expect(
            mountWithPhase({
                phase: 'downloading',
                percent: 42,
            }).querySelector('button'),
        ).toBeNull();

        const downloadedHost = mountWithPhase({
            phase: 'downloaded',
            percent: 100,
        });
        const downloadedButton = downloadedHost.querySelector('button')!;
        expect(downloadedButton.disabled).toBe(false);
        expect(downloadedButton.getAttribute('aria-label')).toContain('updates.toolbarReadyTooltip');
        downloadedButton.click();
        expect(onOpenReady).toHaveBeenCalledTimes(1);

        const retryHost = mountWithPhase({
            phase: 'error',
            percent: null,
            reason: 'download-failed',
        });
        const retryButton = retryHost.querySelector('button')!;
        expect(retryButton.getAttribute('aria-label')).toContain('updates.toolbarDownloadFailedTooltip');
        retryButton.click();
        expect(onDownload).toHaveBeenCalledTimes(2);
    });
});

describe('AppUpdateStatusItem', () => {
    const AppTooltip = defineComponent({
        props: {
            text: String,
            delayDuration: Number,
        },
        setup(props, {slots}) {
            return () => h('span', {'data-tooltip': props.text}, slots.default?.());
        },
    });
    const UIcon = defineComponent({
        props: {name: String},
        setup(props) {
            return () => h('span', {'data-icon': props.name});
        },
    });

    function mountStatusItem(status: Partial<IAppUpdateStatus> & Pick<IAppUpdateStatus, 'phase'>) {
        const onDownload = vi.fn();
        const onOpenReady = vi.fn();
        const host = document.createElement('div');
        const app = createApp(AppUpdateStatusItem, {
            status: {
                origin: 'manual',
                version: '2.0.0',
                percent: null,
                message: null,
                ...status,
            },
            onDownload,
            onOpenReady,
        });
        app.component('AppTooltip', AppTooltip);
        app.component('UIcon', UIcon);
        app.mount(host);
        onTestFinished(() => app.unmount());
        return {
            host,
            onDownload,
            onOpenReady,
            label: () => host.querySelector('.update-status-label')?.textContent ?? null,
            announcement: () => host.querySelector('[role="status"]')?.textContent ?? null,
        };
    }

    it('shows each background update stage as a label the user can read and act on', () => {
        const idle = mountStatusItem({phase: 'idle'});
        expect(idle.label()).toBeNull();
        expect(idle.announcement()).toBe('');

        const preparing = mountStatusItem({phase: 'downloading', percent: null});
        expect(preparing.label()).toBe('updates.preparingStatus');
        expect(preparing.host.querySelector('button')).toBeNull();
        expect(preparing.announcement()).toBe('updates.preparingStatus');

        const downloading = mountStatusItem({
            phase: 'downloading',
            percent: 42.4,
            bytes: {transferred: 33 * 1024 * 1024, total: 78 * 1024 * 1024},
        });
        expect(downloading.label()).toBe('updates.downloadingStatus:{"version":"2.0.0","percent":42}');
        expect(downloading.host.querySelector('[data-tooltip]')?.getAttribute('data-tooltip')).toBe(
            'updates.downloadedBytes:{"transferred":"33.0 common.unitMegabyte","total":"78.0 common.unitMegabyte"}',
        );
        expect(downloading.host.querySelector('.update-status-compact')?.textContent).toBe('42%');
        // Progress ticks never reach the live region; only the stage does.
        expect(downloading.announcement()).toBe('updates.downloadingTitle');

        const ready = mountStatusItem({phase: 'downloaded', percent: 100});
        expect(ready.label()).toBe('updates.restartStatus');
        ready.host.querySelector('button')!.click();
        expect(ready.onOpenReady).toHaveBeenCalledOnce();

        const restarting = mountStatusItem({phase: 'installing'});
        expect(restarting.label()).toBe('updates.restartingStatus');
        expect(restarting.host.querySelector('button')).toBeNull();

        const failed = mountStatusItem({phase: 'error', reason: 'download-failed'});
        expect(failed.label()).toBe('updates.retryStatus');
        failed.host.querySelector('button')!.click();
        expect(failed.onDownload).toHaveBeenCalledOnce();

        // A failure retrying cannot fix stays with its error notice.
        expect(mountStatusItem({phase: 'error', reason: 'feed-unavailable'}).label()).toBeNull();
    });
});

describe('useAppShellUpdatesDialog toasts', () => {
    it('offers direct background download on available and direct install on downloaded without opening a modal', async () => {
        interface IToastAction {
            label: string;
            onClick: () => void;
        }
        interface IToastEntry {
            id: number;
            title: string;
            color?: string;
            duration?: number;
            actions?: IToastAction[];
        }
        const activeToasts = new Map<number, IToastEntry>();
        let nextToastId = 1;
        vi.stubGlobal('useToast', () => ({
            add: (toast: Omit<IToastEntry, 'id'>) => {
                const id = nextToastId++;
                activeToasts.set(id, {
                    ...toast,
                    id,
                });
                return {id};
            },
            remove: (id: number) => {
                activeToasts.delete(id);
            },
        }));

        const updatesStatus = ref<IAppUpdateStatus>({
            phase: 'available',
            origin: 'auto',
            version: '2.0.0',
            percent: null,
            message: null,
        });
        const updatesDialog = ref<IUpdateDialogState>({
            open: false,
            kind: 'available',
            phase: 'available',
            version: '2.0.0',
            percent: null,
            message: null,
            failure: null,
        });
        const updatesDialogVersion = ref<string | null>('2.0.0');
        const checkForUpdates = vi.fn(async () => {});
        const downloadUpdate = vi.fn(async () => {});
        const installUpdateNow = vi.fn(async () => {});
        const scope = effectScope();
        onTestFinished(() => scope.stop());

        scope.run(() =>
            useAppShellUpdatesDialog({
                updatesStatus,
                updatesDialog,
                checkForUpdates,
                updatesDialogVersion: updatesDialogVersion as never,
                closeUpdatesDialog: () => {
                    updatesDialog.value = {
                        ...updatesDialog.value,
                        open: false,
                    };
                },
                deferUpdate: async () => {},
                downloadUpdate,
                skipUpdateVersion: async () => {},
                installUpdateNow,
            }),
        );

        const availableToast = [...activeToasts.values()][0];
        expect(availableToast?.title).toBe('updates.availableTitle');
        expect(availableToast?.actions?.[0]?.label).toBe('updates.downloadAction');
        availableToast?.actions?.[0]?.onClick();
        expect(downloadUpdate).toHaveBeenCalledTimes(1);
        expect(checkForUpdates).not.toHaveBeenCalled();

        updatesStatus.value = {
            phase: 'downloading',
            origin: 'manual',
            version: '2.0.0',
            percent: 35,
            message: null,
        };
        await nextTick();
        expect(activeToasts.size).toBe(0);

        updatesStatus.value = {
            phase: 'downloaded',
            origin: 'auto',
            version: '2.0.0',
            percent: 100,
            message: null,
        };
        await nextTick();
        const readyToast = [...activeToasts.values()][0];
        expect(readyToast?.title).toBe('updates.readyTitle');
        // The status bar keeps Restart, so the ready notice leaves on its own.
        expect(readyToast?.duration).toBe(8_000);
        expect(readyToast?.actions?.[0]?.label).toBe('updates.installAction');
        readyToast?.actions?.[0]?.onClick();
        expect(installUpdateNow).toHaveBeenCalledTimes(1);

        activeToasts.clear();
        updatesStatus.value = {
            phase: 'downloaded',
            reason: 'restart-held',
            origin: 'manual',
            version: '2.0.0',
            percent: 100,
            message: null,
            requestedHere: false,
        };
        await nextTick();
        expect(activeToasts.size).toBe(0);
        updatesStatus.value = {...updatesStatus.value, requestedHere: true};
        await nextTick();
        expect([...activeToasts.values()].map((toast) => [toast.title, toast.color])).toEqual([['updates.restartHeldTitle', 'warning']]);

        activeToasts.clear();
        updatesStatus.value = {
            phase: 'idle',
            reason: 'update-applied',
            origin: 'auto',
            version: '2.0.0',
            percent: null,
            message: null,
            requestedHere: true,
        };
        await nextTick();
        expect([...activeToasts.values()].map((toast) => [toast.title, toast.color])).toEqual([
            ['updates.appliedTitle:{"version":"2.0.0"}', 'success'],
        ]);
    });
});
