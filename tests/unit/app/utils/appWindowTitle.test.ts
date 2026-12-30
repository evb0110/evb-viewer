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
            }),
        ).toBe('notes.pdf - EVB Viewer');
    });

    it('uses the active document name with the web title', () => {
        expect(
            resolveAppWindowTitle({
                appTitle: 'EVB Viewer',
                webTitle: 'EVB Viewer Web',
                fileName: ' notes.pdf ',
            }),
        ).toBe('notes.pdf - EVB Viewer Web');
    });

    it('caps an overly long document name in the window title', () => {
        const result = resolveAppWindowTitle({
            appTitle: 'EVB Viewer',
            webTitle: 'EVB Viewer Web',
            fileName: `${'a'.repeat(120)}.pdf`,
        });

        expect(result).toBe(`${'a'.repeat(59)}… - EVB Viewer Web`);
    });

    it('never cuts a character in half when it caps a document name', () => {
        const result = resolveAppWindowTitle({
            appTitle: 'EVB Viewer',
            webTitle: 'EVB Viewer Web',
            fileName: `${'a'.repeat(58)}😀.pdf`,
        });

        expect(result).toBe(`${'a'.repeat(58)}… - EVB Viewer Web`);
        expect(result.isWellFormed()).toBe(true);
    });
});
