import type { IPlatformApi } from '@contracts/platformApi';
import type { IUpdatesCapability } from '@contracts/updatesPlatformFeature';
import { createPlatformApiFixture, type TPlatformApiFixtureOverrides } from '@tests/helpers/createPlatformApiFixture';

export function createElectronPlatformApiFixture<TOverrides extends TPlatformApiFixtureOverrides = TPlatformApiFixtureOverrides>(
    overrides: TOverrides = {} as TOverrides,
): IPlatformApi & { updates: IUpdatesCapability } & NoInfer<TOverrides> {
    const platformApi = createPlatformApiFixture({ overrides });
    return platformApi as IPlatformApi & { updates: IUpdatesCapability } & NoInfer<TOverrides>;
}
