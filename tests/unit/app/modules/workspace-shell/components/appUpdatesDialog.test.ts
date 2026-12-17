// @vitest-environment happy-dom

import { readFileSync } from 'node:fs';
import { createApp, defineComponent, effectScope, h, nextTick, ref } from 'vue';
import { afterEach, describe, expect, it, onTestFinished, vi } from 'vitest';
import type { IAppUpdateStatus } from '@contracts/updatesPlatformFeature';
import type { IUpdateDialogState } from '@app/composables/useAppUpdates';
import AppUpdateStatusItem from '@app/modules/workspace-shell/components/AppUpdateStatusItem.vue';
import { useAppShellUpdatesDialog } from '@app/modules/workspace-shell/composables/useAppShellUpdatesDialog';

afterEach(() => {
    vi.unstubAllGlobals();
});

const AppTooltip = defineComponent({
    props: {
        text: String,
        delayDuration: Number,
        usefulness: String,
    },
    setup(props, { slots }) {
        return () => h('span', { 'data-tooltip': props.text, 'data-tooltip-usefulness': props.usefulness }, slots.default?.());
    },
});
const AppIcon = defineComponent({
    props: { name: String },
    setup(props) {
        return () => h('span', { 'data-icon': props.name });
    },
});

describe('AppUpdateStatusItem', () => {
    function mountStatusItem(
        status: Partial<IAppUpdateStatus> & Pick<IAppUpdateStatus, 'phase'>,
        appVersion = '1.2.3',
        onCheck?: () => void,
    ) {
        const host = document.createElement('div');
        const current = ref<IAppUpdateStatus>({
            origin: 'manual',
            version: '2.0.0',
            percent: null,
            message: null,
            ...status,
        });
        const app = createApp({ render: () => h(AppUpdateStatusItem, { status: current.value, appVersion, onCheck }) });
        app.component('AppTooltip', AppTooltip);
        app.component('AppIcon', AppIcon);
        app.mount(host);
        onTestFinished(() => app.unmount());
        return {
            host,
            current,
            label: () => host.querySelector('.update-status-label')?.textContent ?? null,
            version: () => host.querySelector('.update-status-version')?.textContent ?? null,
            checkButton: () => host.querySelector<HTMLButtonElement>('button.update-status-check-button'),
            announcement: () => host.querySelector('[role="status"]')?.textContent ?? null,
        };
    }

    it('shows a spinner status for manual update checks and stays hidden for automatic checks', () => {
        const manualChecking = mountStatusItem({ phase: 'checking', origin: 'manual', version: null });
        expect(manualChecking.host.querySelector('.update-status--checking')).not.toBeNull();
        expect(manualChecking.host.querySelector('.update-status-spinner')).not.toBeNull();
        expect(manualChecking.host.querySelector('button')).toBeNull();
        expect(manualChecking.label()).toBe('updates.checkingStatus');
        expect(manualChecking.announcement()).toBe('updates.checkingStatus');

        const autoChecking = mountStatusItem({ phase: 'checking', origin: 'auto', version: null });
        expect(autoChecking.label()).toBeNull();
        expect(autoChecking.version()).toBe('v1.2.3');
        expect(autoChecking.checkButton()).not.toBeNull();
        expect(autoChecking.announcement()).toBe('');
    });

    it('makes the version and refresh icon one check action and swaps it out during active phases', async () => {
        const check = vi.fn();
        const { host, current, label, version, checkButton, announcement } = mountStatusItem(
            { phase: 'idle', origin: 'auto', version: null },
            '0.1.459',
            check,
        );
        const slot = host.querySelector('.update-status');
        expect(slot?.classList.contains('is-visible')).toBe(false);
        expect(version()).toBe('v0.1.459');
        expect(label()).toBeNull();
        expect(announcement()).toBe('');
        const versionEl = host.querySelector<HTMLElement>('.update-status-version');
        expect(versionEl?.getAttribute('tabindex')).toBeNull();

        const idleCheckButton = checkButton();
        expect(idleCheckButton).not.toBeNull();
        expect(versionEl?.closest('button')).toBe(idleCheckButton);
        expect(idleCheckButton?.getAttribute('aria-description')).toBe('about.version:{"version":"0.1.459"}');
        expect(idleCheckButton?.getAttribute('aria-label')).toBe('settings.checkForUpdates');
        expect(idleCheckButton?.querySelector('[data-icon="i-ph-arrows-clockwise"]')).not.toBeNull();
        expect(idleCheckButton?.closest('[data-tooltip]')?.getAttribute('data-tooltip')).toBe('settings.checkForUpdates');
        expect(idleCheckButton?.closest('[data-tooltip]')?.getAttribute('data-tooltip-usefulness')).toBe('always');
        versionEl?.click();
        expect(check).toHaveBeenCalledOnce();

        current.value = { phase: 'checking', origin: 'manual', version: null, percent: null, message: null };
        await nextTick();
        expect(host.querySelector('.update-status')).toBe(slot);
        expect(slot?.classList.contains('is-visible')).toBe(true);
        expect(version()).toBeNull();
        expect(checkButton()).toBeNull();
        expect(label()).toBe('updates.checkingStatus');

        current.value = { phase: 'no-update', origin: 'manual', version: '0.1.459', percent: null, message: null };
        await nextTick();
        expect(host.querySelector('.update-status')).toBe(slot);
        expect(slot?.classList.contains('is-visible')).toBe(false);
        expect(version()).toBe('v0.1.459');
        expect(checkButton()).not.toBeNull();
        expect(announcement()).toBe('');

        const blankVersion = mountStatusItem({ phase: 'idle', origin: 'auto', version: null }, '   ');
        expect(blankVersion.version()).toBeNull();
        expect(blankVersion.checkButton()?.hasAttribute('aria-description')).toBe(false);

        const source = readFileSync('app/modules/workspace-shell/components/AppUpdateStatusItem.vue', 'utf8');
        expect(source).toMatch(
            /\.update-status-control:focus-visible \{[^}]*box-shadow: inset 0 0 0 var\(--app-hairline-height\) var\(--app-toolbar-focus-ring\);/u,
        );
        expect(readFileSync('app/assets/css/main.css', 'utf8')).toMatch(
            /@media \(forced-colors: active\) \{[\s\S]*:focus-visible:not\([^)]+\) \{[\s\S]*outline: 2px solid Highlight !important;/u,
        );
        expect(source).toMatch(
            /@media \(width <= 640px\) \{[\s\S]*\.update-status-label,\s*\.update-status-version \{[^}]*display: none;/u,
        );
    });

    it('keeps the status slot and a tabular percentage through the digit boundaries and ready phase', async () => {
        const { host, current, announcement } = mountStatusItem({ phase: 'downloading', percent: 9 });
        const slot = host.querySelector('.update-status');
        const percentLabel = host.querySelector('.update-status-percent');
        const source = readFileSync('app/modules/workspace-shell/components/AppUpdateStatusItem.vue', 'utf8');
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

    it('renders available updates as an actionable download button inside the reserved slot without shifting the toolbar', async () => {
        const host = document.createElement('div');
        const current = ref<IAppUpdateStatus>({
            phase: 'available',
            origin: 'auto',
            version: '2.0.0',
            percent: null,
            message: null,
        });
        const download = vi.fn();
        const openReady = vi.fn();
        const app = createApp({
            render: () =>
                h(AppUpdateStatusItem, { status: current.value, appVersion: '1.2.3', onDownload: download, onOpenReady: openReady }),
        });
        app.component('AppTooltip', AppTooltip);
        app.component('AppIcon', AppIcon);
        app.mount(host);
        onTestFinished(() => app.unmount());

        const slot = host.querySelector('.update-status');
        expect(slot?.classList.contains('update-status--available')).toBe(true);
        const availableButton = host.querySelector<HTMLButtonElement>('button.update-status-control');
        expect(availableButton).not.toBeNull();
        expect(availableButton?.textContent).toContain('updates.availableTitle');
        expect(availableButton?.getAttribute('aria-label')).toBe('updates.toolbarAvailableTooltip:{"version":"2.0.0"}');
        expect(availableButton?.querySelector('[data-icon="i-ph-download-simple"]')).not.toBeNull();
        availableButton?.click();
        expect(download).toHaveBeenCalledOnce();

        current.value = { ...current.value, phase: 'downloaded', percent: 100 };
        await nextTick();
        expect(host.querySelector('.update-status')).toBe(slot);
        host.querySelector<HTMLButtonElement>('button.update-status-control')?.click();
        expect(openReady).toHaveBeenCalledOnce();

        current.value = { ...current.value, phase: 'error', reason: 'download-failed', percent: null };
        await nextTick();
        host.querySelector<HTMLButtonElement>('button.update-status-control')?.click();
        expect(download).toHaveBeenCalledTimes(2);

        const shellSource = readFileSync('app/modules/workspace-shell/components/AppShellRoot.vue', 'utf8');
        expect(shellSource).not.toContain('AppUpdateToolbarButton');
    });

    it('preserves keyboard focus across status control swaps only when the status control owned focus', async () => {
        const host = document.createElement('div');
        document.body.append(host);
        const externalButton = document.createElement('button');
        document.body.append(externalButton);
        const current = ref<IAppUpdateStatus>({
            phase: 'idle',
            origin: 'auto',
            version: null,
            percent: null,
            message: null,
        });
        const app = createApp({
            render: () => h(AppUpdateStatusItem, { status: current.value, appVersion: '1.2.3' }),
        });
        app.component('AppTooltip', AppTooltip);
        app.component('AppIcon', AppIcon);
        app.mount(host);
        onTestFinished(() => {
            app.unmount();
            host.remove();
            externalButton.remove();
        });

        const checkButton = host.querySelector<HTMLButtonElement>('button.update-status-check-button');
        expect(checkButton).not.toBeNull();
        checkButton?.focus();
        expect(document.activeElement).toBe(checkButton);

        current.value = { phase: 'checking', origin: 'manual', version: null, percent: null, message: null };
        await nextTick();
        await nextTick();
        const checkingControl = host.querySelector<HTMLElement>('span.update-status-control');
        expect(checkingControl).not.toBeNull();
        expect(document.activeElement).toBe(checkingControl);

        current.value = { phase: 'available', origin: 'manual', version: '2.0.0', percent: null, message: null };
        await nextTick();
        await nextTick();
        const availableButton = host.querySelector<HTMLButtonElement>('button.update-status-control');
        expect(availableButton).not.toBeNull();
        expect(document.activeElement).toBe(availableButton);

        current.value = { ...current.value, phase: 'downloading', percent: 42 };
        await nextTick();
        await nextTick();
        const initialProgressControl = host.querySelector<HTMLElement>('span.update-status-control');
        expect(initialProgressControl).not.toBeNull();
        expect(document.activeElement).toBe(initialProgressControl);

        current.value = { ...current.value, phase: 'downloaded', percent: 100 };
        await nextTick();
        await nextTick();
        const readyButton = host.querySelector<HTMLButtonElement>('button.update-status-control');
        expect(readyButton).not.toBeNull();
        expect(document.activeElement).toBe(readyButton);

        current.value = { ...current.value, phase: 'error', reason: 'download-failed', percent: null };
        await nextTick();
        await nextTick();
        const retryButton = host.querySelector<HTMLButtonElement>('button.update-status-control');
        expect(retryButton).not.toBeNull();
        expect(document.activeElement).toBe(retryButton);

        current.value = { ...current.value, phase: 'downloading', reason: undefined, percent: 5 };
        await nextTick();
        await nextTick();
        const progressControl = host.querySelector<HTMLElement>('span.update-status-control');
        expect(progressControl).not.toBeNull();
        expect(document.activeElement).toBe(progressControl);

        current.value = { phase: 'no-update', origin: 'manual', version: '1.2.3', percent: null, message: null };
        await nextTick();
        await nextTick();
        const restoredCheckButton = host.querySelector<HTMLButtonElement>('button.update-status-check-button');
        expect(restoredCheckButton).not.toBeNull();
        expect(document.activeElement).toBe(restoredCheckButton);

        // When focus is elsewhere, a phase swap must not steal focus.
        externalButton.focus();
        expect(document.activeElement).toBe(externalButton);
        current.value = { phase: 'downloaded', origin: 'auto', version: '2.0.0', percent: 100, message: null };
        await nextTick();
        await nextTick();
        expect(document.activeElement).toBe(externalButton);
    });

    it('omits the fixed-width status slot when updates are unsupported', () => {
        const unsupported = mountStatusItem({ phase: 'unsupported', origin: 'auto', version: null });
        expect(unsupported.host.querySelector('.update-status')).toBeNull();

        const shellSource = readFileSync('app/modules/workspace-shell/components/AppShellRoot.vue', 'utf8');
        expect(shellSource).toMatch(/<AppUpdateStatusItem\s+v-if="isUpdateSupported"/u);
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
            description?: string;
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
                return { id };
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
        updatesStatus.value = { ...updatesStatus.value, requestedHere: true };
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

        // Manual up-to-date results show a non-blocking toast only to the requesting window.
        activeToasts.clear();
        updatesStatus.value = {
            phase: 'no-update',
            origin: 'manual',
            version: '2.0.0',
            percent: null,
            message: null,
            requestedHere: false,
        };
        await nextTick();
        expect(activeToasts.size).toBe(0);

        updatesStatus.value = {
            phase: 'no-update',
            origin: 'auto',
            version: '2.0.0',
            percent: null,
            message: null,
            requestedHere: true,
        };
        await nextTick();
        expect(activeToasts.size).toBe(0);

        updatesDialog.value = {
            open: false,
            kind: 'status',
            phase: 'no-update',
            version: '2.0.0',
            percent: null,
            message: null,
            failure: null,
        };
        updatesStatus.value = {
            phase: 'no-update',
            origin: 'manual',
            version: '2.0.0',
            percent: null,
            message: null,
            requestedHere: true,
        };
        await nextTick();
        expect([...activeToasts.values()].map((toast) => [toast.title, toast.color, toast.description])).toEqual([
            ['updates.upToDateTitle', 'success', 'updates.upToDateDescription:{"version":"2.0.0"}'],
        ]);

        // Starting another check removes the earlier up-to-date toast cleanly.
        updatesStatus.value = {
            phase: 'checking',
            origin: 'manual',
            version: null,
            percent: null,
            message: null,
            requestedHere: true,
        };
        await nextTick();
        expect(activeToasts.size).toBe(0);

        // Returning to stable uses the informational channel notice toast instead of a modal.
        updatesDialog.value = {
            open: false,
            kind: 'status',
            phase: 'no-update',
            version: '2.0.1-nightly.1',
            percent: null,
            message: 'You will stay on 2.0.1-nightly.1 until a newer stable version is available.',
            failure: null,
        };
        updatesStatus.value = {
            phase: 'no-update',
            origin: 'manual',
            version: '2.0.1-nightly.1',
            percent: null,
            message: null,
            requestedHere: true,
        };
        await nextTick();
        expect([...activeToasts.values()].map((toast) => [toast.title, toast.color, toast.description])).toEqual([
            ['settings.updates', 'info', 'You will stay on 2.0.1-nightly.1 until a newer stable version is available.'],
        ]);
    });
});
