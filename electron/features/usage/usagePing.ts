import { app, net } from 'electron';
import type { ISettingsData } from '@contracts/shared';
import { resolveApplicationVersion } from '@electron/appVersion';
import { runtimeConfig } from '@electron/runtimeConfig';
import { loadSettings, updateSettings } from '@electron/settings';
import { createLogger } from '@electron/utils/createLogger';
import { getErrorMessage } from '@electron/utils/error';
import { buildUmamiPayload, sendUsageEvent, type IUmamiSendBody } from '@usageAnalytics';
import { USAGE_ANALYTICS_DEFAULT_ENDPOINT, USAGE_ANALYTICS_DESKTOP_HOSTNAME, USAGE_ANALYTICS_WEBSITE_IDS } from '@usageAnalytics/defaults';

const logger = createLogger('usage-ping');
const INITIAL_PING_DELAY_MS = 60_000;
const PING_POLL_INTERVAL_MS = 60 * 60_000;

export type TDesktopDistribution = 'mas' | 'msstore' | 'standalone';

export interface IDesktopUsagePingState {
    readonly usageCountEnabled: boolean;
    readonly usageCountLastSentDay?: string;
    readonly usageCountLastSentWeek?: string;
    readonly usageCountLastSentMonth?: string;
}

export interface IDesktopUsagePingDeps {
    readonly isRuntimeAllowed: () => boolean;
    readonly loadState: () => Promise<IDesktopUsagePingState>;
    readonly persistPeriods: (periods: {
        readonly usageCountLastSentDay: string;
        readonly usageCountLastSentWeek: string;
        readonly usageCountLastSentMonth: string;
    }) => Promise<void>;
    readonly send: (endpoint: string, body: IUmamiSendBody) => Promise<boolean>;
    readonly getNow: () => Date;
    readonly getEndpoint: () => string;
    readonly getWebsiteId: () => string;
    readonly getVersion: () => string;
    readonly getOs: () => string;
    readonly getArch: () => string;
    readonly getDistribution: () => TDesktopDistribution;
    readonly initialDelayMs?: number;
    readonly intervalMs?: number;
}

export interface IDesktopUsagePingController {
    start(): void;
    stop(): void;
    runOnce(): Promise<boolean>;
}

export function getUtcDayKey(date: Date): string {
    const year = date.getUTCFullYear();
    const month = String(date.getUTCMonth() + 1).padStart(2, '0');
    const day = String(date.getUTCDate()).padStart(2, '0');
    return `${year}-${month}-${day}`;
}

export function getUtcMonthKey(date: Date): string {
    const year = date.getUTCFullYear();
    const month = String(date.getUTCMonth() + 1).padStart(2, '0');
    return `${year}-${month}`;
}

export function getIsoWeekKey(date: Date): string {
    const target = new Date(Date.UTC(date.getUTCFullYear(), date.getUTCMonth(), date.getUTCDate()));
    const dayNumber = target.getUTCDay() || 7;
    target.setUTCDate(target.getUTCDate() + 4 - dayNumber);
    const yearStart = new Date(Date.UTC(target.getUTCFullYear(), 0, 1));
    const weekNumber = Math.ceil(((target.getTime() - yearStart.getTime()) / 86_400_000 + 1) / 7);
    return `${target.getUTCFullYear()}-W${String(weekNumber).padStart(2, '0')}`;
}

export function resolveDesktopDistribution(
    proc: { readonly mas?: boolean; readonly windowsStore?: boolean } = process,
): TDesktopDistribution {
    if (proc.mas) {
        return 'mas';
    }
    if (proc.windowsStore) {
        return 'msstore';
    }
    return 'standalone';
}

export function isDesktopUsagePingRuntimeAllowed(options: {
    readonly isPackaged: boolean;
    readonly automationRendererHooksEnabled: boolean;
    readonly automationUpdateFeedUrl: string | undefined;
    readonly ciEnv: string | undefined;
    readonly disabled: boolean;
}): boolean {
    if (!options.isPackaged) {
        return false;
    }
    if (options.automationRendererHooksEnabled || Boolean(options.automationUpdateFeedUrl)) {
        return false;
    }
    if (Boolean(options.ciEnv) || options.disabled) {
        return false;
    }
    return true;
}

export function createDesktopUsagePingController(deps: IDesktopUsagePingDeps): IDesktopUsagePingController {
    let initialTimer: ReturnType<typeof setTimeout> | null = null;
    let pollTimer: ReturnType<typeof setInterval> | null = null;
    let stopped = false;
    let inFlight: Promise<boolean> | null = null;

    const initialDelayMs = deps.initialDelayMs ?? INITIAL_PING_DELAY_MS;
    const intervalMs = deps.intervalMs ?? PING_POLL_INTERVAL_MS;

    async function executePing(): Promise<boolean> {
        if (stopped || !deps.isRuntimeAllowed()) {
            return false;
        }

        const state = await deps.loadState();
        if (stopped || state.usageCountEnabled === false) {
            return false;
        }

        const now = deps.getNow();
        const dayKey = getUtcDayKey(now);
        if (state.usageCountLastSentDay === dayKey) {
            return false;
        }

        const weekKey = getIsoWeekKey(now);
        const monthKey = getUtcMonthKey(now);
        const endpoint = deps.getEndpoint();
        const websiteId = deps.getWebsiteId();
        if (!endpoint || !websiteId) {
            return false;
        }

        const body = buildUmamiPayload({
            websiteId,
            hostname: USAGE_ANALYTICS_DESKTOP_HOSTNAME,
            path: '/desktop',
            name: 'desktop_active',
            data: {
                version: deps.getVersion(),
                os: deps.getOs(),
                arch: deps.getArch(),
                distribution: deps.getDistribution(),
                newWeek: state.usageCountLastSentWeek !== weekKey,
                newMonth: state.usageCountLastSentMonth !== monthKey,
            },
        });

        const ok = await deps.send(endpoint, body);
        if (!ok || stopped) {
            return false;
        }

        await deps.persistPeriods({
            usageCountLastSentDay: dayKey,
            usageCountLastSentWeek: weekKey,
            usageCountLastSentMonth: monthKey,
        });
        return true;
    }

    function runOnce(): Promise<boolean> {
        if (inFlight) {
            return inFlight;
        }
        inFlight = executePing()
            .catch((error: unknown) => {
                logger.warn('Desktop usage ping skipped after error', { errorMessage: getErrorMessage(error) });
                return false;
            })
            .finally(() => {
                inFlight = null;
            });
        return inFlight;
    }

    function stop() {
        stopped = true;
        if (initialTimer !== null) {
            clearTimeout(initialTimer);
            initialTimer = null;
        }
        if (pollTimer !== null) {
            clearInterval(pollTimer);
            pollTimer = null;
        }
    }

    function start() {
        stopped = false;
        if (initialTimer !== null || pollTimer !== null || !deps.isRuntimeAllowed()) {
            return;
        }
        initialTimer = setTimeout(() => {
            initialTimer = null;
            void runOnce();
        }, initialDelayMs);
        initialTimer.unref?.();

        pollTimer = setInterval(() => {
            void runOnce();
        }, intervalMs);
        pollTimer.unref?.();
    }

    return {
        start,
        stop,
        runOnce,
    };
}

let activeController: IDesktopUsagePingController | null = null;

function createDefaultController(): IDesktopUsagePingController {
    return createDesktopUsagePingController({
        isRuntimeAllowed: () =>
            isDesktopUsagePingRuntimeAllowed({
                isPackaged: app.isPackaged,
                automationRendererHooksEnabled: runtimeConfig.automationRendererHooksEnabled,
                automationUpdateFeedUrl: runtimeConfig.test.e2eUpdateFeedUrl,
                ciEnv: process.env.CI,
                disabled: runtimeConfig.usagePingDisabled,
            }),
        loadState: async () => {
            const settings: ISettingsData = await loadSettings();
            return {
                usageCountEnabled: settings.usageCountEnabled,
                ...(settings.usageCountLastSentDay ? { usageCountLastSentDay: settings.usageCountLastSentDay } : {}),
                ...(settings.usageCountLastSentWeek ? { usageCountLastSentWeek: settings.usageCountLastSentWeek } : {}),
                ...(settings.usageCountLastSentMonth ? { usageCountLastSentMonth: settings.usageCountLastSentMonth } : {}),
            };
        },
        persistPeriods: async (periods) => {
            await updateSettings(() => periods);
        },
        send: (endpoint, body) => sendUsageEvent(endpoint, body, (url, init) => net.fetch(url, init)),
        getNow: () => new Date(),
        getEndpoint: () => runtimeConfig.usagePingEndpoint || USAGE_ANALYTICS_DEFAULT_ENDPOINT,
        getWebsiteId: () => runtimeConfig.usagePingWebsiteId || USAGE_ANALYTICS_WEBSITE_IDS.desktop,
        getVersion: () => resolveApplicationVersion(app),
        getOs: () => process.platform,
        getArch: () => process.arch,
        getDistribution: () => resolveDesktopDistribution(process),
    });
}

export function initializeUsagePing() {
    if (activeController) {
        return;
    }
    activeController = createDefaultController();
    activeController.start();
}

export function shutdownUsagePing() {
    if (!activeController) {
        return;
    }
    activeController.stop();
    activeController = null;
}
