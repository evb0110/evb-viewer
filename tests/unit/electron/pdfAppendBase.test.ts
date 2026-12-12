import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { TQpdfCommand } from '@pdf-core/qpdfCommands';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const { runDesktopPageOpsWasmMock, runQpdfMock } = vi.hoisted(() => ({ runDesktopPageOpsWasmMock: vi.fn(), runQpdfMock: vi.fn() }));

vi.mock('@electron/native-tools/pdfPageOpsWorkerClient', () => ({
    runDesktopPageOpsWasm: (...args: unknown[]) => runDesktopPageOpsWasmMock(...args),
}));
vi.mock('@electron/native-tools/qpdfWasmWorkerClient', () => ({
    runDesktopQpdfWasm: (command: TQpdfCommand, options?: unknown) => runQpdfMock(command, options),
}));
vi.mock('@electron/features/page-ops/public/nativePageOpsPath', () => ({ resolveNativePageOpsPath: () => '/native/evb-pdf-page-ops' }));

const { normalizePdfAppendBase } = await import('@electron/pdf/pdfAppendBase');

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

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({ code: 'invalid-pdf' });
        expect(existsSync(rewrittenPath)).toBe(false);
        expect(existsSync(pageTreePath)).toBe(false);
        expect(existsSync(workingPath)).toBe(false);
    });

    it('propagates typed no-pages refusal when native page-tree repair leaves zero pages', async () => {
        runDesktopPageOpsWasmMock.mockImplementation(
            async (_binary: string, args: TDesktopPageOpsRequest<'appendAdmission' | 'repairPageTree'>) => {
                if (args.kind === 'appendAdmission') {
                    return REPAIRABLE_PAGE_TREE;
                }
                throw Object.assign(new Error('This PDF has no pages'), { code: 'no-pages' });
            },
        );

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({ code: 'no-pages' });
        expect(existsSync(workingPath)).toBe(false);
    });

    it('reuses a verified initialAdmission verdict without pre-probing the byte-identical staged copy and still re-probes after rewrite', async () => {
        const probePaths: string[] = [];
        runDesktopPageOpsWasmMock.mockImplementation(
            async (_binary: string, args: TDesktopPageOpsRequest<'appendAdmission' | 'repairPageTree'>) => {
                if (args.kind === 'appendAdmission') {
                    probePaths.push(args.inputPath);
                    return { verdict: 'appendable', reason: null };
                }
                throw new Error('unexpected repairPageTree');
            },
        );
        runQpdfMock.mockImplementation(async () => {
            writeFileSync(rewrittenPath, '%PDF-1.7\nrepaired\n%%EOF\n');
            return { exitCode: 0, stdout: '', stderr: '' };
        });

        await expect(
            normalizePdfAppendBase(sourcePath, workingPath, {
                initialAdmission: REPAIRABLE_XREF as { verdict: 'repairable'; repairKind: 'xref'; reason: string },
            }),
        ).resolves.toBe(true);

        expect(runQpdfMock).toHaveBeenCalledTimes(1);
        // Only the post-rewrite output is probed; the byte-identical sourcePath was NOT re-probed before qpdf ran.
        expect(probePaths).toEqual([rewrittenPath]);
        expect(existsSync(workingPath)).toBe(true);
    });
});
