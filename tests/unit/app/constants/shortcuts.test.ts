import { describe, expect, it } from 'vitest';
import { isMacPlatformHint } from '@app/constants/shortcuts';
import { hasCommandShortcutModifiers, hasNoShortcutModifiers } from '@app/utils/shortcutKey';

describe('shortcuts', () => {
    it('recognizes common macOS platform hints', () => {
        expect(isMacPlatformHint('MacIntel')).toBe(true);
        expect(isMacPlatformHint('"macOS"')).toBe(true);
        expect(isMacPlatformHint('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)')).toBe(true);
        expect(isMacPlatformHint('Win32')).toBe(false);
    });

    it('matches exact shortcut modifier sets', () => {
        expect(hasNoShortcutModifiers({})).toBe(true);
        expect(hasNoShortcutModifiers({ shiftKey: true })).toBe(false);
        expect(hasNoShortcutModifiers({ altKey: true })).toBe(false);
        expect(hasNoShortcutModifiers({ ctrlKey: true })).toBe(false);
        expect(hasNoShortcutModifiers({ metaKey: true })).toBe(false);

        expect(hasCommandShortcutModifiers({ metaKey: true })).toBe(true);
        expect(hasCommandShortcutModifiers({ ctrlKey: true })).toBe(true);
        expect(hasCommandShortcutModifiers({ metaKey: true, shiftKey: true })).toBe(false);
        expect(hasCommandShortcutModifiers({ metaKey: true, altKey: true })).toBe(false);
        expect(hasCommandShortcutModifiers({ metaKey: true, ctrlKey: true })).toBe(false);
        expect(hasCommandShortcutModifiers({ metaKey: true, shiftKey: true }, { shift: true })).toBe(true);
        expect(hasCommandShortcutModifiers({ metaKey: true }, { shift: true })).toBe(false);
        expect(hasCommandShortcutModifiers({ metaKey: true, ctrlKey: true, shiftKey: true }, { shift: true })).toBe(false);
    });
});
