import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
const sdk = vi.hoisted(() => ({
    captureException: vi.fn(),
    client: null as { getOptions: () => { enabled?: boolean } } | null,
    init: vi.fn(),
    options: null as null | {
        enabled?: boolean;
        transport?: (options: Record<string, unknown>) => {
            send: (envelope: unknown) => Promise<unknown>;
            flush: (timeout?: number) => Promise<boolean>;
        };
    },
    profilePath: '',
    send: vi.fn(),
}));

vi.mock('electron', () => ({
    app: {
        getPath: () => sdk.profilePath,
        getVersion: () => '0.0.0',
        isPackaged: true,
    },
}));
vi.mock('@sentry/core', () => ({
    captureException: sdk.captureException,
    getClient: () => sdk.client,
}));

async function importWithDsn() {
    vi.stubGlobal('__EVB_SENTRY_DSN__', 'https://public@sentry.invalid/1');
    return import('@electron/features/diagnostics/sentry');
}

describe('main diagnostics consent', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.doMock('@sentry/electron/main', () => ({
            IPCMode: { Classic: 1 },
            makeElectronTransport: () => ({
                send: sdk.send,
                flush: vi.fn(async () => true),
            }),
            init: (options: NonNullable<typeof sdk.options>) => {
                sdk.options = options;
                sdk.init(options);
                sdk.client = { getOptions: () => options };
            },
        }));
        sdk.client = null;
        sdk.init.mockClear();
        sdk.captureException.mockClear();
        sdk.options = null;
        sdk.send.mockReset();
        sdk.profilePath = mkdtempSync(join(tmpdir(), 'evb-diagnostics-consent-'));
    });

    afterEach(() => {
        vi.doUnmock('@sentry/electron/main');
        vi.unstubAllGlobals();
        rmSync(sdk.profilePath, { recursive: true, force: true });
    });

    it.each(['unknown', 'denied'] as const)('never transmits diagnostics while consent is %s', async (preference) => {
        const diagnostics = await importWithDsn();
        const { captureMainFailure } = await import('@electron/utils/captureMainFailure');
        const markerPath = join(sdk.profilePath, 'startup-crash-marker.json');
        writeFileSync(markerPath, JSON.stringify({ name: 'Error', message: 'Previous startup crash' }));

        diagnostics.setMainDiagnosticsPreference(preference);
        diagnostics.consumeStartupCrashMarker();
        captureMainFailure({ code: 'MAIN_TEST_FAILURE', message: 'A safe test error' });
        const disarm = diagnostics.installStartupCrashMarker();
        try {
            process.emit('uncaughtExceptionMonitor', new Error('Unconsented startup crash'), 'uncaughtException');
        } finally {
            disarm();
        }
        await vi.dynamicImportSettled();

        expect(existsSync(markerPath)).toBe(false);
        expect(sdk.init).not.toHaveBeenCalled();
        expect(sdk.captureException).not.toHaveBeenCalled();
        expect(sdk.send).not.toHaveBeenCalled();
    });

    it('does not retain or retry a failed envelope after consent is revoked', async () => {
        const diagnostics = await importWithDsn();
        diagnostics.setMainDiagnosticsPreference('granted');
        await vi.dynamicImportSettled();
        expect(sdk.options?.transport).toBeTypeOf('function');

        sdk.send.mockRejectedValueOnce(new Error('offline'));
        const transport = sdk.options!.transport!({ url: 'https://sentry.invalid' });
        const envelope = { event_id: '0'.repeat(32) };
        await expect(transport.send(envelope)).rejects.toThrow('offline');
        expect(sdk.send).toHaveBeenCalledOnce();

        diagnostics.setMainDiagnosticsPreference('denied');
        await transport.send(envelope);
        expect(sdk.send).toHaveBeenCalledOnce();
    });

    it('skips SDK initialization and discards queued failures when consent is withdrawn during imports', async () => {
        const gate = deferred();
        vi.doMock('@sentry/electron/main', async () => {
            await gate.promise;
            return { init: sdk.init, IPCMode: { Classic: 1 } };
        });
        const diagnostics = await importWithDsn();
        const { captureMainFailure } = await import('@electron/utils/captureMainFailure');
        diagnostics.setMainDiagnosticsPreference('granted');
        captureMainFailure({ code: 'MAIN_TEST_FAILURE', message: 'A safe test error' });
        diagnostics.setMainDiagnosticsPreference('denied');
        gate.resolve();
        await vi.dynamicImportSettled();

        expect(sdk.init).not.toHaveBeenCalled();
        expect(sdk.captureException).not.toHaveBeenCalled();

        diagnostics.setMainDiagnosticsPreference('granted');
        await vi.dynamicImportSettled();

        expect(sdk.init).toHaveBeenCalledOnce();
        expect(sdk.captureException).not.toHaveBeenCalled();
    });

    it('writes a crash marker synchronously during SDK startup and reports it on the next launch', async () => {
        const crashedLaunch = await importWithDsn();
        crashedLaunch.setMainDiagnosticsPreference('granted');
        const disarm = crashedLaunch.installStartupCrashMarker();
        const markerPath = join(sdk.profilePath, 'startup-crash-marker.json');
        try {
            const error = new TypeError('Early startup crash');
            process.emit('uncaughtExceptionMonitor', error, 'uncaughtException');
            expect(JSON.parse(readFileSync(markerPath, 'utf8'))).toEqual({ name: error.name, message: error.message, stack: error.stack });
            expect(sdk.init).not.toHaveBeenCalled();
        } finally {
            disarm();
            await vi.dynamicImportSettled();
        }

        vi.resetModules();
        const nextLaunch = await importWithDsn();
        nextLaunch.setMainDiagnosticsPreference('granted');
        nextLaunch.consumeStartupCrashMarker();

        expect(existsSync(markerPath)).toBe(false);
        expect(sdk.captureException).not.toHaveBeenCalled();
        await vi.dynamicImportSettled();
        expect(sdk.captureException).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({ name: 'TypeError', message: 'Early startup crash' }),
            expect.objectContaining({ captureContext: expect.objectContaining({ tags: { diagnostic_code: 'MAIN_STARTUP_CRASH' } }) }),
        );
    });

    it('handles a failed SDK import while consuming a startup crash marker', async () => {
        vi.doMock('@sentry/electron/main', () => {
            throw new Error('simulated sentry import failure');
        });
        const diagnostics = await importWithDsn();
        const markerPath = join(sdk.profilePath, 'startup-crash-marker.json');
        writeFileSync(markerPath, JSON.stringify({ name: 'Error', message: 'Previous startup crash' }));
        diagnostics.setMainDiagnosticsPreference('granted');
        diagnostics.consumeStartupCrashMarker();
        await vi.dynamicImportSettled();

        expect(existsSync(markerPath)).toBe(false);
        expect(sdk.captureException).not.toHaveBeenCalled();
    });
});

function deferred() {
    let resolve!: () => void;
    const promise = new Promise<void>((resolvePromise) => {
        resolve = resolvePromise;
    });
    return {
        promise,
        resolve,
    };
}

describe('renderer diagnostics SDK loading', () => {
    beforeEach(() => {
        vi.resetModules();
    });

    afterEach(() => {
        vi.doUnmock('@sentry/browser');
        vi.resetModules();
    });

    it('discards failures queued during SDK loading when consent is withdrawn', async () => {
        const gate = deferred();
        const rendererSdk = {
            captureException: vi.fn(),
            getClient: vi.fn(() => ({ getOptions: () => ({ enabled: true }) })),
            init: vi.fn(),
            makeFetchTransport: vi.fn(),
        };
        vi.doMock('@sentry/browser', async () => {
            await gate.promise;
            return rendererSdk;
        });
        const reporter = await import('@app/utils/failureReporter');
        reporter.initializeRendererDiagnostics({
            dsn: 'https://public@sentry.invalid/1',
            release: 'test',
            environment: 'test',
        });
        reporter.setRendererDiagnosticsPreference('granted');
        reporter.captureRendererFailure({
            code: 'RENDERER_TEST_FAILURE',
            local: {
                source: 'test',
                message: 'Safe local message',
            },
        });
        reporter.setRendererDiagnosticsPreference('denied');

        gate.resolve();
        await vi.dynamicImportSettled();

        expect(rendererSdk.captureException).not.toHaveBeenCalled();
    });
});
