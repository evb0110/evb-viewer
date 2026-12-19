// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { STARTUP_THEME_ARGUMENT_PREFIX } from '@contracts/settings';
import { installStartupOverlayLifecycle, type TStartupOverlayTheme } from '@electron/preload/installStartupOverlayLifecycle';
import { readStartupThemeArgument } from '@electron/preload/startupArguments';

const OVERLAY_ID = 'evb-startup-overlay';
const OVERLAY_STYLE_ID = 'evb-startup-overlay-style';

function dispatchClaim(pathCount: number) {
    window.dispatchEvent(new CustomEvent('evb:startup-open-claimed', { detail: { pathCount } }));
}

function dispatchAppReady() {
    window.dispatchEvent(new Event('evb:app-ready'));
}

function dispatchVisualReady(reason: 'first-view-presented' | 'password-prompt' | 'timed-out') {
    window.dispatchEvent(new CustomEvent('evb:startup-open-visual-ready', { detail: { reason } }));
}

function dispatchStartupFailed() {
    window.dispatchEvent(new Event('evb:startup-failed'));
}

function install(startupTheme?: TStartupOverlayTheme) {
    const deps = {
        tracePreload: vi.fn(),
        forwardPreloadLogToMain: vi.fn(),
        ...(startupTheme === undefined ? {} : { startupTheme }),
    };
    installStartupOverlayLifecycle(deps);
    return deps;
}

describe('installStartupOverlayLifecycle', () => {
    beforeEach(() => {
        document.head.innerHTML = '';
        document.body.innerHTML = '';
        window.sessionStorage.clear();
    });

    afterEach(() => {
        dispatchStartupFailed();
        window.dispatchEvent(new Event('DOMContentLoaded'));
        vi.restoreAllMocks();
    });

    it('removes after app-ready followed by an empty claim', () => {
        install();
        dispatchAppReady();
        expect(document.getElementById(OVERLAY_ID)).not.toBeNull();

        dispatchClaim(0);
        expect(document.getElementById(OVERLAY_ID)).toBeNull();
    });

    it.each(['first-view-presented'] as const)('retains a positive claim until the %s visual receipt', (reason) => {
        install();
        dispatchAppReady();
        dispatchClaim(1);
        expect(document.getElementById(OVERLAY_ID)).not.toBeNull();

        dispatchVisualReady(reason);
        expect(document.getElementById(OVERLAY_ID)).toBeNull();
    });

    it('removes on a startup failure before the claim or app-ready', () => {
        install();
        expect(document.getElementById(OVERLAY_ID)).not.toBeNull();
        dispatchStartupFailed();
        expect(document.getElementById(OVERLAY_ID)).toBeNull();
    });

    it('matches the dark startup surface when dark theme is active so slow starts do not flash white', () => {
        install('dark');
        const styleText = document.getElementById(OVERLAY_STYLE_ID)?.textContent ?? '';
        expect(styleText).toContain('background: #222321;');
        expect(styleText).toContain('color: #b3cde4;');
        expect(styleText).not.toContain('background: #fcfbf8;');
    });

    it('uses light surface colors with prefers-color-scheme dark fallback when theme is unset', () => {
        install(null);
        const styleText = document.getElementById(OVERLAY_STYLE_ID)?.textContent ?? '';
        expect(styleText).toContain('background: #fcfbf8;');
        expect(styleText).toContain('@media (prefers-color-scheme: dark)');
        expect(styleText).toContain('background: #222321;');
    });

    it('decodes the preload startup theme argument safely', () => {
        const darkArg = `${STARTUP_THEME_ARGUMENT_PREFIX}${Buffer.from(JSON.stringify('dark'), 'utf8').toString('base64url')}`;
        const lightArg = `${STARTUP_THEME_ARGUMENT_PREFIX}${Buffer.from(JSON.stringify('light'), 'utf8').toString('base64url')}`;
        const invalidArg = `${STARTUP_THEME_ARGUMENT_PREFIX}${Buffer.from(JSON.stringify('sepia'), 'utf8').toString('base64url')}`;

        expect(readStartupThemeArgument([darkArg])).toBe('dark');
        expect(readStartupThemeArgument([lightArg])).toBe('light');
        expect(readStartupThemeArgument([invalidArg])).toBeNull();
        expect(readStartupThemeArgument([])).toBeNull();
    });
});
