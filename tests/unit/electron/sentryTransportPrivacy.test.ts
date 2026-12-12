import { createRequire } from 'node:module';
import type { BaseTransportOptions, Client, Event } from '@sentry/core';
import type { ElectronMainOptions, NodeClient } from '@sentry/electron/main';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { privacyCanaries } from '@tests/helpers/diagnosticsPrivacyFixture';
import { genuineAppFrame, sentryPrivacyFixture } from '@tests/helpers/sentryPrivacyFixture';

const sink = vi.hoisted(() => ({
    mainClient: undefined as Client | undefined,
    mainBodies: [] as Buffer[],
    webBodies: [] as Buffer[],
}));

vi.mock('electron', () => ({ app: { isPackaged: true, getVersion: () => '1.2.3' } }));
vi.mock('@sentry/electron/main', async () => {
    const { createTransport } = await import('@sentry/core');
    // Electron's main SDK constructs a NodeClient. The test supplies the Electron
    // startup adapter and network sink while using that client's real capture pipeline.
    const localRequire = createRequire(import.meta.url);
    const requireFromElectronSdk = createRequire(localRequire.resolve('@sentry/electron/main'));
    const sdk = requireFromElectronSdk('@sentry/node') as { NodeClient: typeof NodeClient };
    return {
        IPCMode: { Classic: 1 },
        init: (options: ElectronMainOptions) => {
            const { transport } = options;
            if (!transport) {
                throw new Error('Expected the configured Electron Sentry transport');
            }
            sink.mainClient = new sdk.NodeClient({ ...options, transport, integrations: [], stackParser: () => [] });
            sink.mainClient.init();
        },
        makeElectronTransport: (options: BaseTransportOptions) =>
            createTransport(options, async ({ body }) => {
                sink.mainBodies.push(typeof body === 'string' ? Buffer.from(body, 'utf8') : Buffer.from(body));
                return { statusCode: 200 };
            }),
    };
});

describe('configured Sentry error envelope privacy', () => {
    const dsn = 'https://public@sentry.invalid/1';
    let client: Client | undefined;

    afterEach(async () => {
        await client?.close(2000);
        client = undefined;
        sink.mainBodies.length = 0;
        sink.webBodies.length = 0;
        sink.mainClient = undefined;
        vi.unstubAllGlobals();
    });

    it.each(['Electron main', 'hosted browser'] as const)('scrubs canaries through the %s transport', async (target) => {
        let bodies: Buffer[];
        if (target === 'Electron main') {
            vi.stubGlobal('__EVB_SENTRY_DSN__', dsn);
            const main = await import('@electron/features/diagnostics/sentry');
            main.setMainDiagnosticsPreference('granted');
            await vi.dynamicImportSettled();
            client = sink.mainClient;
            bodies = sink.mainBodies;
        } else {
            const fetch = vi.fn(async (_url: unknown, request: { body: string | Uint8Array }) => {
                sink.webBodies.push(Buffer.from(request.body));
                return new Response(null, { status: 200 });
            });
            vi.stubGlobal('fetch', fetch);
            const reporter = await import('@app/utils/failureReporter');
            reporter.initializeRendererDiagnostics({ dsn, release: 'evb-viewer-web@1.2.3', environment: 'production' });
            reporter.setRendererDiagnosticsPreference('granted');
            await vi.dynamicImportSettled();
            client = (await import('@sentry/browser')).getClient();
            bodies = sink.webBodies;
        }
        expect(client).toBeDefined();
        if (!client) {
            throw new Error('Expected an initialized Sentry client');
        }
        expect(client.getOptions().enabled).toBe(true);

        const { event, attachments } = sentryPrivacyFixture();
        const eventId = client.captureEvent(event as unknown as Event, { attachments });
        await expect(client.flush(2000)).resolves.toBe(true);

        expect(bodies).toHaveLength(1);
        const payload = bodies[0]!.toString('utf8');
        for (const canary of [...privacyCanaries, 'bad-pdf-header-only-v1', 'replay.v1.json', 'replayReceipt']) {
            expect(payload).not.toContain(canary);
        }

        const [header, itemHeader, item, ...remainingItems] = payload.split('\n');
        expect(JSON.parse(header!)).toMatchObject({ event_id: eventId });
        expect(JSON.parse(itemHeader!)).toMatchObject({ type: 'event' });
        expect(remainingItems).toEqual([]);
        expect(JSON.parse(item!)).toMatchObject({
            message: 'Application error',
            tags: { diagnostic_code: 'MAIN_SAVE_FAILED' },
            exception: {
                values: [
                    {
                        stacktrace: {
                            frames: expect.arrayContaining([
                                { filename: genuineAppFrame, abs_path: genuineAppFrame, function: 'persistDocument', lineno: 1 },
                            ]),
                        },
                    },
                ],
            },
        });
    });
});
