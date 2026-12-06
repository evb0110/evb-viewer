// @vitest-environment happy-dom

import {createApp, defineComponent, effectScope, h, nextTick, ref} from 'vue';
import {afterEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';
import type {IUpdateDialogState} from '@app/composables/useAppUpdates';
import AppUpdateStatusItem from '@app/modules/workspace-shell/components/AppUpdateStatusItem.vue';
import {useAppShellUpdatesDialog} from '@app/modules/workspace-shell/composables/useAppShellUpdatesDialog';

afterEach(() => {
    vi.unstubAllGlobals();
});

describe('AppUpdateStatusItem', () => {
    const AppTooltip = defineComponent({
        props: {
            text: String,
            delayDuration: Number,
            usefulness: String,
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
        const host = document.createElement('div');
        const app = createApp(AppUpdateStatusItem, {
            status: {
                origin: 'manual',
                version: '2.0.0',
                percent: null,
                message: null,
                ...status,
            },
        });
        app.component('AppTooltip', AppTooltip);
        app.component('UIcon', UIcon);
        app.mount(host);
        onTestFinished(() => app.unmount());
        return {
            host,
            label: () => host.querySelector('.update-status-label')?.textContent ?? null,
            announcement: () => host.querySelector('[role="status"]')?.textContent ?? null,
        };
    }

    it('shows a spinner status for manual update checks and stays hidden for automatic checks', () => {
        const manualChecking = mountStatusItem({phase: 'checking', origin: 'manual', version: null});
        expect(manualChecking.host.querySelector('.update-status--checking')).not.toBeNull();
        expect(manualChecking.host.querySelector('.update-status-spinner')).not.toBeNull();
        expect(manualChecking.host.querySelector('button')).toBeNull();
        expect(manualChecking.label()).toBe('updates.checkingStatus');
        expect(manualChecking.announcement()).toBe('updates.checkingStatus');

        const autoChecking = mountStatusItem({phase: 'checking', origin: 'auto', version: null});
        expect(autoChecking.label()).toBeNull();
        expect(autoChecking.announcement()).toBe('');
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
