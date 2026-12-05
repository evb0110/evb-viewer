import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {existsSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';

const {runNativeToolCommandMock, runQpdfMock} = vi.hoisted(() => ({runNativeToolCommandMock: vi.fn(), runQpdfMock: vi.fn()}));

vi.mock('@electron/native-tools/runNativeToolCommand', () => ({
    runNativeToolCommand: (...args: unknown[]) => runNativeToolCommandMock(...args),
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: (command: TQpdfCommand, options?: unknown) => runQpdfMock(command, options),
}));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({resolveNativePageOpsPath: () => '/native/evb-pdf-page-ops'}));

const {normalizePdfAppendBase} = await import('@electron/pdf/pdfAppendBase');

const REPAIRABLE_XREF = JSON.stringify({
    verdict: 'repairable',
    repairKind: 'xref',
    reason: 'damaged xref',
});
const REPAIRABLE_PAGE_TREE = JSON.stringify({
    verdict: 'repairable',
    repairKind: 'page-tree',
    reason: 'PDF page tree has repairable damage: root /Count larger than leaf count',
});

describe('normalizePdfAppendBase rewrite failures', () => {
    let dir = '';
    let sourcePath = '';
    let workingPath = '';
    let rewrittenPath = '';
    let pageTreePath = '';

    beforeEach(() => {
        dir = mkdtempSync(join(tmpdir(), 'pdf-append-base-'));
        sourcePath = join(dir, 'source.pdf');
        workingPath = join(dir, 'working.pdf');
        rewrittenPath = `${workingPath}.rewritten.pdf`;
        pageTreePath = `${workingPath}.page-tree.pdf`;
        writeFileSync(sourcePath, 'damaged');
        runNativeToolCommandMock.mockReset();
        runQpdfMock.mockReset();
    });

    afterEach(() => {
        rmSync(dir, {
            recursive: true,
            force: true,
        });
    });

    it('refuses a source qpdf cannot rewrite as an invalid PDF and leaves no rewrite leftover', async () => {
        runNativeToolCommandMock.mockResolvedValue({stdout: REPAIRABLE_XREF});
        runQpdfMock.mockImplementation(async () => {
            writeFileSync(rewrittenPath, 'partial');
            throw new Error('qpdf: unable to recover');
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({code: 'invalid-pdf'});
        expect(existsSync(rewrittenPath)).toBe(false);
        expect(existsSync(pageTreePath)).toBe(false);
        expect(existsSync(workingPath)).toBe(false);
    });

    it('propagates typed no-pages refusal when native page-tree repair leaves zero pages', async () => {
        runNativeToolCommandMock.mockImplementation(async (_binary: string, args: string[]) => {
            if (args[0] === 'append-admission') {
                return {stdout: REPAIRABLE_PAGE_TREE};
            }
            throw Object.assign(new Error('This PDF has no pages'), {code: 'no-pages'});
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({code: 'no-pages'});
        expect(existsSync(workingPath)).toBe(false);
    });
});
