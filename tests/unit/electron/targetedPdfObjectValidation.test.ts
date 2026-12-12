import { describe, expect, it, vi } from 'vitest';
import { validateTargetedPdfObjects } from '@electron/features/documents/main/validateTargetedPdfObjects';

describe('targeted PDF object validation', () => {
    it('rejects a missing changed object', async () => {
        const run = vi.fn(async () => ({
            stdout: 'null\n',
            stderr: '',
            exitCode: 0,
        }));

        await expect(validateTargetedPdfObjects('/tmp/staged.pdf', '/usr/bin/qpdf', ['12 0 R'], run)).rejects.toThrow('12 0 R is missing');
    });
});
