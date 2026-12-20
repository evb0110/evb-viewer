import { expect, it } from 'vitest';
import { sanitizeSettings } from '@contracts/settings';
import { titleBarOptions } from '@electron/window/titleBar';

it.each(['darwin', 'win32', 'linux'] as const)('offers a system frame for new %s windows', (platform) => {
    const defaults = titleBarOptions(platform, false, sanitizeSettings({}).systemTitleBar);
    expect(defaults.titleBarStyle).toBe('hidden');
    expect(defaults.titleBarOverlay).toBeTruthy();
    expect(Boolean(defaults.trafficLightPosition)).toBe(platform === 'darwin');
    const system = titleBarOptions(platform, true, sanitizeSettings({ systemTitleBar: true }).systemTitleBar);
    expect(system.titleBarStyle).toBeUndefined();
    expect(system.titleBarOverlay).toBeUndefined();
    expect(system.autoHideMenuBar).toBeFalsy();
});
