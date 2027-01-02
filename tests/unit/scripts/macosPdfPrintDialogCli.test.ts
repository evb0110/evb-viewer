import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { beforeAll, describe, expect, it } from 'vitest';

const macOsDescribe = process.platform === 'darwin' ? describe : describe.skip;
const helperPath = resolve(
    process.cwd(),
    '.tmp',
    'pdf-print-dialog',
    process.platform === 'darwin' ? `darwin-${process.arch}` : 'darwin-arm64',
    'bin',
    'pdf-print-dialog',
);
const samplePdfPath = resolve(process.cwd(), 'tests/fixtures/optimize-searchable-ccitt.pdf');

function runHelper(args: string[]) {
    return spawnSync(helperPath, args, {
        encoding: 'utf8',
        timeout: 30_000,
    });
}

macOsDescribe('macOS PDF print dialog CLI', () => {
    beforeAll(() => {
        const build = spawnSync('bash', ['scripts/build-macos-pdf-print-dialog.sh'], {
            cwd: process.cwd(),
            encoding: 'utf8',
            timeout: 60_000,
        });
        expect({
            status: build.status,
            stderr: build.stderr,
        }).toEqual({
            status: 0,
            stderr: '',
        });
    });

    it('rejects an unreadable PDF path', () => {
        const result = runHelper(['/definitely/missing/evb-print-dialog-test.pdf']);

        expect(result.status).toBe(65);
        expect(result.stdout).toBe('');
        expect(result.stderr).toBe('unable to open PDF\n');
    });

    it('accepts layout, actual-size, title, and save-to flags together', () => {
        const dir = mkdtempSync(join(tmpdir(), 'evb-print-dialog-'));
        try {
            const output = join(dir, 'saved.pdf');
            const result = runHelper([
                '--layout',
                '--actual-size',
                '--title',
                'Sample Document.pdf',
                '--save-to',
                output,
                '--',
                samplePdfPath,
            ]);

            expect({ status: result.status, stderr: result.stderr }).toEqual({
                status: 0,
                stderr: '',
            });
            expect(existsSync(output)).toBe(true);
            expect(statSync(output).size).toBeGreaterThan(0);
        } finally {
            rmSync(dir, { recursive: true, force: true });
        }
    });

    it('exits with an error instead of cancelled when save-to parent directory is missing', () => {
        const dir = mkdtempSync(join(tmpdir(), 'evb-print-dialog-'));
        try {
            const output = join(dir, 'missing-dir', 'saved.pdf');
            const result = runHelper(['--title', 'Sample.pdf', '--save-to', output, '--', samplePdfPath]);

            expect(result.status).toBe(73);
            expect(result.stderr).toBe('--save-to parent directory is not writable\n');
        } finally {
            rmSync(dir, { recursive: true, force: true });
        }
    });
});
