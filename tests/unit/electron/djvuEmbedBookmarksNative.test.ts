import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { TQpdfCommand } from '@pdf-core/qpdfCommands';

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { IPdfBookmarkEntry } from '@contracts/pdfBookmarkEntry';
import { requirePageIndex } from '@contracts/pageNumbers';

const mocks = vi.hoisted(() => {
    const copyFile = vi.fn(async () => undefined);
    const mkdtemp = vi.fn(async () => '/tmp/pdf-page-ops-bookmarks-native');
    const readFile = vi.fn(async () => new Uint8Array([1, 2, 3]));
    const rm = vi.fn(async () => undefined);
    const stat = vi.fn(async () => ({ size: 321 }));
    const writeFile = vi.fn(async () => undefined);
    const load = vi.fn(async () => ({ save: vi.fn(async () => new Uint8Array([9])) }));
    const runCommand = vi.fn(
        async (
            _command: string,
            _args: TDesktopPageOpsRequest | TQpdfCommand,
            options?: {
                cancelGroup?: string;
                commandLabel?: string;
                signal?: AbortSignal;
            },
        ) => ({
            stdout: options?.commandLabel === 'qpdf(djvu-bookmark-page-count)' ? '3\n' : '',
            stderr: '',
            success: true,
            exitCode: 0,
        }),
    );
    const resolveNativePageOpsPath = vi.fn((): string | null => '/native/evb-pdf-page-ops');
    const debug = vi.fn();

    return {
        copyFile,
        mkdtemp,
        readFile,
        rm,
        stat,
        writeFile,
        load,
        runCommand,
        resolveNativePageOpsPath,
        debug,
    };
});

vi.mock('@electron/utils/appTempDir', () => ({ getAppTempDir: () => '/tmp' }));

vi.mock('fs/promises', () => ({
    mkdir: async () => undefined,
    lstat: async () => ({
        isDirectory: () => true,
        isFile: () => true,
        isSymbolicLink: () => false,
    }),
    copyFile: mocks.copyFile,
    mkdtemp: mocks.mkdtemp,
    readFile: (path: string, ...args: unknown[]) =>
        path.endsWith('.evb-scratch-record')
            ? Promise.reject(Object.assign(new Error('no scratch record'), { code: 'ENOENT' }))
            : path.endsWith('.evb-managed-scratch.json')
              ? Promise.resolve(
                    JSON.stringify({
                        createdAt: 0,
                        pid: process.pid,
                        prefix: 'pdf-page-ops-',
                    }),
                )
              : Reflect.apply(mocks.readFile, undefined, [path, ...args]),
    rm: mocks.rm,
    stat: mocks.stat,
    writeFile: mocks.writeFile,
}));

vi.mock('pdf-lib', () => ({ PDFDocument: { load: mocks.load } }));

vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: async (path: string, request: TDesktopPageOpsRequest, options?: Parameters<typeof mocks.runCommand>[2]) => {
        await mocks.runCommand(path, request, options);
        return { report: [] };
    },
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: (
        command: TQpdfCommand,
        options?: {
            cancelGroup?: string;
            commandLabel?: string;
            signal?: AbortSignal;
        },
    ) => mocks.runCommand('/native/qpdf', command, options),
}));

vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({ resolveNativePageOpsPath: mocks.resolveNativePageOpsPath }));

vi.mock('@electron/utils/createLogger', () => ({
    createLogger: () => ({
        debug: mocks.debug,
        warn: vi.fn(),
        error: vi.fn(),
        info: vi.fn(),
    }),
}));

const { embedBookmarksIntoPdfFile } = await import('@electron/features/djvu/main/embedBookmarksIntoPdfFile');

const bookmarks: IPdfBookmarkEntry[] = [
    {
        title: 'Chapter 1',
        pageIndex: requirePageIndex(0),
        namedDest: null,
        bold: false,
        italic: false,
        color: null,
        items: [],
    },
];

describe('embedBookmarksIntoPdfFile native path', () => {
    beforeEach(() => {
        vi.clearAllMocks();
        mocks.resolveNativePageOpsPath.mockReturnValue('/native/evb-pdf-page-ops');
        mocks.runCommand.mockImplementation(
            async (
                _command: string,
                _args: TDesktopPageOpsRequest | TQpdfCommand,
                options?: {
                    cancelGroup?: string;
                    commandLabel?: string;
                    signal?: AbortSignal;
                },
            ) => ({
                stdout: options?.commandLabel === 'qpdf(djvu-bookmark-page-count)' ? '3\n' : '',
                stderr: '',
                success: true,
                exitCode: 0,
            }),
        );
        mocks.stat.mockResolvedValue({ size: 321 });
    });

    afterEach(() => {
        vi.unstubAllEnvs();
        vi.useRealTimers();
    });

    it('returns a typed native capability error when the native command fails', async () => {
        mocks.runCommand
            .mockImplementationOnce(async () => ({
                stdout: '3\n',
                stderr: '',
                success: true,
                exitCode: 0,
            }))
            .mockRejectedValueOnce(new Error('native failed'));

        const error = await embedBookmarksIntoPdfFile('/tmp/input.pdf', '/tmp/output.pdf', bookmarks).catch(
            (caughtError: unknown) => caughtError,
        );

        expect(error).toMatchObject({
            code: 'native-failure',
            name: 'PdfCombineCapabilityError',
            operation: 'djvu-bookmarks',
            cause: expect.objectContaining({ message: 'native failed' }),
        });
        expect(mocks.readFile).not.toHaveBeenCalled();
        expect(mocks.load).not.toHaveBeenCalled();
        expect(mocks.writeFile).not.toHaveBeenCalledWith('/tmp/output.pdf', expect.anything());
    });
});
