import { describe, expect, it, vi } from 'vitest';
import { type TRunQpdfValidationCommand, validateTargetedPdfObjects } from '@electron/features/documents/main/validateTargetedPdfObjects';

describe('validateTargetedPdfObjects', () => {
    it('inspects decimal references in order with separate capture and time bounds for every object', async () => {
        const run = vi.fn<TRunQpdfValidationCommand>().mockResolvedValue({ exitCode: 0, stdout: '<<>>', stderr: '' });
        const limits = { timeoutMs: 60_000, maxStdoutBytes: 1024 ** 2, maxStderrBytes: 256 * 1024 };

        await validateTargetedPdfObjects('/staged.pdf', '/qpdf.wasm', ['00012 02 R', '9007199254740993 0 R'], run);

        expect(run.mock.calls).toEqual([
            [
                '/qpdf.wasm',
                { command: 'inspect', inspect: { kind: 'object', inputPath: '/staged.pdf', objectNumber: '00012', generation: '02' } },
                limits,
            ],
            [
                '/qpdf.wasm',
                {
                    command: 'inspect',
                    inspect: { kind: 'object', inputPath: '/staged.pdf', objectNumber: '9007199254740993', generation: '0' },
                },
                limits,
            ],
        ]);
    });

    it.each(['-1 0 R', '1 +0 R', '0x1 0 R', '1e0 0 R', '1\t0 R', '1  0 R', '١ 0 R', '1 0 r', '1 0 R\n', '1 0 R --check'])(
        'refuses %j before invoking qpdf',
        async (reference) => {
            const run = vi.fn<TRunQpdfValidationCommand>();
            await expect(validateTargetedPdfObjects('/staged.pdf', '/qpdf.wasm', [reference], run)).rejects.toThrow(
                'Invalid changed PDF object reference',
            );
            expect(run).not.toHaveBeenCalled();
        },
    );

    it.each(['\n \t', ' \nnull\n'])('rejects missing xref output %j', async (stdout) => {
        const run = vi.fn<TRunQpdfValidationCommand>().mockResolvedValue({ exitCode: 0, stdout, stderr: '' });
        await expect(validateTargetedPdfObjects('/staged.pdf', '/qpdf.wasm', ['12 2 R'], run)).rejects.toThrow(
            'Changed PDF object 12 2 R is missing from the staged output xref',
        );
    });
});
