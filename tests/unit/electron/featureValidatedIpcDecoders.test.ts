import { describe, expect, it, vi } from 'vitest';
import { PLATFORM_FEATURE_REGISTRY } from '@contracts/platformApiDescriptor';
import { SYSTEM_PLATFORM_FEATURE } from '@contracts/systemPlatformFeature';
import type { TAnyDefinedPlatformFeature } from '@contracts/platformFeature';
import { registerPlatformFeatureHandlers } from '@electron/platform-ipc/validatedIpcRegistrar';
import {
    assertValidatedRegistrarCases,
    createFeatureRegistrarCases,
    createHarnessEvent,
    createValidatedRegistrarHarness,
} from '@tests/unit/electron/helpers/validatedIpcRegistrarHarness';

const mocks = vi.hoisted(() => ({ isTrustedIpcInvokeSender: vi.fn(() => true) }));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        on: vi.fn(),
    },
    BrowserWindow: { fromWebContents: vi.fn(() => null) },
    ipcMain: { handle: vi.fn() },
}));
vi.mock('@electron/platform-ipc/trustedIpcSender', () => mocks);

function createServiceDouble() {
    type TServiceMethod = ReturnType<typeof vi.fn>;
    const methods: Record<string, TServiceMethod> = {};
    return new Proxy(methods, {
        get(target, property) {
            const key = typeof property === 'symbol' ? property.toString() : property;
            target[key] ??= vi.fn(async () => undefined);
            return target[key];
        },
    });
}

describe('feature validated IPC decoders', () => {
    it('exhaustively validates every generated feature registrar tuple and forwards exact event senderFrame to sender-context bindings', async () => {
        for (const registeredFeature of PLATFORM_FEATURE_REGISTRY) {
            const feature: TAnyDefinedPlatformFeature = registeredFeature;
            const service = createServiceDouble();
            const handlers = createValidatedRegistrarHarness({
                channels: feature.invokeChannels,
                codecs: feature.ipcCodecs,
                register: (registrar, bindings) => {
                    const registrarAdapter: Parameters<typeof registerPlatformFeatureHandlers>[0] = {
                        handle: (channel, handler) => {
                            Reflect.apply(registrar.handle, registrar, [channel, handler]);
                        },
                    };
                    registerPlatformFeatureHandlers(registrarAdapter, feature, bindings);
                },
                service,
            });
            const cases = createFeatureRegistrarCases(feature);
            await assertValidatedRegistrarCases({
                cases,
                channels: feature.invokeChannels,
                handlers,
                setTrusted: (trusted) => mocks.isTrustedIpcInvokeSender.mockReturnValue(trusted),
            });

            // Verify every sender-context method receives the exact concrete event.senderFrame object.
            mocks.isTrustedIpcInvokeSender.mockReturnValue(true);
            for (const spec of Object.values(feature.methods)) {
                if (spec.kind === 'sync' || 'local' in spec || spec.main.context !== 'sender') {
                    continue;
                }
                const matchingCase = cases.find((testCase) => testCase.channel === spec.channel)!;
                const handler = handlers.get(spec.channel)!;
                const methodSpy = service[spec.main.method]!;
                methodSpy.mockClear();
                const event = createHarnessEvent(19);
                await handler(event, ...matchingCase.validArgs);
                expect(methodSpy).toHaveBeenCalledOnce();
                const receivedContext = methodSpy.mock.calls[0]?.[0] as { sender: unknown; senderId: number; senderFrame?: unknown };
                expect(receivedContext.sender).toBe(event.sender);
                expect(receivedContext.senderId).toBe(19);
                expect(receivedContext.senderFrame).toBe(event.senderFrame);
            }
        }
    });

    it('accepts optional leaseId on system:rendererHeavyWork:release while rejecting malformed ids', () => {
        const decodeArgs = SYSTEM_PLATFORM_FEATURE.ipcCodecs['system:rendererHeavyWork:release'].decodeArgs;

        expect(decodeArgs([{ cycleId: 'cycle-abort-1', retainDjvuDecoder: false }])).toEqual([
            { cycleId: 'cycle-abort-1', retainDjvuDecoder: false },
        ]);
        expect(decodeArgs([{ cycleId: 'cycle-abort-1', leaseId: 'rhw-1-1', retainDjvuDecoder: true }])).toEqual([
            { cycleId: 'cycle-abort-1', leaseId: 'rhw-1-1', retainDjvuDecoder: true },
        ]);
        expect(() => decodeArgs([{ cycleId: 'cycle-abort-1', leaseId: '', retainDjvuDecoder: false }])).toThrow();
        expect(() => decodeArgs([{ cycleId: '', retainDjvuDecoder: false }])).toThrow();
    });
});
