import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

const { runDesktopEngineMock } = vi.hoisted(() => ({ runDesktopEngineMock: vi.fn() }));

vi.mock('@electron/engine', () => ({
    runDesktopEngine: (...args: unknown[]) => runDesktopEngineMock(...args),
}));

const { normalizePdfAppendBase } = await import('@electron/pdf/pdfAppendBase');

const REPAIRABLE_XREF = {
    verdict: 'repairable' as const,
    repairKind: 'xref' as const,
    reason: 'damaged xref',
};
const REPAIRABLE_PAGE_TREE = {
    verdict: 'repairable' as const,
    repairKind: 'page-tree' as const,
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
        runDesktopEngineMock.mockReset();
    });

    afterEach(() => {
        rmSync(dir, {
            recursive: true,
            force: true,
        });
    });

    it('refuses a source the engine cannot rewrite as an invalid PDF and leaves no rewrite leftover', async () => {
        runDesktopEngineMock.mockImplementation(async (job: { kind: string; options?: { kind?: string; operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'appendAdmission') {
                return { output: null, report: { pageCount: 0, bytes: 0, appended: false, data: REPAIRABLE_XREF } };
            }
            if (job.kind === 'pdf-structure' && job.options?.kind === 'rewrite') {
                writeFileSync(rewrittenPath, 'partial');
                throw new Error('unable to recover');
            }
            throw new Error(`unexpected job ${JSON.stringify(job)}`);
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({ code: 'invalid-pdf' });
        expect(existsSync(rewrittenPath)).toBe(false);
        expect(existsSync(pageTreePath)).toBe(false);
        expect(existsSync(workingPath)).toBe(false);
    });

    it('propagates typed no-pages refusal when native page-tree repair leaves zero pages', async () => {
        runDesktopEngineMock.mockImplementation(async (job: { kind: string; options?: { operation?: string } }) => {
            if (job.kind === 'pdf-operation' && job.options?.operation === 'appendAdmission') {
                return { output: null, report: { pageCount: 0, bytes: 0, appended: false, data: REPAIRABLE_PAGE_TREE } };
            }
            if (job.kind === 'pdf-operation' && job.options?.operation === 'repairPageTreeFile') {
                throw Object.assign(new Error('This PDF has no pages'), { code: 'no-pages' });
            }
            throw new Error(`unexpected job ${JSON.stringify(job)}`);
        });

        await expect(normalizePdfAppendBase(sourcePath, workingPath)).rejects.toMatchObject({ code: 'no-pages' });
        expect(existsSync(workingPath)).toBe(false);
    });

    it('reuses a verified initialAdmission verdict without pre-probing the byte-identical staged copy and still re-probes after rewrite', async () => {
        const probePaths: string[] = [];
        let rewriteCalls = 0;
        runDesktopEngineMock.mockImplementation(
            async (job: { kind: string; options?: { kind?: string; operation?: string } }, inputs: readonly string[]) => {
                if (job.kind === 'pdf-operation' && job.options?.operation === 'appendAdmission') {
                    probePaths.push(inputs[0]!);
                    return {
                        output: null,
                        report: { pageCount: 1, bytes: 0, appended: false, data: { verdict: 'appendable', reason: null } },
                    };
                }
                if (job.kind === 'pdf-structure' && job.options?.kind === 'rewrite') {
                    rewriteCalls += 1;
                    writeFileSync(rewrittenPath, '%PDF-1.7\nrepaired\n%%EOF\n');
                    return { output: rewrittenPath, report: { pageCount: 1, warnings: [] } };
                }
                throw new Error(`unexpected job ${JSON.stringify(job)}`);
            },
        );

        await expect(
            normalizePdfAppendBase(sourcePath, workingPath, {
                initialAdmission: REPAIRABLE_XREF,
            }),
        ).resolves.toBe(true);

        expect(rewriteCalls).toBe(1);
        expect(probePaths).toEqual([rewrittenPath]);
        expect(existsSync(workingPath)).toBe(true);
    });
});
