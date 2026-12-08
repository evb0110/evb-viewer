import {describe, expect, it, vi} from 'vitest';
import {PLATFORM_FEATURE_REGISTRY} from '@contracts/platformApiDescriptor';
import {SYSTEM_PLATFORM_FEATURE} from '@contracts/systemPlatformFeature';
import type {TAnyDefinedPlatformFeature} from '@contracts/platformFeature';
import {registerPlatformFeatureHandlers} from '@electron/platform-ipc/validatedIpcRegistrar';
import {
    assertValidatedRegistrarCases,
    createFeatureRegistrarCases,
    createValidatedRegistrarHarness,
} from '@tests/unit/electron/helpers/validatedIpcRegistrarHarness';

const mocks = vi.hoisted(() => ({isTrustedIpcInvokeSender: vi.fn(() => true)}));

vi.mock('electron', () => ({
    app: {
        isPackaged: false,
        on: vi.fn(),
    },
    BrowserWindow: {fromWebContents: vi.fn(() => null)},
    ipcMain: {handle: vi.fn()},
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
    it('exhaustively validates every generated feature registrar tuple', async () => {
        for (const registeredFeature of PLATFORM_FEATURE_REGISTRY) {
            const feature: TAnyDefinedPlatformFeature = registeredFeature;
            const handlers = createValidatedRegistrarHarness({
                channels: feature.invokeChannels,
                codecs: feature.ipcCodecs,
                register: (registrar, service) => {
                    const registrarAdapter: Parameters<typeof registerPlatformFeatureHandlers>[0] = {
                        handle: (channel, handler) => {
                            Reflect.apply(registrar.handle, registrar, [channel, handler]);
                        },
                    };
                    registerPlatformFeatureHandlers(registrarAdapter, feature, service);
                },
                service: createServiceDouble(),
            });
            await assertValidatedRegistrarCases({
                cases: createFeatureRegistrarCases(feature),
                channels: feature.invokeChannels,
                handlers,
                setTrusted: (trusted) => mocks.isTrustedIpcInvokeSender.mockReturnValue(trusted),
            });
        }
    });

    it('accepts optional leaseId on system:rendererHeavyWork:release while rejecting malformed ids', () => {
        const decodeArgs = SYSTEM_PLATFORM_FEATURE.ipcCodecs['system:rendererHeavyWork:release'].decodeArgs;

        expect(decodeArgs([{cycleId: 'cycle-abort-1', retainDjvuDecoder: false}])).toEqual([
            {cycleId: 'cycle-abort-1', retainDjvuDecoder: false},
        ]);
        expect(decodeArgs([{cycleId: 'cycle-abort-1', leaseId: 'rhw-1-1', retainDjvuDecoder: true}])).toEqual([
            {cycleId: 'cycle-abort-1', leaseId: 'rhw-1-1', retainDjvuDecoder: true},
        ]);
        expect(() => decodeArgs([{cycleId: 'cycle-abort-1', leaseId: '', retainDjvuDecoder: false}])).toThrow();
        expect(() => decodeArgs([{cycleId: '', retainDjvuDecoder: false}])).toThrow();
    });
});
