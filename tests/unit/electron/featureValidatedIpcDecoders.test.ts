import {describe, it, vi} from 'vitest';
import {PLATFORM_FEATURE_REGISTRY} from '@contracts/platformApiDescriptor';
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
            const feature = registeredFeature;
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
});
