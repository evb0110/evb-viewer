import { createPlatformApiFixture, type TPlatformApiFixtureOverrides } from '@tests/helpers/createPlatformApiFixture';

export function createBrowserPlatformApiFixture<TOverrides extends TPlatformApiFixtureOverrides = TPlatformApiFixtureOverrides>(
    overrides: TOverrides = {} as TOverrides,
) {
    return createPlatformApiFixture({ backend: 'browser', overrides });
}
