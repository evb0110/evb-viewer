// @vitest-environment happy-dom

import {readFileSync} from 'node:fs';
import {createApp, defineComponent, effectScope, h, nextTick, ref} from 'vue';
import {afterEach, describe, expect, it, onTestFinished, vi} from 'vitest';
import type {IAppUpdateStatus} from '@contracts/updatesPlatformFeature';
import type {IUpdateDialogState} from '@app/composables/useAppUpdates';
import AppUpdateStatusItem from '@app/modules/workspace-shell/components/AppUpdateStatusItem.vue';
import AppUpdateToolbarButton from '@app/modules/workspace-shell/components/AppUpdateToolbarButton.vue';
import {useAppShellUpdatesDialog} from '@app/modules/workspace-shell/composables/useAppShellUpdatesDialog';

afterEach(() => {
    vi.unstubAllGlobals();
});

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

describe('AppUpdateStatusItem', () => {
    function mountStatusItem(status: Partial<IAppUpdateStatus> & Pick<IAppUpdateStatus, 'phase'>) {
        const host = document.createElement('div');
        const current = ref<IAppUpdateStatus>({
            origin: 'manual',
            version: '2.0.0',
            percent: null,
            message: null,
            ...status,
        });
        const app = createApp({render: () => h(AppUpdateStatusItem, {status: current.value})});
        app.component('AppTooltip', AppTooltip);
        app.component('UIcon', UIcon);
        app.mount(host);
        onTestFinished(() => app.unmount());
        return {
            host,
            current,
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

    it('reserves the status slot and a tabular percentage through the digit boundaries and ready phase', async () => {
        const {host, current, announcement} = mountStatusItem({phase: 'downloading', percent: 9});
        const slot = host.querySelector('.update-status');
        const percentLabel = host.querySelector('.update-status-percent');
        const source = readFileSync('app/modules/workspace-shell/components/AppUpdateStatusItem.vue', 'utf8');
        expect(source).toMatch(/\.update-status \{[^}]*flex: 0 0 auto;[^}]*inline-size: 34ch;/u);
        expect(source).toMatch(/\.update-status-percent \{[^}]*inline-size: 4ch;[^}]*font-variant-numeric: tabular-nums;/u);

        for (const percent of [9, 10, 100]) {
            current.value.percent = percent;
            await nextTick();
            expect(host.querySelector('.update-status-percent')).toBe(percentLabel);
            expect(percentLabel?.textContent).toBe(`${percent}%`);
            expect(announcement()).toBe('updates.downloadingTitle');
        }

        current.value.phase = 'downloaded';
        await nextTick();
        expect(host.querySelector('.update-status')).toBe(slot);
        expect(host.querySelector('.update-status-percent')).toBeNull();
        expect(host.querySelector('button')?.textContent).toContain('updates.restartStatus');
        expect(announcement()).toBe('updates.readyTitle');
    });

    it('preserves keyboard focus across status control swaps only when the status control owned focus', async () => {
        const host = document.createElement('div');
        document.body.append(host);
        const externalButton = document.createElement('button');
        document.body.append(externalButton);
        const current = ref<IAppUpdateStatus>({
            phase: 'downloading',
            origin: 'manual',
            version: '2.0.0',
            percent: 42,
            message: null,
        });
        const statusRef = ref<{focus: () => void} | null>(null);
        const app = createApp({
            render: () => h(AppUpdateStatusItem, {ref: statusRef, status: current.value}),
        });
        app.component('AppTooltip', AppTooltip);
        app.component('UIcon', UIcon);
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
            externalButton.remove();
        });

        statusRef.value?.focus();
        expect(document.activeElement).toBe(host.querySelector('.update-status-control'));

        current.value = {...current.value, phase: 'downloaded', percent: 100};
        await nextTick();
        await nextTick();
        const readyButton = host.querySelector<HTMLButtonElement>('button.update-status-control');
        expect(readyButton).not.toBeNull();
        expect(document.activeElement).toBe(readyButton);

        current.value = {...current.value, phase: 'error', reason: 'download-failed', percent: null};
        await nextTick();
        await nextTick();
        const retryButton = host.querySelector<HTMLButtonElement>('button.update-status-control');
        expect(retryButton).not.toBeNull();
        expect(document.activeElement).toBe(retryButton);

        current.value = {...current.value, phase: 'downloading', reason: undefined, percent: 5};
        await nextTick();
        await nextTick();
        const progressControl = host.querySelector<HTMLElement>('span.update-status-control');
        expect(progressControl).not.toBeNull();
        expect(document.activeElement).toBe(progressControl);

        // When focus is elsewhere, a phase swap must not steal focus.
        externalButton.focus();
        expect(document.activeElement).toBe(externalButton);
        current.value = {...current.value, phase: 'downloaded', percent: 100};
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(externalButton);
    });

    it('omits the fixed-width status slot when updates are unsupported', () => {
        const unsupported = mountStatusItem({phase: 'unsupported', origin: 'auto', version: null});
        expect(unsupported.host.querySelector('.update-status')).toBeNull();

        const shellSource = readFileSync('app/modules/workspace-shell/components/AppShellRoot.vue', 'utf8');
        expect(shellSource).toMatch(/<AppUpdateStatusItem\s+v-if="isUpdateSupported"/u);
    });
});

describe('AppUpdateToolbarButton', () => {
    it('keeps the same button through download and ready, including progress and retry', async () => {
        const host = document.createElement('div');
        document.body.append(host);
        const status = ref<IAppUpdateStatus>({
            phase: 'available',
            origin: 'auto',
            version: '2.0.0',
            percent: null,
            message: null,
        });
        const download = vi.fn();
        const openReady = vi.fn();
        const app = createApp({
            render: () => h(AppUpdateToolbarButton, {status: status.value, onDownload: download, onOpenReady: openReady}),
        });
        app.component('AppTooltip', AppTooltip);
        app.component('UIcon', UIcon);
        app.component(
            'UProgress',
            defineComponent({
                props: {modelValue: {type: Number, default: null}},
                setup: (props) => () => h('div', {role: 'progressbar', 'aria-valuenow': props.modelValue}),
            }),
        );
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
        });
        const button = host.querySelector('button')!;
        button.focus();
        button.click();
        expect(download).toHaveBeenCalledOnce();

        status.value.phase = 'downloading';
        await nextTick();
        expect(host.querySelector('button')).toBe(button);
        expect(document.activeElement).toBe(button);
        expect(button.getAttribute('aria-disabled')).toBe('true');
        expect(button.getAttribute('aria-label')).toBe('updates.downloadingTitle');
        const progress = button.querySelector('[role="progressbar"]');
        expect(progress).not.toBeNull();
        expect(progress?.hasAttribute('aria-valuenow')).toBe(false);
        expect(progress?.getAttribute('aria-hidden')).toBe('true');
        button.click();
        expect(download).toHaveBeenCalledOnce();
        status.value.percent = 50;
        await nextTick();
        expect(progress?.getAttribute('aria-valuenow')).toBe('50');

        status.value.phase = 'downloaded';
        await nextTick();
        expect(host.querySelector('button')).toBe(button);
        expect(button.hasAttribute('aria-disabled')).toBe(false);
        expect(button.querySelector('[role="progressbar"]')).toBeNull();
        button.click();
        expect(openReady).toHaveBeenCalledOnce();

        status.value = {...status.value, phase: 'error', reason: 'download-failed'};
        await nextTick();
        expect(host.querySelector('button')).toBe(button);
        button.click();
        expect(download).toHaveBeenCalledTimes(2);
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
