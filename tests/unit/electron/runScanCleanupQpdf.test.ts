import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { TQpdfCommand } from '@contracts/qpdfCommand';
import { runScanCleanupQpdf } from '@electron/features/scan-cleanup/runScanCleanupQpdf';

const { runDesktopQpdfWasm } = vi.hoisted(() => ({ runDesktopQpdfWasm: vi.fn() }));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({ runDesktopQpdfWasm }));

const wasmPath = '/tools/evb-qpdf.wasm';
const result = { exitCode: 0, stdout: '', stderr: '' };
const commands: Array<[string, TQpdfCommand]> = [
    ['check', { command: 'check', inputPath: 'in.pdf' }],
    [
        'assemble the batch in supplied order',
        {
            command: 'assemble-pages',
            pages: [
                { source: 'file', inputPath: 'b.pdf' },
                { source: 'file', inputPath: 'a.pdf' },
                { source: 'file', inputPath: 'b.pdf' },
            ],
            outputPath: 'out.pdf',
        },
    ],
    [
        'coalesce with the primary catalog',
        {
            command: 'assemble-pages',
            primaryInputPath: 'a.pdf',
            coalesceContents: true,
            pages: [
                { source: 'file', inputPath: 'b.pdf', range: '2' },
                { source: 'primary', range: '1' },
            ],
            outputPath: 'out.pdf',
        },
    ],
    [
        'rotate in supplied order',
        {
            command: 'rotate',
            inputPath: 'in.pdf',
            outputPath: 'out.pdf',
            rotations: [
                { degrees: 270, range: '1-z:odd' },
                { degrees: 0, range: '2' },
            ],
        },
    ],
];

describe('Scan Cleanup qpdf port', () => {
    beforeEach(() => {
        runDesktopQpdfWasm.mockReset().mockResolvedValue(result);
    });

    it.each(commands)('runs the named %s command in the qpdf WASM worker at the selected binary', async (_name, command) => {
        const options = {
            signal: new AbortController().signal,
            timeoutMs: 42,
            allowedExitCodes: [0, 3],
            commandLabel: 'qpdf-port-test',
            cancelGroup: 'qpdf-test',
            maxStdoutBytes: 100,
            maxStderrBytes: 200,
            rejectOnStdoutTruncation: true,
            onTerminationProof: vi.fn(),
        };

        await expect(runScanCleanupQpdf(wasmPath, command, { ...options, log: vi.fn() })).resolves.toEqual(result);
        expect(runDesktopQpdfWasm).toHaveBeenCalledExactlyOnceWith(command, { ...options, wasmPath });
    });

    it('returns the worker rejection', async () => {
        const fault = new Error('worker failed');
        runDesktopQpdfWasm.mockRejectedValueOnce(fault);
        await expect(runScanCleanupQpdf(wasmPath, { command: 'check', inputPath: 'in.pdf' })).rejects.toBe(fault);
    });
});
