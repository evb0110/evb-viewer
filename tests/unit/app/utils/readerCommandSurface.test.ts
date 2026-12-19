import { describe, expect, it } from 'vitest';
import {
    createReaderToolbarSurface,
    DESKTOP_EDITOR_READER_COMMAND_SURFACE,
    isReaderCommandInMenu,
    isReaderCommandInline,
} from '@app/utils/readerCommandSurface';

describe('readerCommandSurface', () => {
    it('offers OCR and scan cleanup only where the runtime can run them', () => {
        const browserSurface = createReaderToolbarSurface({
            ocr: true,
            scanCleanup: false,
        });
        expect(isReaderCommandInMenu(browserSurface, 'ocr')).toBe(true);
        expect(isReaderCommandInline(browserSurface, 'ocr')).toBe(false);
        expect(isReaderCommandInline(browserSurface, 'scan-cleanup')).toBe(false);
        expect(isReaderCommandInMenu(browserSurface, 'scan-cleanup')).toBe(false);
        expect(isReaderCommandInMenu(DESKTOP_EDITOR_READER_COMMAND_SURFACE, 'scan-cleanup')).toBe(true);
    });
});
