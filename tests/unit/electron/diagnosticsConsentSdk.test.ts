import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import type * as Fs from 'node:fs';
const sdk = vi.hoisted(() => ({
    captureException: vi.fn(),
    client: null as {getOptions: () => {enabled?: boolean}} | null,
    getClient: vi.fn(),
    init: vi.fn(),
    options: null as null | {
        enabled?: boolean;
        transport?: (options: Record<string, unknown>) => {
            send: (envelope: unknown) => Promise<unknown>;
            flush: (timeout?: number) => Promise<boolean>;
        };
    },
    readFileSync: vi.fn(),
    rmSync: vi.fn(),
    send: vi.fn(),
    useMockFs: false,
}));

vi.mock('node:fs', async (importOriginal) => {
    const actual = await importOriginal<typeof Fs>();
    return {
        ...actual,
        readFileSync: (...args: Parameters<typeof actual.readFileSync>) =>
            sdk.useMockFs ? sdk.readFileSync(...args) : actual.readFileSync(...args),
        rmSync: (...args: Parameters<typeof actual.rmSync>) => (sdk.useMockFs ? sdk.rmSync(...args) : actual.rmSync(...args)),
    };
});

vi.mock('electron', () => ({
    app: {
        getPath: () => '/tmp/evb-diagnostics-consent-test',
        getVersion: () => '0.0.0',
        isPackaged: true,
    },
}));
vi.mock('@sentry/core', () => ({
    captureException: sdk.captureException,
    getClient: () => {
        sdk.getClient();
        return sdk.client;
    },
}));
vi.mock('@sentry/electron/main', () => ({
    IPCMode: {Classic: 1},
    makeElectronTransport: () => ({
        send: sdk.send,
        flush: vi.fn(async () => true),
    }),
    init: (options: {enabled?: boolean}) => {
        sdk.options = options as typeof sdk.options;
        sdk.init(options);
        sdk.client = {getOptions: () => options};
    },
}));

async function importWithDsn() {
    vi.stubGlobal('__EVB_SENTRY_DSN__', 'https://public@sentry.invalid/1');
    return import('@electron/features/diagnostics/sentry');
}

describe('main diagnostics consent', () => {
    beforeEach(() => {
        vi.resetModules();
        sdk.client = null;
        sdk.getClient.mockClear();
        sdk.init.mockClear();
        sdk.captureException.mockClear();
        sdk.options = null;
        sdk.send.mockReset();
        sdk.readFileSync.mockReset();
        sdk.rmSync.mockReset();
        sdk.useMockFs = false;
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it.each(['denied'] as const)('never loads the SDK while consent is %s', async (preference) => {
        const diagnostics = await importWithDsn();

        diagnostics.setMainDiagnosticsPreference(preference);
        await vi.dynamicImportSettled();

        expect(sdk.init).not.toHaveBeenCalled();
        expect(sdk.getClient).not.toHaveBeenCalled();
        expect(sdk.captureException).not.toHaveBeenCalled();
    });

    it('does not retain or retry a failed envelope after consent is revoked', async () => {
        const diagnostics = await importWithDsn();
        diagnostics.setMainDiagnosticsPreference('granted');
        await vi.dynamicImportSettled();
        expect(sdk.options?.transport).toBeTypeOf('function');

        sdk.send.mockRejectedValueOnce(new Error('offline'));
        const transport = sdk.options!.transport!({url: 'https://sentry.invalid'});
        const envelope = {event_id: '0'.repeat(32)};
        await expect(transport.send(envelope)).rejects.toThrow('offline');
        expect(sdk.send).toHaveBeenCalledOnce();

        diagnostics.setMainDiagnosticsPreference('denied');
        await transport.send(envelope);
        expect(sdk.send).toHaveBeenCalledOnce();
    });

    it('discards main-process failures queued during SDK loading when consent is withdrawn', async () => {
        const {captureMainFailure, setMainFailureCaptureState} = await import('@electron/utils/captureMainFailure');
        let resolveLoad!: () => void;
        const load = new Promise<void>((resolve) => {
            resolveLoad = resolve;
        });
        setMainFailureCaptureState('granted', load);
        captureMainFailure({
            code: 'MAIN_TEST_FAILURE',
            message: 'A safe test error',
        });
        setMainFailureCaptureState('denied', null);
        resolveLoad();
        await load;
        await Promise.resolve();

        expect(sdk.captureException).not.toHaveBeenCalled();
    });

    it('keeps waitForMainDiagnosticsReady nonfatal when SDK startup fails', async () => {
        vi.resetModules();
        vi.doMock('@sentry/electron/main', () => {
            throw new Error('simulated sentry import failure');
        });
        try {
            const diagnostics = await importWithDsn();
            diagnostics.setMainDiagnosticsPreference('granted');
            await expect(diagnostics.waitForMainDiagnosticsReady()).resolves.toBeUndefined();
        } finally {
            vi.doUnmock('@sentry/electron/main');
        }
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
            getClient: vi.fn(() => ({getOptions: () => ({enabled: true})})),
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
