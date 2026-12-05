import type * as AppTempDir from '@electron/utils/appTempDir';
import type * as FileSystem from 'node:fs/promises';
import {createHash} from 'node:crypto';
import {
    existsSync,
    mkdirSync,
    linkSync,
    mkdtempSync,
    renameSync,
    statSync,
    unlinkSync,
    utimesSync,
    readFileSync,
    rmSync,
    writeFileSync,
} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {DJVU_ENGINE_REVISION} from '@contracts/djvuEngine';
import {
    assertDjvuSourceIdentity,
    createDjvuDiskQuotaMonitor,
    openDjvuArtifactJob,
    pruneStaleDjvuArtifactJobs,
    releaseDjvuArtifactConsumer,
} from '@electron/features/djvu/main/djvuArtifactManifest';

const pruneState = vi.hoisted(() => ({
    root: '',
    manifest: '',
    intercept: false,
    captured: Promise.withResolvers<undefined>(),
    resume: Promise.withResolvers<undefined>(),
}));

vi.mock('@electron/utils/appTempDir', async (importOriginal) => {
    const actual = await importOriginal<typeof AppTempDir>();
    return {
        ...actual,
        getAppTempDir: () => pruneState.root || actual.getAppTempDir(),
    };
});
vi.mock('node:fs/promises', async (importOriginal) => {
    const actual = await importOriginal<typeof FileSystem>();
    return {
        ...actual,
        stat: async (...args: Parameters<typeof actual.stat>) => {
            const info = await actual.stat(...args);
            if (pruneState.intercept && String(args[0]) === pruneState.manifest) {
                pruneState.intercept = false;
                pruneState.captured.resolve(undefined);
                await pruneState.resume.promise;
            }
            return info;
        },
    };
});

describe('DjVu artifact manifests', () => {
    const directories: string[] = [];

    afterEach(() => {
        for (const directory of directories) {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
        directories.length = 0;
    });

    it('keeps checkpoint source bytes valid across native input hard-link aliases', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-source-link-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        const aliasPath = join(directory, 'input.djvu');
        writeFileSync(sourcePath, 'source bytes');
        const job = await openDjvuArtifactJob(
            sourcePath,
            [
                {
                    startPage: 1,
                    endPage: 1,
                },
            ],
            {},
        );
        try {
            vi.stubGlobal('process', {
                ...process,
                platform: 'win32',
            });
            linkSync(sourcePath, aliasPath);
            expect(readFileSync(aliasPath)).toEqual(readFileSync(sourcePath));
            await expect(assertDjvuSourceIdentity(sourcePath, job.sourceIdentity)).resolves.toBeUndefined();
            unlinkSync(aliasPath);
            await expect(assertDjvuSourceIdentity(sourcePath, job.sourceIdentity)).resolves.toBeUndefined();
        } finally {
            vi.unstubAllGlobals();
            await job.cleanup?.();
        }
    });

    it('rejects byte edits to the same source file during a checkpoint export', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-source-write-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'AAAA');
        const timestamp = new Date('2020-01-01T00:00:00Z');
        utimesSync(sourcePath, timestamp, timestamp);
        const job = await openDjvuArtifactJob(
            sourcePath,
            [
                {
                    startPage: 1,
                    endPage: 1,
                },
            ],
            {},
        );
        try {
            writeFileSync(sourcePath, 'BBBB');
            expect(statSync(sourcePath, {bigint: true}).ino).toBe(job.sourceIdentity.ino);
            await expect(assertDjvuSourceIdentity(sourcePath, job.sourceIdentity)).rejects.toThrow('source changed');
        } finally {
            await job.cleanup?.();
        }
    });

    it('rejects a replaced source even when its size and modification time match', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-source-replace-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        const replacementPath = join(directory, 'replacement.djvu');
        writeFileSync(sourcePath, 'AAAA');
        // An exact whole-second timestamp round trips on all three filesystems.
        const timestamp = new Date('2020-01-01T00:00:00Z');
        utimesSync(sourcePath, timestamp, timestamp);
        const job = await openDjvuArtifactJob(
            sourcePath,
            [
                {
                    startPage: 1,
                    endPage: 1,
                },
            ],
            {},
        );
        try {
            writeFileSync(replacementPath, 'BBBB');
            utimesSync(replacementPath, timestamp, timestamp);
            renameSync(replacementPath, sourcePath);
            expect(statSync(sourcePath, {bigint: true}).mtimeNs).toBe(job.sourceIdentity.mtimeNs);
            expect(readFileSync(sourcePath, 'utf8')).toBe('BBBB');
            await expect(assertDjvuSourceIdentity(sourcePath, job.sourceIdentity)).rejects.toThrow('source changed');
        } finally {
            await job.cleanup?.();
        }
    });

    it('reuses verified page ranges and resets interrupted ranges', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-manifest-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const ranges = [
            {
                startPage: 1,
                endPage: 2,
            },
            {
                startPage: 3,
                endPage: 4,
            },
        ];
        const first = await openDjvuArtifactJob(sourcePath, ranges, {});
        writeFileSync(first.manifest.ranges[0]!.outputPath, 'valid-pdf-range');
        await first.updateRange(0, {
            status: 'verified',
            size: 15,
        });
        await first.updateRange(1, {status: 'running'});
        await first.close();
        const savedManifest = JSON.parse(readFileSync(first.manifestPath, 'utf8')) as Record<string, unknown> & {
            ranges: Array<Record<string, unknown>>;
        };
        savedManifest.extra = 'stripped';
        savedManifest.ranges[0]!.extra = 'stripped';
        writeFileSync(first.manifestPath, JSON.stringify(savedManifest));

        const resumed = await openDjvuArtifactJob(sourcePath, ranges, {});

        expect(resumed.directory).toBe(first.directory);
        expect(Object.hasOwn(resumed.manifest, 'extra')).toBe(false);
        expect(Object.hasOwn(resumed.manifest.ranges[0]!, 'extra')).toBe(false);
        expect(resumed.manifest.ranges.map((range) => range.status)).toEqual(['verified', 'pending']);
        await resumed.cleanup?.();
    });

    it('misses a recipe version 4 (r1) checkpoint and resumes a version 5 (DJVU_ENGINE_REVISION) checkpoint', async () => {
        const root = mkdtempSync(join(tmpdir(), 'evb-djvu-recipe-v5-test-'));
        directories.push(root);
        pruneState.root = root;
        try {
            const sourcePath = join(root, 'source.djvu');
            writeFileSync(sourcePath, 'djvu-source-v5');
            const sourceSha256 = createHash('sha256').update('djvu-source-v5').digest('hex');
            const ranges = [{startPage: 1, endPage: 1}];

            // Seed a legacy recipe v4 checkpoint using the old hardcoded r1 identifier.
            const legacyV4Fingerprint = createHash('sha256')
                .update(
                    JSON.stringify({
                        sourcePath,
                        sourceSha256,
                        subsample: 1,
                        artifactKind: 'pdf-range',
                        qualityPreset: '',
                        pageRanges: ranges,
                        recipe: {
                            version: 4,
                            djvulibre: 'evb-djvulibre-3.5.30-r1',
                            imageCombine: null,
                        },
                    }),
                )
                .digest('hex');
            const legacyDir = join(root, 'djvu-artifact-jobs', legacyV4Fingerprint);
            mkdirSync(legacyDir, {recursive: true});
            const legacyOutputPath = join(legacyDir, 'pages-1-1.pdf');
            writeFileSync(legacyOutputPath, 'stale-v4-bytes');
            writeFileSync(
                join(legacyDir, 'manifest.json'),
                JSON.stringify({
                    version: 2,
                    fingerprint: legacyV4Fingerprint,
                    sourcePath,
                    sourceSha256,
                    createdAtMs: Date.now(),
                    updatedAtMs: Date.now(),
                    ranges: [
                        {
                            startPage: 1,
                            endPage: 1,
                            outputPath: legacyOutputPath,
                            status: 'verified',
                            size: 14,
                            sha256: createHash('sha256').update('stale-v4-bytes').digest('hex'),
                        },
                    ],
                }),
            );

            // Opening under recipe v5 must miss the legacy v4 directory.
            const expectedV5Fingerprint = createHash('sha256')
                .update(
                    JSON.stringify({
                        sourcePath,
                        sourceSha256,
                        subsample: 1,
                        artifactKind: 'pdf-range',
                        qualityPreset: '',
                        pageRanges: ranges,
                        recipe: {
                            version: 5,
                            djvulibre: `evb-djvulibre-${DJVU_ENGINE_REVISION}`,
                            imageCombine: null,
                        },
                    }),
                )
                .digest('hex');
            const firstV5 = await openDjvuArtifactJob(sourcePath, ranges, {});
            expect(firstV5.manifest.fingerprint).toBe(expectedV5Fingerprint);
            expect(firstV5.manifest.fingerprint).not.toBe(legacyV4Fingerprint);
            expect(firstV5.manifest.ranges[0]?.status).toBe('pending');

            writeFileSync(firstV5.manifest.ranges[0]!.outputPath, 'fresh-v5-bytes');
            await firstV5.updateRange(0, {status: 'verified'});
            await firstV5.close();

            // Reopening the v5 job resumes the verified artifact.
            const resumedV5 = await openDjvuArtifactJob(sourcePath, ranges, {});
            expect(resumedV5.directory).toBe(firstV5.directory);
            expect(resumedV5.manifest.ranges[0]?.status).toBe('verified');
            expect(readFileSync(resumedV5.manifest.ranges[0]!.outputPath, 'utf8')).toBe('fresh-v5-bytes');
            await resumedV5.cleanup?.();
        } finally {
            pruneState.root = '';
        }
    });

    it('reuses saved bytes only with the same host-I/O Wasm combiner digest', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-recipe-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        const wasmV1Path = join(directory, 'combiner-v1.wasm');
        const wasmV2Path = join(directory, 'combiner-v2.wasm');
        writeFileSync(sourcePath, 'djvu-source');
        writeFileSync(wasmV1Path, 'old-host-wasm-bytes');
        writeFileSync(wasmV2Path, 'new-host-wasm-bytes');
        const ranges = [
            {
                startPage: 1,
                endPage: 1,
            },
        ];
        try {
            vi.stubEnv('EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH', wasmV1Path);
            vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {
                'pdf-image-combine-host': createHash('sha256').update(readFileSync(wasmV1Path)).digest('hex'),
            });
            const first = await openDjvuArtifactJob(sourcePath, ranges, {artifactKind: 'compact-page'});
            writeFileSync(first.manifest.ranges[0]!.outputPath, 'old-recipe-pixels');
            await first.updateRange(0, {status: 'verified'});
            await first.close();

            const same = await openDjvuArtifactJob(sourcePath, ranges, {artifactKind: 'compact-page'});
            expect(same.manifest.ranges[0]!.status).toBe('verified');
            expect(readFileSync(same.manifest.ranges[0]!.outputPath, 'utf8')).toBe('old-recipe-pixels');
            await same.close();

            vi.stubEnv('EVB_PDF_IMAGE_COMBINE_HOST_WASM_PATH', wasmV2Path);
            vi.stubGlobal('__EVB_DESKTOP_WASM_SHA256__', {
                'pdf-image-combine-host': createHash('sha256').update(readFileSync(wasmV2Path)).digest('hex'),
            });
            const changed = await openDjvuArtifactJob(sourcePath, ranges, {artifactKind: 'compact-page'});
            try {
                expect(changed.manifest.ranges[0]!.status).toBe('pending');
            } finally {
                await changed.cleanup?.();
                await first.cleanup?.();
            }
        } finally {
            vi.unstubAllEnvs();
            vi.unstubAllGlobals();
        }
    });

    it('rejects same-size tampering of a verified range artifact', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-manifest-tamper-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const ranges = [
            {
                startPage: 1,
                endPage: 1,
            },
        ];
        const first = await openDjvuArtifactJob(sourcePath, ranges, {});
        writeFileSync(first.manifest.ranges[0]!.outputPath, 'AAAA');
        await first.updateRange(0, {status: 'verified'});
        await first.close();
        writeFileSync(first.manifest.ranges[0]!.outputPath, 'BBBB');

        const resumed = await openDjvuArtifactJob(sourcePath, ranges, {});

        expect(resumed.manifest.ranges[0]).toMatchObject({status: 'pending'});
        await resumed.cleanup?.();
    });

    it('serializes concurrent jobs with the same source fingerprint', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-manifest-lock-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const ranges = [
            {
                startPage: 1,
                endPage: 1,
            },
        ];
        const first = await openDjvuArtifactJob(sourcePath, ranges, {});
        let secondOpened = false;
        const secondPromise = openDjvuArtifactJob(sourcePath, ranges, {}).then((job) => {
            secondOpened = true;
            return job;
        });
        await new Promise((resolve) => setTimeout(resolve, 20));
        expect(secondOpened).toBe(false);

        await first.close();
        const second = await secondPromise;
        expect(secondOpened).toBe(true);
        await second.cleanup?.();
    });

    it('rejects a manifest that redirects a range artifact outside its job directory', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-manifest-path-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const ranges = [
            {
                startPage: 1,
                endPage: 1,
            },
        ];
        const first = await openDjvuArtifactJob(sourcePath, ranges, {});
        await first.close();
        const manifest = JSON.parse(readFileSync(first.manifestPath, 'utf8')) as {ranges: Array<{outputPath: string}>};
        manifest.ranges[0]!.outputPath = join(directory, 'unowned.pdf');
        writeFileSync(first.manifestPath, JSON.stringify(manifest));

        const reopened = await openDjvuArtifactJob(sourcePath, ranges, {});

        expect(reopened.manifest.ranges[0]!.outputPath).not.toBe(join(directory, 'unowned.pdf'));
        expect(reopened.manifest.ranges[0]!.status).toBe('pending');
        await reopened.cleanup?.();
    });

    it('removes a completed artifact job on explicit cleanup', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-manifest-cleanup-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const job = await openDjvuArtifactJob(
            sourcePath,
            [
                {
                    startPage: 1,
                    endPage: 1,
                },
            ],
            {},
        );

        await job.cleanup?.();

        expect(() => writeFileSync(job.manifestPath, 'gone', {flag: 'r+'})).toThrow();
    });

    it('serializes concurrent verification so ranges cannot race past the aggregate ceiling', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-manifest-budget-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const job = await openDjvuArtifactJob(
            sourcePath,
            [
                {
                    startPage: 1,
                    endPage: 1,
                },
                {
                    startPage: 2,
                    endPage: 2,
                },
            ],
            {maxTotalBytesForTests: 7},
        );
        for (const range of job.manifest.ranges) {
            writeFileSync(range.outputPath, 'four');
        }

        const results = await Promise.allSettled([job.updateRange(0, {status: 'verified'}), job.updateRange(1, {status: 'verified'})]);

        expect(results.map((result) => result.status).sort()).toEqual(['fulfilled', 'rejected']);
        expect(job.manifest.ranges.map((range) => range.status).sort()).toEqual(['failed', 'verified']);
        expect(job.manifest.ranges.filter((range) => range.status === 'verified')).toEqual([
            expect.objectContaining({
                accountedSize: 4,
                sha256: createHash('sha256').update('four').digest('hex'),
            }),
        ]);
        await job.cleanup?.();
    });

    it('charges additional compact artifacts to the same verified aggregate budget', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-manifest-compact-budget-test-'));
        directories.push(directory);
        const sourcePath = join(directory, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const job = await openDjvuArtifactJob(
            sourcePath,
            [
                {
                    startPage: 1,
                    endPage: 1,
                },
            ],
            {
                artifactKind: 'compact-page',
                outputExtension: '.json',
                maxTotalBytesForTests: 7,
            },
        );
        const checkpointPath = job.manifest.ranges[0]!.outputPath;
        const layerPath = join(job.directory, 'layer.pbm');
        writeFileSync(checkpointPath, 'four');
        writeFileSync(layerPath, 'more');

        await expect(
            job.updateRange(
                0,
                {status: 'verified'},
                {
                    additionalArtifacts: [
                        {
                            path: layerPath,
                            size: 4,
                            sha256: createHash('sha256').update('more').digest('hex'),
                        },
                    ],
                },
            ),
        ).rejects.toThrow('DjVu disk quota exceeded');

        expect(job.manifest.ranges[0]).toMatchObject({status: 'failed'});
        expect(() => readFileSync(checkpointPath)).toThrow();
        expect(() => readFileSync(layerPath)).toThrow();
        await job.cleanup?.();
    });

    it('aborts a live quota monitor when output growth crosses its byte ceiling', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-live-budget-test-'));
        directories.push(directory);
        const outputPath = join(directory, 'output.pdf');
        writeFileSync(outputPath, 'small');
        const monitor = await createDjvuDiskQuotaMonitor({
            paths: [outputPath],
            fileSystemPath: directory,
            maxTotalBytes: 5,
            freeSpaceReserveBytes: 0,
            intervalMs: 5,
        });
        writeFileSync(outputPath, 'too-large');

        await vi.waitFor(() => {
            expect(monitor.signal.aborted).toBe(true);
        });
        await expect(monitor.checkNow()).rejects.toThrow('DjVu disk quota exceeded');
        await monitor.stop();
    });

    it('rechecks the free-space reserve during growth and fails closed on simulated ENOSPC', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-live-space-test-'));
        directories.push(directory);
        const outputPath = join(directory, 'output.pdf');
        writeFileSync(outputPath, 'small');
        let availableBytes = 1_000;
        const monitor = await createDjvuDiskQuotaMonitor({
            paths: [outputPath],
            fileSystemPath: directory,
            maxTotalBytes: 1_000,
            freeSpaceReserveBytes: 500,
            intervalMs: 60_000,
            readAvailableBytesForTests: async () => availableBytes,
        });
        availableBytes = 500;

        await expect(monitor.checkNow()).rejects.toThrow('must remain free');
        expect(monitor.signal.aborted).toBe(true);
        await monitor.stop();
    });

    it('uses available space minus the reserve when no fixed artifact ceiling is supplied', async () => {
        const directory = mkdtempSync(join(tmpdir(), 'evb-djvu-available-space-test-'));
        directories.push(directory);
        const outputPath = join(directory, 'output.pdf');
        writeFileSync(outputPath, 'small');
        let availableBytes = 505;
        const monitor = await createDjvuDiskQuotaMonitor({
            paths: [outputPath],
            fileSystemPath: directory,
            freeSpaceReserveBytes: 500,
            intervalMs: 60_000,
            readAvailableBytesForTests: async () => availableBytes,
        });
        availableBytes = 504;

        await expect(monitor.checkNow()).rejects.toThrow('DjVu disk quota exceeded');
        expect(monitor.signal.aborted).toBe(true);
        await monitor.stop();
    });
});

describe('DjVu pruning concurrent claims', () => {
    it.each([
        {
            reason: 'stale age',
            claim: 'open job',
        },
        {
            reason: 'retention limit',
            claim: 'open job',
        },
        {
            reason: 'stale age',
            claim: 'closed consumer',
        },
        {
            reason: 'retention limit',
            claim: 'closed consumer',
        },
        {
            reason: 'stale age',
            claim: 'refreshed manifest',
        },
        {
            reason: 'retention limit',
            claim: 'refreshed manifest',
        },
    ])('preserves a $claim admitted during $reason enumeration', async ({reason, claim}) => {
        const root = mkdtempSync(join(tmpdir(), 'evb-djvu-prune-'));
        pruneState.root = root;
        pruneState.captured = Promise.withResolvers<undefined>();
        pruneState.resume = Promise.withResolvers<undefined>();
        const sourcePath = join(root, 'source.djvu');
        writeFileSync(sourcePath, 'djvu-source');
        const ranges = [
            {
                startPage: 1,
                endPage: 1,
            },
        ];
        const original = await openDjvuArtifactJob(sourcePath, ranges, {});
        await original.close();
        const old = new Date(Date.now() - (reason === 'stale age' ? 8 * 86400_000 : 10_000));
        utimesSync(original.manifestPath, old, old);
        if (reason === 'retention limit') {
            for (let index = 0; index < 32; index += 1) {
                const idle = join(root, 'djvu-artifact-jobs', `idle-${String(index)}`);
                mkdirSync(idle);
                writeFileSync(join(idle, 'manifest.json'), '{}');
            }
        }
        pruneState.manifest = original.manifestPath;
        pruneState.intercept = true;
        const pruning = pruneStaleDjvuArtifactJobs();
        await pruneState.captured.promise;
        const consumer = claim === 'closed consumer';
        const admitted = await openDjvuArtifactJob(sourcePath, ranges, {consumer});
        try {
            if (claim !== 'open job') {
                await admitted.close();
            }
            pruneState.resume.resolve(undefined);
            // This must settle while an open job still holds its lock.
            await pruning;
            expect(existsSync(admitted.manifestPath)).toBe(true);
            expect(readFileSync(admitted.manifestPath, 'utf8')).toContain(admitted.manifest.fingerprint);
        } finally {
            pruneState.resume.resolve(undefined);
            await admitted.close();
            if (consumer) {
                await releaseDjvuArtifactConsumer(admitted.directory, {remove: true});
            }
            pruneState.root = '';
            pruneState.intercept = false;
            rmSync(root, {
                recursive: true,
                force: true,
            });
        }
    });
});
