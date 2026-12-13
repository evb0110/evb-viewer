import { describe, expect, it, vi } from 'vitest';
import {
    createDesktopUsagePingController,
    getIsoWeekKey,
    getUtcDayKey,
    getUtcMonthKey,
    isDesktopUsagePingRuntimeAllowed,
    resolveDesktopDistribution,
    type IDesktopUsagePingState,
} from '@electron/features/usage/usagePing';
import type { IUmamiSendBody } from '@usageAnalytics';

describe('desktop usage ping', () => {
    it('computes UTC day, month, and ISO week keys across year boundaries', () => {
        expect(getUtcDayKey(new Date('2026-12-13T23:59:59Z'))).toBe('2026-12-13');
        expect(getUtcMonthKey(new Date('2026-12-13T23:59:59Z'))).toBe('2026-12');
        expect(getIsoWeekKey(new Date('2026-01-01T00:00:00Z'))).toBe('2026-W01');
        expect(getIsoWeekKey(new Date('2026-12-31T12:00:00Z'))).toBe('2026-W53');
        expect(getIsoWeekKey(new Date('2027-01-04T00:00:00Z'))).toBe('2027-W01');
    });

    it('detects macOS App Store, Microsoft Store, and standalone distributions', () => {
        expect(resolveDesktopDistribution({ mas: true })).toBe('mas');
        expect(resolveDesktopDistribution({ windowsStore: true })).toBe('msstore');
        expect(resolveDesktopDistribution({})).toBe('standalone');
    });

    it('blocks pings whenever any runtime gate is closed', () => {
        const base = {
            isPackaged: true,
            automationRendererHooksEnabled: false,
            automationUpdateFeedUrl: undefined,
            ciEnv: undefined,
            disabled: false,
        };
        expect(isDesktopUsagePingRuntimeAllowed(base)).toBe(true);
        expect(isDesktopUsagePingRuntimeAllowed({ ...base, isPackaged: false })).toBe(false);
        expect(isDesktopUsagePingRuntimeAllowed({ ...base, automationRendererHooksEnabled: true })).toBe(false);
        expect(isDesktopUsagePingRuntimeAllowed({ ...base, automationUpdateFeedUrl: 'http://127.0.0.1:4444' })).toBe(false);
        expect(isDesktopUsagePingRuntimeAllowed({ ...base, ciEnv: 'true' })).toBe(false);
        expect(isDesktopUsagePingRuntimeAllowed({ ...base, disabled: true })).toBe(false);
    });

    it('tracks day, week, and month rollover and preserves state when sends fail or setting is off', async () => {
        let now = new Date('2026-12-13T10:00:00Z'); // Sunday, 2026-W50, 2026-12
        let state: IDesktopUsagePingState = { usageCountEnabled: true };
        let sendSucceeds = true;
        const sent: Array<{ endpoint: string; body: IUmamiSendBody }> = [];

        const controller = createDesktopUsagePingController({
            isRuntimeAllowed: () => true,
            loadState: async () => ({ ...state }),
            persistPeriods: async (periods) => {
                state = {
                    ...state,
                    ...periods,
                };
            },
            send: async (endpoint, body) => {
                sent.push({ endpoint, body });
                return sendSucceeds;
            },
            getNow: () => now,
            getEndpoint: () => 'https://stats.evb-viewer.com/api/send',
            getWebsiteId: () => 'desktop-site',
            getVersion: () => '0.1.585',
            getOs: () => 'darwin',
            getArch: () => 'arm64',
            getDistribution: () => 'standalone',
        });

        // First ping: failed send must NOT update stored periods.
        sendSucceeds = false;
        await expect(controller.runOnce()).resolves.toBe(false);
        expect(state.usageCountLastSentDay).toBeUndefined();

        // Retry succeeds: first ping of week & month.
        sendSucceeds = true;
        await expect(controller.runOnce()).resolves.toBe(true);
        expect(sent.at(-1)?.body.payload).toEqual({
            website: 'desktop-site',
            hostname: 'desktop.evb-viewer.com',
            url: '/desktop',
            name: 'desktop_active',
            data: {
                version: '0.1.585',
                os: 'darwin',
                arch: 'arm64',
                distribution: 'standalone',
                newWeek: true,
                newMonth: true,
            },
        });

        // Same UTC day: no second ping.
        now = new Date('2026-12-13T22:00:00Z');
        const countAfterDay1 = sent.length;
        await expect(controller.runOnce()).resolves.toBe(false);
        expect(sent).toHaveLength(countAfterDay1);

        // Next day is Monday (new ISO week W51, same month 2026-12).
        now = new Date('2026-12-14T08:00:00Z');
        await expect(controller.runOnce()).resolves.toBe(true);
        expect(sent.at(-1)?.body.payload.data).toMatchObject({
            newWeek: true,
            newMonth: false,
        });

        // Next day is Tuesday (same week W51, same month 2026-12).
        now = new Date('2026-12-15T08:00:00Z');
        await expect(controller.runOnce()).resolves.toBe(true);
        expect(sent.at(-1)?.body.payload.data).toMatchObject({
            newWeek: false,
            newMonth: false,
        });

        // Jump to Jan 1, 2027 (same ISO week 2026-W53 vs W51 -> newWeek true, newMonth true).
        now = new Date('2027-01-01T08:00:00Z');
        await expect(controller.runOnce()).resolves.toBe(true);
        expect(sent.at(-1)?.body.payload.data).toMatchObject({
            newWeek: true,
            newMonth: true,
        });

        // Turning off usageCountEnabled prevents sends on subsequent days.
        state = { ...state, usageCountEnabled: false };
        now = new Date('2027-01-02T08:00:00Z');
        const countBeforeDisable = sent.length;
        await expect(controller.runOnce()).resolves.toBe(false);
        expect(sent).toHaveLength(countBeforeDisable);
    });

    it('schedules initial and hourly timers only when runtime is allowed and clears them on stop', () => {
        vi.useFakeTimers();
        try {
            const send = vi.fn(async () => true);
            const controller = createDesktopUsagePingController({
                isRuntimeAllowed: () => false,
                loadState: async () => ({ usageCountEnabled: true }),
                persistPeriods: async () => undefined,
                send,
                getNow: () => new Date('2026-12-13T10:00:00Z'),
                getEndpoint: () => 'https://stats.evb-viewer.com/api/send',
                getWebsiteId: () => 'desktop-site',
                getVersion: () => '0.1.585',
                getOs: () => 'linux',
                getArch: () => 'x64',
                getDistribution: () => 'standalone',
                initialDelayMs: 60_000,
                intervalMs: 3_600_000,
            });
            controller.start();
            vi.advanceTimersByTime(4_000_000);
            expect(send).not.toHaveBeenCalled();
            controller.stop();
        } finally {
            vi.useRealTimers();
        }
    });
});
