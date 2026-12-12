import { copyFile, mkdir, mkdtemp, open as fsOpen, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import type { FileHandle } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    createFileBackedScanCleanupDetectionResultStore,
    createFileBackedScanCleanupResultStore,
} from '@evb/scan-cleanup/core/fileBackedResultStore';
import { createMemoryScanCleanupDetectionResultStore } from '@evb/scan-cleanup/core/createMemoryScanCleanupDetectionResultStore';
import {
    preserveScanCleanupJsonEvidence,
    type IScanCleanupEvidenceFileSystem,
} from '@evb/scan-cleanup/core/preserveScanCleanupJsonEvidence';
import type { IScanCleanupDetectionResult } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { requirePageNumber } from '@contracts/pageNumbers';

const roots: string[] = [];

interface IValueRecord {
    pageNumber: number;
    value: string;
}

afterEach(async () => {
    await Promise.all(
        roots.splice(0).map((root) =>
            rm(root, {
                force: true,
                recursive: true,
            }),
        ),
    );
});

describe('file-backed scan-cleanup result store', () => {
    it('uses the injected filesystem for JSON evidence preservation', async () => {
        const scratch = await mkdtemp(join(tmpdir(), 'scan-cleanup-evidence-scratch-'));
        const evidence = await mkdtemp(join(tmpdir(), 'scan-cleanup-evidence-output-'));
        roots.push(scratch, evidence);
        const report = JSON.stringify({ pagesSidecarPath: join(scratch, 'pages.json') });
        await writeFile(join(scratch, 'pages.json'), '{}\n');
        await writeFile(join(scratch, 'scan-cleanup-representation-report.json'), report);
        const fileSystem: IScanCleanupEvidenceFileSystem = {
            copyFile,
            mkdir: async (path, options) => {
                await mkdir(path, options);
            },
            readdir,
            readFile,
            writeFile,
        };
        await preserveScanCleanupJsonEvidence(scratch, vi.fn(), evidence, fileSystem);

        await rm(scratch, {
            force: true,
            recursive: true,
        });
        expect((await readdir(evidence)).sort()).toEqual([
            'pages.json',
            'scan-cleanup-evidence-manifest.json',
            'scan-cleanup-representation-report.json',
        ]);
        expect(await readFile(join(evidence, 'pages.json'), 'utf8')).toBe('{}\n');
        expect(JSON.parse(await readFile(join(evidence, 'scan-cleanup-representation-report.json'), 'utf8'))).toMatchObject({
            pagesSidecarPath: join(evidence, 'pages.json'),
        });
    });

    it('finishes every record and index entry a file write stores only in part', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-result-store-short-write-test-'));
        roots.push(root);
        // A write may store fewer bytes than it was given; this handle never
        // stores more than ten at a time.
        const storingTenBytesPerWrite = (handle: FileHandle) =>
            new Proxy(handle, {
                get(target, key) {
                    if (key === 'write') {
                        return (data: Buffer | string, offset: number, length?: number | string, position?: number) => {
                            const bytes = typeof data === 'string' ? Buffer.from(data, 'utf8') : data;
                            const start = typeof data === 'string' ? 0 : offset;
                            const available = typeof length === 'number' ? length : bytes.byteLength - start;
                            const at = typeof data === 'string' ? offset : position;
                            return target.write(bytes, start, Math.min(10, available), at);
                        };
                    }
                    const value = Reflect.get(target, key) as unknown;
                    return typeof value === 'function' ? value.bind(target) : value;
                },
            });
        const store = await createFileBackedScanCleanupResultStore<IValueRecord>({
            fileSystem: {
                mkdtemp,
                open: async (path, flags) => storingTenBytesPerWrite(await fsOpen(path, flags)),
                rm,
            },
            pageCount: 2,
            pageNumberOf: (record) => record.pageNumber,
            rootDir: root,
        });
        await store.append({
            pageNumber: 1,
            value: 'first record, longer than one short write',
        });
        await store.append({
            pageNumber: 2,
            value: 'second record',
        });

        await expect(store.getPage(1)).resolves.toEqual({
            pageNumber: 1,
            value: 'first record, longer than one short write',
        });
        await expect(store.getPage(2)).resolves.toEqual({
            pageNumber: 2,
            value: 'second record',
        });
        expect(store.resultCount).toBe(2);
        await store.close();
    });

    it('reads a range in page order across replaced, long and missing records', async () => {
        const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-result-store-range-test-'));
        roots.push(root);
        const store = await createFileBackedScanCleanupResultStore<IValueRecord>({
            pageCount: 5,
            pageNumberOf: (record) => record.pageNumber,
            rootDir: root,
        });
        const long = 'y'.repeat(300_000);
        await store.append({
            pageNumber: 1,
            value: 'one',
        });
        await store.append({
            pageNumber: 2,
            value: 'two',
        });
        await store.append({
            pageNumber: 3,
            value: long,
        });
        await store.append({
            pageNumber: 5,
            value: 'five',
        });
        // A replacement is appended at the end, after page 5's record.
        await store.replace(2, {
            pageNumber: 2,
            value: 'two, revised',
        });

        await expect(store.readRange(1, 6)).resolves.toEqual([
            {
                pageNumber: 1,
                value: 'one',
            },
            {
                pageNumber: 2,
                value: 'two, revised',
            },
            {
                pageNumber: 3,
                value: long,
            },
            {
                pageNumber: 5,
                value: 'five',
            },
        ]);
        await store.close();
    });
});

function detectionResult(
    pageNumber: number,
    classification: IScanCleanupDetectionResult['classification'] = 'single-uncut-page',
): IScanCleanupDetectionResult {
    return {
        pageNumber: requirePageNumber(pageNumber),
        revision: 1,
        classification,
        confidence: 1,
        cutterXPx: null,
        tier1Verdict: classification,
        reconciled: false,
        clusterAgreement: 1,
        documentPrior: null,
        recommendedOutputMode: 'grayscale',
        outputModeDiagnostics: { rule: 'blank' } as NonNullable<IScanCleanupDetectionResult['outputModeDiagnostics']>,
    };
}

// Desktop keeps detection records on disk; the browser, which has no scratch
// filesystem, keeps the same records in memory. Both obey one contract.
describe.each([
    {
        name: 'file-backed',
        create: async (pageCount: number, maxReadPages?: number) => {
            const root = await mkdtemp(join(tmpdir(), 'scan-cleanup-result-store-test-'));
            roots.push(root);
            return createFileBackedScanCleanupDetectionResultStore({
                pageCount,
                rootDir: root,
                ...(maxReadPages === undefined ? {} : { maxReadPages }),
            });
        },
    },
    {
        name: 'memory',
        create: async (pageCount: number, maxReadPages?: number) => createMemoryScanCleanupDetectionResultStore(pageCount, maxReadPages),
    },
])('$name scan-cleanup detection result store', ({ create }) => {
    it('keeps one record per page without analysis-only diagnostics', async () => {
        const store = await create(3);
        await store.append(detectionResult(2));
        await expect(store.append(detectionResult(2))).rejects.toThrow('already contains page 2');
        await expect(store.replace(1, detectionResult(1))).rejects.toThrow('cannot replace missing page 1');
        await expect(store.replace(2, detectionResult(3))).rejects.toThrow('received page 3 for page 2');
        await store.replace(2, detectionResult(2, 'two-page-spread'));

        const persisted = await store.getPage(2);
        expect(persisted).not.toHaveProperty('outputModeDiagnostics');
        expect(persisted?.classification).toBe('two-page-spread');
        expect(store.resultCount).toBe(1);
        expect(await store.getPage(1)).toBeUndefined();
        await expect(store.getPage(4)).rejects.toThrow('has no page 4');
        await store.close();
    });

    it('refuses to read chunks once closed, including when a chunk closes it', async () => {
        const store = await create(4, 2);
        await store.append(detectionResult(3));
        const chunks: number[] = [];
        await expect(
            store.forEachChunk(async (_results, firstPageNumber) => {
                chunks.push(firstPageNumber);
                await store.close();
            }),
        ).rejects.toThrow('closed');
        expect(chunks).toEqual([1]);

        const empty = await create(0);
        await empty.close();
        await expect(empty.forEachChunk(() => undefined)).rejects.toThrow('closed');
    });
});

describe('memory detection preview snapshots', () => {
    it('captures detached page evidence and append/replace layouts together', async () => {
        const store = createMemoryScanCleanupDetectionResultStore(2000, 1);
        await store.append(detectionResult(1, 'two-page-spread'));
        await store.append(detectionResult(2000, 'two-page-spread'));
        const pending = store.readPreviewSnapshot(1, true);
        await store.replace(1, detectionResult(1));
        await store.replace(2000, detectionResult(2000));
        const before = await pending;
        expect(before.page?.classification).toBe('two-page-spread');
        expect(before.layoutByPage).toEqual({
            '1': 'two-page-spread',
            '2000': 'two-page-spread',
        });
        before.layoutByPage['1'] = 'single-uncut-page';
        const after = await store.readPreviewSnapshot(1, true);
        expect(after.page?.classification).toBe('single-uncut-page');
        expect(after.layoutByPage).toEqual({
            '1': 'single-uncut-page',
            '2000': 'single-uncut-page',
        });
        await expect(store.readPreviewSnapshot(2, false)).resolves.toEqual({
            page: undefined,
            layoutByPage: {},
        });
        await store.close();
        await expect(store.readPreviewSnapshot(1, true)).rejects.toThrow('closed');
    });
});
