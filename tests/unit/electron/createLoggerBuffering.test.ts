import { EventEmitter } from 'node:events';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TRegisteredHandler } from '@tests/unit/electron/helpers/ipcRegistryHarness';

const mocks = vi.hoisted(() => ({
    appended: [] as string[],
    broadcasts: [] as unknown[][],
    readdir: vi.fn(async () => [] as string[]),
    rename: vi.fn(async () => undefined),
    rm: vi.fn(async () => undefined),
    stat: vi.fn(async () => ({
        size: 0,
        isFile: () => true,
        mtimeMs: 0,
    })),
    statSync: vi.fn(() => {
        throw new Error('createLogger must not call synchronous statSync');
    }),
}));

vi.mock('electron', () => ({
    BrowserWindow: {
        getAllWindows: () => [
            {
                isDestroyed: () => false,
                webContents: { send: (...args: unknown[]) => mocks.broadcasts.push(args) },
            },
        ],
    },
}));
vi.mock('worker_threads', () => ({
    isMainThread: true,
    threadId: 0,
}));

vi.mock('fs', () => ({
    mkdirSync: vi.fn(),
    statSync: mocks.statSync,
}));
vi.mock('fs/promises', () => ({
    appendFile: vi.fn(async (_path: string, payload: string) => {
        if (payload.length > 0) {
            mocks.appended.push(payload);
        }
    }),
    mkdir: vi.fn(async () => undefined),
    readdir: mocks.readdir,
    rename: mocks.rename,
    rm: mocks.rm,
    stat: mocks.stat,
}));

function readRecords() {
    return (
        mocks.appended
            .join('')
            .split('\n')
            .filter((line) => line.length > 0)
            .map(
                (line) =>
                    JSON.parse(line) as {
                        msg: string;
                        level: string;
                        scope: string;
                        data?: Record<string, unknown>;
                    },
            )
            // Each process start writes one session marker before its first record.
            .filter((record) => record.msg !== 'Log session started')
    );
}

function countWrittenLines() {
    return readRecords().length;
}

describe('file logger write buffering', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.useFakeTimers();
        mocks.appended = [];
        mocks.broadcasts = [];
        mocks.readdir.mockReset();
        mocks.readdir.mockResolvedValue([]);
        mocks.rename.mockReset();
        mocks.rename.mockResolvedValue(undefined);
        mocks.rm.mockReset();
        mocks.rm.mockResolvedValue(undefined);
        mocks.stat.mockReset();
        mocks.stat.mockResolvedValue({
            size: 0,
            isFile: () => true,
            mtimeMs: 0,
        });
        mocks.statSync.mockClear();
        process.env.ELECTRON_FILE_LOG_LEVEL = 'DEBUG';
        process.env.ELECTRON_RENDER_LOG_LEVEL = 'INFO';
        process.env.EVB_FILE_LOG_DIR = '/logs';
    });

    afterEach(() => {
        vi.useRealTimers();
        delete process.env.ELECTRON_FILE_LOG_LEVEL;
        delete process.env.ELECTRON_RENDER_LOG_LEVEL;
        delete process.env.EVB_FILE_LOG_DIR;
    });

    it('flushes buffered lines on shutdown', async () => {
        const { createLogger, flushPendingLogWrites } = await import('@electron/utils/createLogger');
        const logger = createLogger('buffer-flush-test', { broadcastToRenderers: false });

        logger.info('pending on quit');
        expect(mocks.appended).toHaveLength(0);

        await flushPendingLogWrites();
        expect(countWrittenLines()).toBe(1);
        expect(mocks.appended.join('')).toContain('pending on quit');
    });

    it('redacts once before file writes and renderer broadcasts', async () => {
        const { createLogger, flushPendingLogWrites } = await import('@electron/utils/createLogger');
        const logger = createLogger('redaction-test');
        logger.info('GET https://user:pass@updates.example.test:8443/latest?channel=stable&token=secret#private');

        await flushPendingLogWrites();
        await vi.dynamicImportSettled();

        const expectedUrl = 'https://[redacted]@updates.example.test:8443/latest?channel=[redacted]&token=[redacted]#[redacted]';
        expect(mocks.appended.join('')).toContain(expectedUrl);
        expect(mocks.broadcasts.at(-1)?.[0]).toBe('debug:log');
        expect(mocks.broadcasts.at(-1)?.[1]).toMatchObject({ message: `[INFO] GET ${expectedUrl}` });
        expect(JSON.stringify(mocks.broadcasts)).not.toContain('user:pass');
        expect(mocks.appended.join('')).not.toContain('token=secret');
    });

    it('redacts composite JSON credentials without deleting sibling log fields', async () => {
        const { createLogger, flushPendingLogWrites } = await import('@electron/utils/createLogger');
        const logger = createLogger('composite-redaction-test', { broadcastToRenderers: false });
        logger.warn('event={"authorization":{"scheme":"Basic","credentials":"abc def"},"next":"useful"}');

        await flushPendingLogWrites();

        expect(readRecords().at(-1)?.msg).toBe('event={"authorization":"[redacted-secret]","next":"useful"}');
        expect(mocks.appended.join('')).not.toContain('abc def');
    });

    it('writes renderer bridge records with the bridge bounds and no unredacted value', async () => {
        const { flushPendingLogWrites } = await import('@electron/utils/createLogger');
        const { registerRendererLogBridge } = await import('@electron/platform-ipc/rendererLogBridge');
        let handleRendererLog: TRegisteredHandler | undefined;
        registerRendererLogBridge({
            isTrustedSender: () => true,
            registerListener: (_channel, handler) => {
                handleRendererLog = handler as TRegisteredHandler;
            },
        });
        const event = {
            sender: Object.assign(new EventEmitter(), { id: 7 }),
            senderFrame: null,
        };
        const words = (count: number) => Array.from({ length: count }, (_, index) => `word${index % 97}`).join(' ');

        handleRendererLog?.(event, {
            level: 'warn',
            section: 'annotations',
            message: 'Annotation payload rejected for /Users/someone/private.pdf',
            data: {
                payload: 'x'.repeat(6_000),
                password: 'hunter2',
            },
        });
        handleRendererLog?.(event, {
            level: 'warn',
            section: 'ocr',
            message: 'OCR page diagnostics',
            data: Object.fromEntries(
                Array.from({ length: 16 }, (_, index) => [
                    `page${index}`,
                    {
                        words: words(150),
                        path: `/Users/someone/scan-${index}.pdf`,
                        token: `secret-${index}`,
                    },
                ]),
            ),
        });
        // The 2,000-character message cut lands inside the redacted secret.
        handleRendererLog?.(event, {
            level: 'warn',
            section: 'updates',
            message: `${'x'.repeat(1_980)} authorization: supersecretvalue`,
        });
        await flushPendingLogWrites();

        const [longString, oversized, clippedMessage] = readRecords();
        expect(clippedMessage?.msg).toHaveLength(2_001);
        expect(clippedMessage?.msg.startsWith(`${'x'.repeat(1_980)} authorization: `)).toBe(true);
        expect(longString).toMatchObject({
            msg: 'Annotation payload rejected for /Users/[redacted]',
            data: {
                payload: `${'x'.repeat(4_000)}…(+2000 chars)`,
                password: '[redacted-secret]',
            },
        });
        const truncated = oversized?.data?.truncated;
        expect(typeof truncated === 'string' ? truncated.length : 0).toBe(8_001);
        expect(oversized?.data?.originalChars).toBeGreaterThan(8_000);
        const written = mocks.appended.join('');
        expect(written).not.toContain('someone');
        expect(written).not.toContain('hunter2');
        expect(written).not.toMatch(/secret-\d/u);
        expect(written).not.toContain('supe');
    });

    it('tracks written bytes and rotates asynchronously without statSync when exceeding 16 MiB', async () => {
        let simulatedFileSize = 16 * 1024 * 1024 - 16;
        mocks.stat.mockImplementation(async () => ({
            size: simulatedFileSize,
            isFile: () => true,
            mtimeMs: 0,
        }));
        const { createLogger, flushPendingLogWrites } = await import('@electron/utils/createLogger');
        const logger = createLogger('rotation-test', { broadcastToRenderers: false });

        logger.info('triggers rotation past 16 MiB');
        await flushPendingLogWrites();

        expect(mocks.statSync).not.toHaveBeenCalled();
        expect(mocks.rename).toHaveBeenCalledWith('/logs/app.ndjson', '/logs/app.ndjson.1');

        // Subsequent small writes within the flush window do not re-stat on every line.
        simulatedFileSize = 128;
        mocks.stat.mockClear();
        mocks.rename.mockClear();
        for (let index = 0; index < 10; index += 1) {
            logger.info(`steady line ${index}`);
        }
        await flushPendingLogWrites();

        expect(mocks.stat).not.toHaveBeenCalled();
        expect(mocks.rename).not.toHaveBeenCalled();
        expect(mocks.statSync).not.toHaveBeenCalled();
    });

    it('honors --evb-file-log-dir CLI argument when EVB_FILE_LOG_DIR is stripped by App Translocation', async () => {
        const originalArgv = process.argv.slice();
        delete process.env.EVB_FILE_LOG_DIR;
        process.argv = [...originalArgv, '--evb-file-log-dir=/translocated/logs'];
        try {
            const { runtimeConfig } = await import('@electron/runtimeConfig');
            expect(runtimeConfig.fileLogDir).toBe('/translocated/logs');

            const { configureLogDirectory, createLogger, flushPendingLogWrites } = await import('@electron/utils/createLogger');
            configureLogDirectory('/default/logs');
            expect(process.env.EVB_FILE_LOG_DIR).toBe('/translocated/logs');

            const logger = createLogger('cli-log-dir-test', { broadcastToRenderers: false });
            logger.info('translocated startup ready');
            await flushPendingLogWrites();

            expect(mocks.appended.join('')).toContain('translocated startup ready');

            // Explicit EVB_FILE_LOG_DIR environment variable still takes precedence over CLI flag.
            process.env.EVB_FILE_LOG_DIR = '/env/logs';
            expect(runtimeConfig.fileLogDir).toBe('/env/logs');
        } finally {
            process.argv = originalArgv;
        }
    });
});
