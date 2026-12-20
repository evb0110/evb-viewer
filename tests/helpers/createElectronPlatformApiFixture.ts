import type { IElectronAPI } from '@contracts/electronApi';
import type { IDiagnosticsRendererCapability } from '@contracts/diagnostics/diagnosticsPreference';
import { createPlatformApiFixture, type TDeepPartial, type TPlatformApiFixtureOverrides } from '@tests/helpers/createPlatformApiFixture';

type TElectronPlatformApiFixtureOverrides = TPlatformApiFixtureOverrides &
    Partial<Pick<IElectronAPI, 'integratedTitleBar' | 'startupAppVersion' | 'startupHostEnvironment' | 'startupUiScalePreference'>> & {
        diagnostics?: TDeepPartial<IDiagnosticsRendererCapability>;
    };

const DEFAULT_DIAGNOSTICS: IDiagnosticsRendererCapability = { startupPolicy: Object.freeze({ mode: 'unknown' }) };

export function createElectronPlatformApiFixture<
    TOverrides extends TElectronPlatformApiFixtureOverrides = TElectronPlatformApiFixtureOverrides,
>(overrides: TOverrides = {} as TOverrides) {
    const diagnosticsOverrides = overrides.diagnostics;
    const platformOverrides = { ...overrides };
    for (const electronKey of [
        'diagnostics',
        'integratedTitleBar',
        'startupAppVersion',
        'startupHostEnvironment',
        'startupUiScalePreference',
    ] as const) {
        Reflect.deleteProperty(platformOverrides, electronKey);
    }
    const platformApi = createPlatformApiFixture({
        backend: 'electron',
        overrides: platformOverrides,
    });
    if (platformApi.updates === undefined) {
        throw new TypeError('Missing Electron platform API capability updates');
    }
    const electronApi: IElectronAPI = {
        ...platformApi,
        diagnostics: {
            startupPolicy: {
                ...DEFAULT_DIAGNOSTICS.startupPolicy,
                ...diagnosticsOverrides?.startupPolicy,
            },
        },
        integratedTitleBar: overrides.integratedTitleBar ?? false,
        startupAppVersion: overrides.startupAppVersion ?? null,
        startupHostEnvironment: overrides.startupHostEnvironment ?? null,
        startupUiScalePreference: overrides.startupUiScalePreference ?? null,
        updates: platformApi.updates,
    };
    return electronApi as IElectronAPI & NoInfer<TOverrides>;
}
