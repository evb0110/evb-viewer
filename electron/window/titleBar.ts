import type { BrowserWindow, BrowserWindowConstructorOptions } from 'electron';

// Match the tab strip's minimum height and its light and dark surfaces.
export const TITLE_BAR_HEIGHT = 36;
const captionThemes = new WeakMap<BrowserWindow, boolean>();

function captionColors(dark: boolean) {
    return dark ? { color: '#171816', symbolColor: '#fcfbf8' } : { color: '#eeede8', symbolColor: '#222321' };
}

export function titleBarOptions(platform: NodeJS.Platform, dark: boolean, systemTitleBar = false): BrowserWindowConstructorOptions {
    if (systemTitleBar) {
        return {};
    }
    if (platform === 'darwin') {
        return {
            titleBarStyle: 'hidden',
            trafficLightPosition: { x: 12, y: 11 },
            titleBarOverlay: true,
        };
    }
    return {
        titleBarStyle: 'hidden',
        titleBarOverlay: { height: TITLE_BAR_HEIGHT, ...captionColors(dark) },
        autoHideMenuBar: true,
    };
}

export function registerCaptionTheme(window: BrowserWindow, dark: boolean) {
    captionThemes.set(window, dark);
}

export function syncCaptionTheme(window: BrowserWindow, dark: boolean) {
    const previous = captionThemes.get(window);
    if (previous !== undefined && previous !== dark) {
        window.setTitleBarOverlay(captionColors(dark));
        captionThemes.set(window, dark);
    }
}
