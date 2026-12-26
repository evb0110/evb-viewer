import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { beforeAll, describe, expect, it } from 'vitest';
import { resolvePlatformArchTag } from '@electron/utils/platformArch';

const macOsDescribe = process.platform === 'darwin' ? describe : describe.skip;
const helperPath = resolve(
    process.cwd(),
    '.tmp',
    'pdf-print-dialog',
    process.platform === 'darwin' ? resolvePlatformArchTag() : 'darwin-arm64',
    'bin',
    'pdf-print-dialog',
);

function runHelper(args: string[]) {
    return spawnSync(helperPath, args, {
        encoding: 'utf8',
        timeout: 30_000,
    });
}

function makePdf(widthPt: number, heightPt: number, contentStream = '0 0 0 rg 10 10 100 100 re f'): Buffer {
    const objects = [
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n',
        `3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${widthPt} ${heightPt}] /Contents 4 0 R >>\nendobj\n`,
        `4 0 obj\n<< /Length ${Buffer.byteLength(contentStream, 'utf8')} >>\nstream\n${contentStream}\nendstream\nendobj\n`,
    ];
    let pdf = '%PDF-1.4\n';
    const offsets: number[] = [0];
    for (const object of objects) {
        offsets.push(Buffer.byteLength(pdf, 'utf8'));
        pdf += object;
    }
    const xrefOffset = Buffer.byteLength(pdf, 'utf8');
    pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
    for (let i = 1; i < offsets.length; i += 1) {
        pdf += `${String(offsets[i]).padStart(10, '0')} 00000 n \n`;
    }
    pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    return Buffer.from(pdf, 'utf8');
}

function readFirstMediaBox(pdfBytes: Buffer): [number, number, number, number] {
    const text = pdfBytes.toString('latin1');
    const match = /\/MediaBox\s*\[\s*(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)\s*\]/.exec(text);
    if (!match) {
        throw new Error('Expected /MediaBox in output PDF');
    }
    return [Number(match[1]), Number(match[2]), Number(match[3]), Number(match[4])];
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

    it('rejects invalid scaling or orientation options with exit 64', () => {
        const badScaling = runHelper(['--scaling', 'stretch', '/tmp/input.pdf']);
        expect(badScaling.status).toBe(64);

        const badOrientation = runHelper(['--orientation', 'sideways', '/tmp/input.pdf']);
        expect(badOrientation.status).toBe(64);
    });

    it('reports failure (exit 1, not cancelled exit 2) when headless --save-to cannot write output', () => {
        const dir = mkdtempSync(join(tmpdir(), 'evb-print-dialog-fail-'));
        try {
            const inputPath = join(dir, 'sample.pdf');
            writeFileSync(inputPath, makePdf(300, 200));

            const result = runHelper([
                '--save-to',
                join(dir, 'missing-subdir', 'output.pdf'),
                '--title',
                'Quarterly Report.pdf',
                inputPath,
            ]);

            expect(result.status).toBe(1);
            expect(result.stderr).toContain('print failed');
        } finally {
            rmSync(dir, { recursive: true, force: true });
        }
    });

    it('prints headlessly with --title, --scaling, and --orientation options', () => {
        const dir = mkdtempSync(join(tmpdir(), 'evb-print-dialog-opts-'));
        try {
            const inputPath = join(dir, 'small.pdf');
            writeFileSync(inputPath, makePdf(300, 200));

            const portraitOut = join(dir, 'portrait.pdf');
            const portrait = runHelper([
                '--save-to',
                portraitOut,
                '--title',
                'Notes.pdf',
                '--scaling',
                'shrink-to-fit',
                '--orientation',
                'portrait',
                '--',
                inputPath,
            ]);
            expect({ status: portrait.status, stderr: portrait.stderr }).toEqual({ status: 0, stderr: '' });
            const portraitBox = readFirstMediaBox(readFileSync(portraitOut));
            expect(portraitBox[3] - portraitBox[1]).toBeGreaterThan(portraitBox[2] - portraitBox[0]);

            const landscapeOut = join(dir, 'landscape.pdf');
            const landscape = runHelper([
                '--save-to',
                landscapeOut,
                '--title',
                'Wide.pdf',
                '--scaling',
                'actual-size',
                '--orientation',
                'landscape',
                inputPath,
            ]);
            expect({ status: landscape.status, stderr: landscape.stderr }).toEqual({ status: 0, stderr: '' });
            const landscapeBox = readFirstMediaBox(readFileSync(landscapeOut));
            expect(landscapeBox[2] - landscapeBox[0]).toBeGreaterThan(landscapeBox[3] - landscapeBox[1]);

            const fitOut = join(dir, 'fit.pdf');
            const fit = runHelper(['--save-to', fitOut, '--scaling', 'fit', '--orientation', 'auto', inputPath]);
            expect({ status: fit.status, stderr: fit.stderr }).toEqual({ status: 0, stderr: '' });
            expect(readFileSync(fitOut).subarray(0, 5).toString('latin1')).toBe('%PDF-');
        } finally {
            rmSync(dir, { recursive: true, force: true });
        }
    });
});
