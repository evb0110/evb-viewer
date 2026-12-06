import type {TDesktopPageOpsRequest} from '@contracts/desktopPdfPageOps';
import type {TQpdfCommand} from '@pdf-core/qpdfCommands';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';
import {existsSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';

const {runDesktopPageOpsWasmMock, runQpdfMock} = vi.hoisted(() => ({runDesktopPageOpsWasmMock: vi.fn(), runQpdfMock: vi.fn()}));

vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: (...args: unknown[]) => runDesktopPageOpsWasmMock(...args),
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: (command: TQpdfCommand, options?: unknown) => runQpdfMock(command, options),
}));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({resolveNativePageOpsPath: () => '/native/evb-pdf-page-ops'}));

const {normalizePdfAppendBase} = await import('@electron/pdf/pdfAppendBase');

const REPAIRABLE_XREF = {
    verdict: 'repairable',
    repairKind: 'xref',
    reason: 'damaged xref',
};
const REPAIRABLE_PAGE_TREE = {
    verdict: 'repairable',
    repairKind: 'page-tree',
    reason: 'PDF page tree has repairable damage: root /Count larger than leaf count',
};
const APPENDABLE = {
    verdict: 'appendable',
    reason: null,
};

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
        runDesktopPageOpsWasmMock.mockReset();
        runQpdfMock.mockReset();
    });

    afterEach(() => {
        rmSync(dir, {
            recursive: true,
            force: true,
        });
    });

    it('refuses a source qpdf cannot rewrite as an invalid PDF and leaves no rewrite leftover', async () => {
        runDesktopPageOpsWasmMock.mockResolvedValue(REPAIRABLE_XREF);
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
        runDesktopPageOpsWasmMock.mockResolvedValue(REPAIRABLE_XREF);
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
        const calls: Array<TDesktopPageOpsRequest<'appendAdmission' | 'repairPageTree'>> = [];
        runDesktopPageOpsWasmMock.mockImplementation(
            async (_binary: string, args: TDesktopPageOpsRequest<'appendAdmission' | 'repairPageTree'>) => {
                calls.push(args);
                if (args.kind === 'appendAdmission') {
                    return args.inputPath === sourcePath ? REPAIRABLE_PAGE_TREE : APPENDABLE;
                }
                if (args.kind === 'repairPageTree') {
                    writeFileSync(args.outputPath, 'repaired-native');
                    return {written: true};
                }
                throw new Error(`unexpected command: ${JSON.stringify(args)}`);
            },
        );

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).resolves.toBe(true);
        expect(calls.map((args) => args.kind)).toEqual(['appendAdmission', 'repairPageTree', 'appendAdmission']);
        expect(runQpdfMock).not.toHaveBeenCalled();
        expect(existsSync(workingPath)).toBe(true);
        expect(existsSync(pageTreePath)).toBe(false);
    });

    it('runs bounded xref rewrite followed by native page-tree repair for mixed damage', async () => {
        const calls: Array<TDesktopPageOpsRequest<'appendAdmission' | 'repairPageTree'>> = [];
        runDesktopPageOpsWasmMock.mockImplementation(
            async (_binary: string, args: TDesktopPageOpsRequest<'appendAdmission' | 'repairPageTree'>) => {
                calls.push(args);
                if (args.kind === 'appendAdmission') {
                    if (args.inputPath === sourcePath) {
                        return REPAIRABLE_XREF;
                    }
                    if (args.inputPath === rewrittenPath) {
                        return REPAIRABLE_PAGE_TREE;
                    }
                    return APPENDABLE;
                }
                if (args.kind === 'repairPageTree') {
                    writeFileSync(args.outputPath, 'repaired-mixed');
                    return {written: true};
                }
                throw new Error(`unexpected command: ${JSON.stringify(args)}`);
            },
        );

        runQpdfMock.mockImplementation(async () => {
            writeFileSync(rewrittenPath, 'qpdf-rewritten');
            return {stdout: ''};
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).resolves.toBe(true);
        expect(runQpdfMock).toHaveBeenCalledExactlyOnceWith(
            {command: 'rewrite', inputPath: sourcePath, outputPath: rewrittenPath},
            expect.any(Object),
        );
        expect(runQpdfMock.mock.invocationCallOrder[0]).toBeGreaterThan(runDesktopPageOpsWasmMock.mock.invocationCallOrder[0]!);
        expect(runQpdfMock.mock.invocationCallOrder[0]).toBeLessThan(runDesktopPageOpsWasmMock.mock.invocationCallOrder[1]!);
        expect(calls.map((args) => args.kind)).toEqual(['appendAdmission', 'appendAdmission', 'repairPageTree', 'appendAdmission']);
        expect(existsSync(workingPath)).toBe(true);
        expect(existsSync(rewrittenPath)).toBe(false);
        expect(existsSync(pageTreePath)).toBe(false);
    });

    it('propagates typed no-pages refusal when native page-tree repair leaves zero pages', async () => {
        runDesktopPageOpsWasmMock.mockImplementation(
            async (_binary: string, args: TDesktopPageOpsRequest<'appendAdmission' | 'repairPageTree'>) => {
                if (args.kind === 'appendAdmission') {
                    return REPAIRABLE_PAGE_TREE;
                }
                throw Object.assign(new Error('This PDF has no pages'), {code: 'no-pages'});
            },
        );

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({code: 'no-pages'});
        expect(existsSync(workingPath)).toBe(false);
    });
});
