import { readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { app } from 'electron';
import { isNightlyVersion } from '@contracts/releaseChannels.mjs';
import { resolveApplicationVersion } from '@electron/appVersion';
import { parseClientDiagnosticsPreference, type TClientDiagnosticsPreference } from '@contracts/diagnostics/diagnosticsPreference';
import { beforeSendSentryEvent } from '@contracts/diagnostics/scrubSentryEvent';
import { captureMainFailure, registerMainFailureCaptureSender, setMainFailureCaptureState } from '@electron/utils/captureMainFailure';

declare const __EVB_SENTRY_DSN__: string | undefined;

const SENTRY_DSN = typeof __EVB_SENTRY_DSN__ === 'string' ? __EVB_SENTRY_DSN__ : '';
const STARTUP_CRASH_MARKER_FILE_NAME = 'startup-crash-marker.json';
// The app installs its own uncaught-exception and unhandled-rejection handlers,
// which report through the logger. Everything else in the SDK default set
// (breadcrumbs, screenshots, local variables, source context, sessions,
// tracing) is left out.
const MAIN_INTEGRATIONS = new Set([
    'Context',
    'ElectronContext',
    'EventFilters',
    'FunctionToString',
    'LinkedErrors',
    'NormalizePaths',
    'SentryMinidump',
]);

type TSentryClientGetter = () => { getOptions: () => { enabled?: boolean } } | undefined;

let preference: TClientDiagnosticsPreference = 'unknown';
let sdkLoad: Promise<void> | null = null;
let loadedGetClient: TSentryClientGetter | null = null;

function isReportingEnabled() {
    return preference === 'granted' && SENTRY_DSN !== '';
}

function markerPath() {
    return join(app.getPath('userData'), STARTUP_CRASH_MARKER_FILE_NAME);
}

async function loadSdk() {
    const [Sentry, sentryCore] = await Promise.all([import('@sentry/electron/main'), import('@sentry/core')]);
    if (!isReportingEnabled()) {
        return;
    }
    const version = resolveApplicationVersion(app);
    Sentry.init({
        dsn: SENTRY_DSN,
        release: `evb-viewer-desktop@${version}`,
        environment: !app.isPackaged ? 'development' : isNightlyVersion(version) ? 'nightly' : 'production',
        enabled: true,
        ipcMode: Sentry.IPCMode.Classic,
        sendDefaultPii: false,
        skipOpenTelemetrySetup: true,
        integrations: (defaults) => defaults.filter((integration) => MAIN_INTEGRATIONS.has(integration.name)),
        beforeSend: beforeSendSentryEvent,
        beforeBreadcrumb: () => null,
        transport: (options) => {
            const transport = Sentry.makeElectronTransport(options);
            return {
                send: (envelope) => (isReportingEnabled() ? transport.send(envelope) : Promise.resolve({})),
                flush: (timeout) => transport.flush(timeout),
            };
        },
    });
    loadedGetClient = sentryCore.getClient;
    registerMainFailureCaptureSender(sentryCore.captureException);
}

/** Loads the SDK on consent and updates the client if it is already initialized. */
export function setMainDiagnosticsPreference(value: unknown) {
    preference = parseClientDiagnosticsPreference(value);
    const client = loadedGetClient?.();
    if (client) {
        client.getOptions().enabled = isReportingEnabled();
        setMainFailureCaptureState(preference, null);
        return;
    }
    if (isReportingEnabled() && sdkLoad === null) {
        sdkLoad = loadSdk();
        const clearLoad = () => {
            sdkLoad = null;
        };
        void sdkLoad.then(clearLoad, clearLoad);
    }
    setMainFailureCaptureState(preference, isReportingEnabled() ? sdkLoad : null);
}

export function getMainDiagnosticsPreference() {
    return preference;
}

/**
 * Until the SDK initializes, a fatal exception can end the process before its
 * report can be sent. With consent, write it synchronously for the next launch.
 */
export function installStartupCrashMarker() {
    const monitor = (error: Error) => {
        if (loadedGetClient !== null || !isReportingEnabled()) {
            return;
        }
        try {
            writeFileSync(
                markerPath(),
                JSON.stringify({
                    name: error.name,
                    message: error.message,
                    stack: error.stack ?? '',
                }),
            );
        } catch {
            // A marker is best effort; the crash itself proceeds unchanged.
        }
    };
    process.on('uncaughtExceptionMonitor', monitor);
    return () => {
        process.off('uncaughtExceptionMonitor', monitor);
    };
}

/** Runs once per launch in the primary instance: the marker is always removed, and sent only with consent. */
export function consumeStartupCrashMarker() {
    const path = markerPath();
    let marker: unknown;
    try {
        const payload = readFileSync(path, 'utf8');
        rmSync(path, { force: true });
        marker = JSON.parse(payload);
    } catch {
        return;
    }
    if (!isReportingEnabled() || typeof marker !== 'object' || marker === null) {
        return;
    }
    const { name, message, stack } = marker as Record<string, unknown>;
    const error = new Error(typeof message === 'string' ? message : 'Startup crash');
    error.name = typeof name === 'string' ? name : 'Error';
    if (typeof stack === 'string' && stack !== '') {
        error.stack = stack;
    }
    captureMainFailure({
        code: 'MAIN_STARTUP_CRASH',
        message: error.message,
        cause: error,
        severity: 'fatal',
    });
}
