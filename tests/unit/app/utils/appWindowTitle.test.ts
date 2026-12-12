import { afterEach, describe, expect, it, vi } from 'vitest';
import { resolveAppWindowTitle } from '@app/utils/appWindowTitle';

describe('resolveAppWindowTitle', () => {
    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('names the app, not its website, in the Chrome extension', () => {
        vi.stubGlobal('location', new URL('chrome-extension://abcdefghijklmnopabcdefghijklmnop/index.html#/'));

        expect(
            resolveAppWindowTitle({
                appTitle: 'EVB Viewer',
                webTitle: 'EVB Viewer Web',
                fileName: 'notes.pdf',
                isBrowserRuntime: true,
            }),
        ).toBe('notes.pdf - EVB Viewer');
    });

    it('uses the active document name for desktop windows', () => {
        expect(
            resolveAppWindowTitle({
                appTitle: 'EVB Viewer',
                webTitle: 'EVB Viewer Web',
                fileName: ' notes.pdf ',
                isBrowserRuntime: false,
            }),
        ).toBe('notes.pdf');
    });

    it('caps an overly long document name in the desktop window title', () => {
        const result = resolveAppWindowTitle({
            appTitle: 'EVB Viewer',
            webTitle: 'EVB Viewer Web',
            fileName: `${'a'.repeat(120)}.pdf`,
            isBrowserRuntime: false,
        });

        expect(result.length).toBe(60);
        expect(result.endsWith('…')).toBe(true);
    });

    it('never cuts a character in half when it caps a document name', () => {
        const result = resolveAppWindowTitle({
            appTitle: 'EVB Viewer',
            webTitle: 'EVB Viewer Web',
            fileName: `${'a'.repeat(58)}😀.pdf`,
            isBrowserRuntime: false,
        });

        expect(result).toBe(`${'a'.repeat(58)}…`);
        expect(result.isWellFormed()).toBe(true);
    });
});
