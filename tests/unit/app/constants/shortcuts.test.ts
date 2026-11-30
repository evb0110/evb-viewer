import {afterEach, describe, expect, it, vi} from 'vitest';
import {getShortcutHelpItems, getShortcutLabels, isMacPlatformHint} from '@app/constants/shortcuts';
import {hasCommandShortcutModifiers, hasNoShortcutModifiers} from '@app/utils/shortcutKey';

describe('shortcuts', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('recognizes common macOS platform hints', () => {
        expect(isMacPlatformHint('MacIntel')).toBe(true);
        expect(isMacPlatformHint('"macOS"')).toBe(true);
        expect(isMacPlatformHint('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)')).toBe(true);
        expect(isMacPlatformHint('Win32')).toBe(false);
    });

    it('formats modifier labels for explicit platforms', () => {
        expect(getShortcutLabels(true).openFile).toBe('\u2318O');
        expect(getShortcutLabels(false).openFile).toBe('Ctrl+O');
    });

    it('orders macOS shortcut modifiers like native menus', () => {
        expect(getShortcutLabels(true).saveAs).toBe('\u21E7\u2318S');
        expect(getShortcutLabels(false).saveAs).toBe('Ctrl+Shift+S');
    });

    it('exposes Back and Forward shortcuts only on desktop', () => {
        expect(getShortcutLabels(true, true).navigateBack).toBe('\u2318[');
        expect(getShortcutLabels(true, true).navigateForward).toBe('\u2318]');
        expect(getShortcutLabels(false, true).navigateBack).toBe('Alt+\u2190');
        expect(getShortcutLabels(false, true).navigateForward).toBe('Alt+\u2192');
        expect(getShortcutLabels(true, false).navigateBack).toBe('');
        expect(getShortcutLabels(false, false).navigateForward).toBe('');

        const desktopMacHelp = getShortcutHelpItems(true, true);
        expect(desktopMacHelp.find((item) => item.labelKey === 'toolbar.navigateBack')?.keys).toEqual(['\u2318', '[']);
        expect(desktopMacHelp.find((item) => item.labelKey === 'toolbar.navigateForward')?.keys).toEqual(['\u2318', ']']);

        const desktopNonMacHelp = getShortcutHelpItems(false, true);
        expect(desktopNonMacHelp.find((item) => item.labelKey === 'toolbar.navigateBack')?.keys).toEqual(['Alt', '\u2190']);
        expect(desktopNonMacHelp.find((item) => item.labelKey === 'toolbar.navigateForward')?.keys).toEqual(['Alt', '\u2192']);

        const browserHelp = getShortcutHelpItems(true, false);
        expect(browserHelp.some((item) => item.labelKey === 'toolbar.navigateBack')).toBe(false);
        expect(browserHelp.some((item) => item.labelKey === 'toolbar.navigateForward')).toBe(false);
    });

    it('detects macOS from client userAgentData platform hints', () => {
        vi.stubGlobal('navigator', {
            platform: '',
            userAgent: '',
            userAgentData: {platform: 'macOS'},
        });

        expect(getShortcutLabels().openFile).toBe('\u2318O');
    });

    it('matches exact shortcut modifier sets', () => {
        expect(hasNoShortcutModifiers({})).toBe(true);
        expect(hasNoShortcutModifiers({shiftKey: true})).toBe(false);
        expect(hasNoShortcutModifiers({altKey: true})).toBe(false);
        expect(hasNoShortcutModifiers({ctrlKey: true})).toBe(false);
        expect(hasNoShortcutModifiers({metaKey: true})).toBe(false);

        expect(hasCommandShortcutModifiers({metaKey: true})).toBe(true);
        expect(hasCommandShortcutModifiers({ctrlKey: true})).toBe(true);
        expect(hasCommandShortcutModifiers({metaKey: true, shiftKey: true})).toBe(false);
        expect(hasCommandShortcutModifiers({metaKey: true, altKey: true})).toBe(false);
        expect(hasCommandShortcutModifiers({metaKey: true, ctrlKey: true})).toBe(false);
        expect(hasCommandShortcutModifiers({metaKey: true, shiftKey: true}, {shift: true})).toBe(true);
        expect(hasCommandShortcutModifiers({metaKey: true}, {shift: true})).toBe(false);
        expect(hasCommandShortcutModifiers({metaKey: true, ctrlKey: true, shiftKey: true}, {shift: true})).toBe(false);
    });
});
