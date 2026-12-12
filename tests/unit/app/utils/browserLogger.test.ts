import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createElectronPlatformApiFixture } from '@tests/helpers/createElectronPlatformApiFixture';
import type { IFailureReceipt } from '@contracts/diagnostics/failureReceipt';
import { requireEpochMs } from '@contracts/timestamps';

function createTestReceipt(eventId = '0123456789abcdef0123456789abcdef'): IFailureReceipt {
    return {
        eventId: eventId,
        code: 'UNCLASSIFIED_RENDERER_ERROR',
        occurredAt: requireEpochMs(1),
        severity: 'error',
    };
}

const EXISTING_RECEIPT = createTestReceipt();

function createWindowStub() {
    const rendererLog = vi.fn();
    const windowStub = {
        localStorage: { getItem: vi.fn(() => null) },
        electronAPI: createElectronPlatformApiFixture({ settings: { rendererLog } }),
    };
    return {
        windowStub,
        rendererLog,
    };
}

function spyOnConsole() {
    return {
        debug: vi.spyOn(console, 'debug').mockImplementation(() => {}),
        info: vi.spyOn(console, 'info').mockImplementation(() => {}),
        warn: vi.spyOn(console, 'warn').mockImplementation(() => {}),
        error: vi.spyOn(console, 'error').mockImplementation(() => {}),
    };
}

async function importBrowserLogger() {
    const module = await import('@app/utils/browserLogger');
    return module.BrowserLogger;
}

describe('BrowserLogger', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.doUnmock('@app/utils/failureReporter');
    });

    afterEach(() => {
        vi.unstubAllGlobals();
        vi.restoreAllMocks();
        vi.useRealTimers();
    });

    it('suppresses debug and info at the default warn level', async () => {
        const { windowStub, rendererLog } = createWindowStub();
        vi.stubGlobal('window', windowStub);
        const consoleSpies = spyOnConsole();
        const logger = await importBrowserLogger();

        logger.debug('section-a', 'debug message');
        logger.info('section-a', 'info message');

        expect(consoleSpies.debug).not.toHaveBeenCalled();
        expect(consoleSpies.info).not.toHaveBeenCalled();
        expect(rendererLog).not.toHaveBeenCalled();
    });

    it('emits and forwards warn and error at the default level', async () => {
        const { windowStub, rendererLog } = createWindowStub();
        vi.stubGlobal('window', windowStub);
        const consoleSpies = spyOnConsole();
        const logger = await importBrowserLogger();

        logger.warn('section-a', 'warn message', { detail: 1 });
        logger.error('section-a', 'error message', undefined, EXISTING_RECEIPT);

        expect(consoleSpies.warn).toHaveBeenCalledTimes(1);
        expect(consoleSpies.error).toHaveBeenCalledTimes(1);
        expect(rendererLog).toHaveBeenCalledTimes(2);
        expect(rendererLog).toHaveBeenNthCalledWith(
            1,
            expect.objectContaining({
                level: 'warn',
                section: 'section-a',
                message: 'warn message',
                data: { detail: 1 },
            }),
        );
        expect(rendererLog).toHaveBeenNthCalledWith(
            2,
            expect.objectContaining({
                level: 'error',
                section: 'section-a',
                message: 'error message',
            }),
        );
    });

    it('drops diagnostics and emits user-impacting warnings at the packaged warn default', async () => {
        const { windowStub, rendererLog } = createWindowStub();
        vi.stubGlobal('window', windowStub);
        const consoleSpies = spyOnConsole();
        const logger = await importBrowserLogger();

        logger.diagnostic('pdf-save', 'trace message');
        logger.diagnosticThrottled('pdf-nav', 'key-1', 100, 'throttled trace');
        logger.warn('pdf-save', 'Save refused');

        expect(consoleSpies.debug).not.toHaveBeenCalled();
        expect(consoleSpies.warn).toHaveBeenCalledExactlyOnceWith(expect.stringContaining('[pdf-save] Save refused'));
        expect(rendererLog).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({
                level: 'warn',
                section: 'pdf-save',
                message: 'Save refused',
            }),
        );
    });

    it('serializes Error data for forwarding', async () => {
        const { windowStub, rendererLog } = createWindowStub();
        vi.stubGlobal('window', windowStub);
        spyOnConsole();
        const logger = await importBrowserLogger();

        logger.warn('section-a', 'failed', new Error('boom'));

        expect(rendererLog).toHaveBeenCalledWith(
            expect.objectContaining({
                data: expect.objectContaining({
                    name: 'Error',
                    message: 'boom',
                }),
            }),
        );
    });

    it('keeps browser workspace records for copied debug logs', async () => {
        vi.stubGlobal('window', { localStorage: { getItem: () => null } });
        spyOnConsole();
        const logger = await importBrowserLogger();
        const { browserSettingsCapability } = await import('@app/platform/browser-api/browserSettingsCapability');

        logger.warn('ocr', 'OCR run was not started', { error: 'No language selected' });
        logger.error('ocr', 'OCR run failed', { error: 'Worker crashed' }, EXISTING_RECEIPT);

        expect(await browserSettingsCapability.getDebugLogs()).toEqual([
            expect.objectContaining({
                source: 'ocr',
                level: 'WARN',
                message: '[WARN] OCR run was not started error="No language selected"',
            }),
            expect.objectContaining({
                source: 'ocr',
                level: 'ERROR',
                message: '[ERROR] OCR run failed error="Worker crashed"',
                failureRef: expect.objectContaining({ eventId: EXISTING_RECEIPT.eventId }) as unknown,
            }),
        ]);
    });
});
