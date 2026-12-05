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
const APPENDABLE = JSON.stringify({
    verdict: 'appendable',
    reason: null,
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

    it('refuses a rewrite that still cannot take an edit and removes it', async () => {
        runNativeToolCommandMock.mockResolvedValue({stdout: REPAIRABLE_XREF});
        runQpdfMock.mockImplementation(async () => {
            writeFileSync(rewrittenPath, 'still damaged');
            return {stdout: ''};
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({code: 'invalid-pdf'});
        expect(existsSync(rewrittenPath)).toBe(false);
        expect(existsSync(pageTreePath)).toBe(false);
        expect(existsSync(workingPath)).toBe(false);
    });

    it('runs native page-tree repair directly without calling qpdf for page-tree damage', async () => {
        const calls: string[][] = [];
        runNativeToolCommandMock.mockImplementation(async (_binary: string, args: string[]) => {
            calls.push(args);
            if (args[0] === 'append-admission') {
                return {stdout: args[2] === sourcePath ? REPAIRABLE_PAGE_TREE : APPENDABLE};
            }
            if (args[0] === 'repair-page-tree') {
                writeFileSync(pageTreePath, 'repaired-native');
                return {stdout: ''};
            }
            throw new Error(`unexpected command: ${args.join(' ')}`);
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).resolves.toBe(true);
        expect(calls.map((args) => args[0])).toEqual(['append-admission', 'repair-page-tree', 'append-admission']);
        expect(runQpdfMock).not.toHaveBeenCalled();
        expect(existsSync(workingPath)).toBe(true);
        expect(existsSync(pageTreePath)).toBe(false);
    });

    it('runs bounded xref rewrite followed by native page-tree repair for mixed damage', async () => {
        const calls: string[][] = [];
        runNativeToolCommandMock.mockImplementation(async (_binary: string, args: string[]) => {
            calls.push(args);
            if (args[0] === 'append-admission') {
                if (args[2] === sourcePath) {
                    return {stdout: REPAIRABLE_XREF};
                }
                if (args[2] === rewrittenPath) {
                    return {stdout: REPAIRABLE_PAGE_TREE};
                }
                return {stdout: APPENDABLE};
            }
            if (args[0] === 'repair-page-tree') {
                writeFileSync(pageTreePath, 'repaired-mixed');
                return {stdout: ''};
            }
            throw new Error(`unexpected command: ${args.join(' ')}`);
        });

        runQpdfMock.mockImplementation(async () => {
            writeFileSync(rewrittenPath, 'qpdf-rewritten');
            return {stdout: ''};
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).resolves.toBe(true);
        expect(runQpdfMock).toHaveBeenCalledExactlyOnceWith(
            {command: 'rewrite', inputPath: sourcePath, outputPath: rewrittenPath},
            expect.any(Object),
        );
        expect(runQpdfMock.mock.invocationCallOrder[0]).toBeGreaterThan(runNativeToolCommandMock.mock.invocationCallOrder[0]!);
        expect(runQpdfMock.mock.invocationCallOrder[0]).toBeLessThan(runNativeToolCommandMock.mock.invocationCallOrder[1]!);
        expect(calls.map((args) => args[0])).toEqual(['append-admission', 'append-admission', 'repair-page-tree', 'append-admission']);
        expect(existsSync(workingPath)).toBe(true);
        expect(existsSync(rewrittenPath)).toBe(false);
        expect(existsSync(pageTreePath)).toBe(false);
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
