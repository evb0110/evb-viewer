import { expect, it } from 'vitest';
import { ANDROID_OVERRIDDEN_CAPABILITIES, androidPlatformApi } from '@app/platform/androidPlatformApi';
import { browserPlatformApi } from '@app/platform/browserPlatformApi';

it('inherits all required browser features and overrides exactly the Android allowlist', () => {
    const browser = new Map<string, unknown>(Object.entries(browserPlatformApi));
    const android = new Map<string, unknown>(Object.entries(androidPlatformApi));
    const allowed = new Set<string>(ANDROID_OVERRIDDEN_CAPABILITIES);
    for (const feature of browser.keys()) {
        expect(android.get(feature), feature).toBeDefined();
        if (!allowed.has(feature)) {
            expect(android.get(feature), feature).toBe(browser.get(feature));
        }
    }
    const keys = new Set([...android.keys(), ...browser.keys()]);
    expect(new Set([...keys].filter((key) => android.get(key) !== browser.get(key)))).toEqual(allowed);
});
