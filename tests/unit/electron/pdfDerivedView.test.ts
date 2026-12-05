import {runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {createHash} from 'node:crypto';
import {existsSync} from 'node:fs';
import {copyFile, link, lstat, mkdir, mkdtemp, readFile, rename, rm, symlink, truncate, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {PDFDocument, PDFName, PDFNumber, rgb} from 'pdf-lib';
import {afterEach, describe, expect, it} from 'vitest';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {
    createPdfDerivedView,
    estimatePdfDecryptDerivedViewMemoryBytes,
    estimatePdfDerivedViewDiskBytes,
    PdfDerivedViewError,
} from '@electron/pdf/pdfDerivedView';
import {readPdfNativePageGeometry} from '@electron/pdf/pdfPageSizes';
import {JobBroker} from '@electron/resources/jobBroker';
import {readFileIdentity} from '@electron/utils/fileIdentity';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const FIXTURES_DIR = join(REPO_ROOT, 'tests', 'fixtures', 'pdf-raster');
const CROP_FIXTURE_PATH = join(FIXTURES_DIR, 'crop.pdf');
const SIGNED_CROP_FIXTURE_PATH = join(FIXTURES_DIR, 'signed-crop.pdf');
const ENCRYPTED_FIXTURE_PATH = join(FIXTURES_DIR, 'encrypted.pdf');
const EXPECTED_CROP_SHA256 = 'e80d9d934c7082339ae75c80dfa45b9c3d64f7f8ef2430dad4c0bfc1e9446f7c';
const MIB = 1024 * 1024;

const tempDirs: string[] = [];

async function makeTempDir() {
    const dir = await mkdtemp(join(tmpdir(), 'pdf-derived-view-unit-'));
    tempDirs.push(dir);
    return dir;
}

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function createTestBroker(memoryBytes = 1024 * MIB) {
    return new JobBroker({
        cpuTokens: 2,
        estimatedResidentBytes: memoryBytes,
        nativeProcesses: 2,
        ioWeight: 8,
    });
}

afterEach(async () => {
    shutdownPdfPageOpsWorkers();
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop()!;
        await rm(dir, {recursive: true, force: true});
    }
});

describe('pdfDerivedView (remove-crop and decrypt-empty-password)', () => {
    it('computes exact D20 disk and D23 memory charges', () => {
        expect(estimatePdfDerivedViewDiskBytes(505)).toBe(505 + 16 * MIB);
        expect(estimatePdfDecryptDerivedViewMemoryBytes(128 * MIB)).toBe(5 * 128 * MIB + 64 * MIB);
    });

    it('creates a private mode-0700 remove-crop view for crop.pdf, preserves signed/original bytes, and verifies multi-page unselected views', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot, {recursive: true});
        const broker = createTestBroker();

        const originalCropBytes = await readFile(CROP_FIXTURE_PATH);
        expect(sha256(originalCropBytes)).toBe(EXPECTED_CROP_SHA256);

        const view = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: CROP_FIXTURE_PATH,
            pages: [1],
            scratchRoot,
            broker,
        });
        try {
            if (process.platform !== 'win32') {
                const dirStat = await lstat(view.stageDir);
                expect(dirStat.mode & 0o777).toBe(0o700);
            }
            expect(view.path).not.toBe(CROP_FIXTURE_PATH);
            expect(existsSync(view.path)).toBe(true);
            await view.assertCurrent();

            // Original bytes unchanged.
            expect(sha256(await readFile(CROP_FIXTURE_PATH))).toBe(EXPECTED_CROP_SHA256);

            // Staged geometry exposes MediaBox 96x80.
            const stagedGeometry = await readPdfNativePageGeometry(view.path, {
                pdfPageOpsBinary: resolveNativePageOpsPath()!,
                tempDir: root,
            });
            expect(stagedGeometry).toHaveLength(1);
            expect(stagedGeometry[0]).toMatchObject({
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 96,
                heightPoints: 80,
                rotation: 0,
                userUnit: 1,
            });
        } finally {
            const disposed = await view.dispose();
            expect(disposed).toEqual({removed: true, terminationProven: true});
            expect(existsSync(view.stageDir)).toBe(false);
        }
        const {used, parked} = broker.getSnapshot();
        expect(used).toEqual({cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes});

        // Signed PDF input remains byte-identical after remove-crop derived view.
        const signedBytesBefore = await readFile(SIGNED_CROP_FIXTURE_PATH);
        const signedView = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: SIGNED_CROP_FIXTURE_PATH,
            pages: [1],
            scratchRoot,
            broker,
        });
        try {
            expect(Buffer.compare(await readFile(SIGNED_CROP_FIXTURE_PATH), signedBytesBefore)).toBe(0);
        } finally {
            await signedView.dispose();
        }
        expect(Buffer.compare(await readFile(SIGNED_CROP_FIXTURE_PATH), signedBytesBefore)).toBe(0);

        // Multi-page PDF with inherited CropBox + rotation + UserUnit: selected page 1 expands to MediaBox, unselected page 2 keeps crop!
        const multiPath = join(root, 'multi-inherited-crop.pdf');
        const pdf = await PDFDocument.create();
        pdf.catalog.Pages().set(PDFName.of('CropBox'), pdf.context.obj([16, 10, 80, 70]));
        const p1 = pdf.addPage([96, 80]);
        p1.node.set(PDFName.of('Rotate'), PDFNumber.of(90));
        p1.node.set(PDFName.of('UserUnit'), PDFNumber.of(2));
        p1.drawRectangle({x: 0, y: 0, width: 96, height: 80, color: rgb(0.9, 0.1, 0.1)});
        const p2 = pdf.addPage([96, 80]);
        p2.node.set(PDFName.of('Rotate'), PDFNumber.of(180));
        p2.node.set(PDFName.of('UserUnit'), PDFNumber.of(1.5));
        p2.drawRectangle({x: 0, y: 0, width: 96, height: 80, color: rgb(0.1, 0.1, 0.9)});
        await writeFile(multiPath, await pdf.save({useObjectStreams: false}));

        const multiView = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: multiPath,
            pages: [1],
            scratchRoot,
            broker,
        });
        try {
            const stagedPages = await readPdfNativePageGeometry(multiView.path, {
                pdfPageOpsBinary: resolveNativePageOpsPath()!,
                tempDir: root,
            });
            expect(stagedPages).toHaveLength(2);
            expect(stagedPages[0]).toMatchObject({
                pageNumber: 1,
                xPoints: 0,
                yPoints: 0,
                widthPoints: 96,
                heightPoints: 80,
                rotation: 90,
                userUnit: 2,
            });
            expect(stagedPages[1]).toMatchObject({
                pageNumber: 2,
                xPoints: 16,
                yPoints: 10,
                widthPoints: 64,
                heightPoints: 60,
                rotation: 180,
                userUnit: 1.5,
            });
        } finally {
            await multiView.dispose();
        }
    });

    it('detects SOURCE_REPLACED on original or stage drift, rejects aliases/symlinks/reused outputs, and enforces STAGING_DISK_BUDGET', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot, {recursive: true});
        const broker = createTestBroker();

        const mutableSource = join(root, 'mutable-crop.pdf');
        const replacementSource = join(root, 'replacement-crop.pdf');
        await copyFile(CROP_FIXTURE_PATH, mutableSource);
        await copyFile(CROP_FIXTURE_PATH, replacementSource);

        // 1. Disk admission failure -> STAGING_DISK_BUDGET before creating a stage.
        await expect(
            createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: mutableSource,
                pages: [1],
                scratchRoot,
                broker,
                readFreeSpaceBytes: async () => 10 * MIB,
            }),
        ).rejects.toMatchObject({code: 'STAGING_DISK_BUDGET'});

        // 2. Always stages inside private mode-0700 dir and rejects symlink, hard-link, and non-regular output aliases!
        const aliasCases: Array<{name: string; createAlias: (targetPath: string) => Promise<void>}> = [
            {
                name: 'symlink-to-source',
                createAlias: (targetPath) => symlink(mutableSource, targetPath),
            },
            {
                name: 'hardlink-to-source',
                createAlias: (targetPath) => link(mutableSource, targetPath),
            },
            {
                name: 'non-regular-dir',
                createAlias: async (targetPath) => {
                    await mkdir(targetPath);
                },
            },
        ];
        for (const aliasCase of aliasCases) {
            let observedStageDir = '';
            await expect(
                createPdfDerivedView({
                    kind: 'remove-crop',
                    sourcePath: mutableSource,
                    pages: [1],
                    scratchRoot,
                    broker,
                    runPageOps: async (wasmPath, request, opts) => {
                        if (request.kind === 'removeCrop' && 'outputPath' in request) {
                            const outPath = request.outputPath;
                            observedStageDir = join(outPath, '..');
                            expect(observedStageDir.startsWith(scratchRoot)).toBe(true);
                            await aliasCase.createAlias(outPath);
                            opts?.onTerminationProof?.(Promise.resolve(true));
                            return {written: true} as never;
                        }
                        return runDesktopPageOpsWasm(wasmPath, request, opts);
                    },
                }),
                aliasCase.name,
            ).rejects.toMatchObject({code: 'OUTPUT_ALIAS_REJECTED'});
            expect(observedStageDir).toBeTruthy();
            expect(existsSync(observedStageDir)).toBe(false);
        }

        // 3. Source replacement after view creation triggers SOURCE_REPLACED on assertCurrent().
        const view = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: mutableSource,
            sourceWitness: (await readFileIdentity(mutableSource))!,
            pages: [1],
            scratchRoot,
            broker,
        });
        try {
            await rename(replacementSource, mutableSource);
            await expect(view.assertCurrent()).rejects.toMatchObject({code: 'SOURCE_REPLACED'});
        } finally {
            await view.dispose();
        }
    });

    it('enforces K1 on cancel mid-write and dispose: deletes after proven exit, retains stage and lease when proof fails', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot, {recursive: true});

        // Case A: Cancel mid-write with PROVEN worker termination -> stage deleted, working broker charge released.
        {
            const broker = createTestBroker();
            const controller = new AbortController();
            let observedStageDir = '';
            const promise = createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: CROP_FIXTURE_PATH,
                pages: [1],
                scratchRoot,
                broker,
                signal: controller.signal,
                runPageOps: async (wasmPath, request, opts) => {
                    if (request.kind === 'removeCrop' && 'outputPath' in request) {
                        observedStageDir = join(request.outputPath, '..');
                        opts?.onTerminationProof?.(Promise.resolve(true));
                        controller.abort(new DOMException('Cancel mid-write proven', 'AbortError'));
                        throw new DOMException('Cancel mid-write proven', 'AbortError');
                    }
                    return runDesktopPageOpsWasm(wasmPath, request, opts);
                },
            });
            await expect(promise).rejects.toMatchObject({name: 'AbortError'});
            expect(observedStageDir).toBeTruthy();
            expect(existsSync(observedStageDir)).toBe(false);
            const {used, parked} = broker.getSnapshot();
            expect(used).toEqual({cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes});
        }

        // Case B: Cancel mid-write with UNPROVEN worker termination -> stage retained, broker lease retained, marked TERMINATION_UNPROVEN!
        {
            const broker = createTestBroker();
            const controller = new AbortController();
            let observedStageDir = '';
            let caught: unknown;
            try {
                await createPdfDerivedView({
                    kind: 'remove-crop',
                    sourcePath: CROP_FIXTURE_PATH,
                    pages: [1],
                    scratchRoot,
                    broker,
                    signal: controller.signal,
                    runPageOps: async (wasmPath, request, opts) => {
                        if (request.kind === 'removeCrop' && 'outputPath' in request) {
                            observedStageDir = join(request.outputPath, '..');
                            opts?.onTerminationProof?.(Promise.resolve(false));
                            controller.abort(new DOMException('Cancel mid-write unproven', 'AbortError'));
                            throw new DOMException('Cancel mid-write unproven', 'AbortError');
                        }
                        return runDesktopPageOpsWasm(wasmPath, request, opts);
                    },
                });
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(PdfDerivedViewError);
            expect((caught as PdfDerivedViewError).code).toBe('TERMINATION_UNPROVEN');
            expect(getUnprovenNativeTerminationDetail(caught)).toBeTruthy();
            expect(observedStageDir).toBeTruthy();
            expect(existsSync(observedStageDir)).toBe(true);
            expect(broker.getSnapshot().active).toBe(1);
        }

        // Case C: dispose() keeps stage and throws marked TERMINATION_UNPROVEN when tracked renderer exit proof fails!
        {
            const broker = createTestBroker();
            const view = await createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: CROP_FIXTURE_PATH,
                pages: [1],
                scratchRoot,
                broker,
            });
            view.trackConsumerTerminationProof(Promise.resolve(false));
            let caught: unknown;
            try {
                await view.dispose();
            } catch (error) {
                caught = error;
            }
            expect(caught).toBeInstanceOf(PdfDerivedViewError);
            expect((caught as PdfDerivedViewError).code).toBe('TERMINATION_UNPROVEN');
            expect(getUnprovenNativeTerminationDetail(caught)).toBeTruthy();
            expect(existsSync(view.stageDir)).toBe(true);
        }

        // Case D (S1): dispose() closes consumer registration synchronously before awaiting consumer A's exit proof!
        {
            const broker = createTestBroker();
            const view = await createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: CROP_FIXTURE_PATH,
                pages: [1],
                scratchRoot,
                broker,
            });
            const consumerAProof = Promise.withResolvers<boolean>();
            view.trackConsumerTerminationProof(consumerAProof.promise);

            const disposePromise = view.dispose();
            // While dispose() awaits consumer A, stage remains intact and a late consumer B is rejected synchronously.
            expect(existsSync(view.stageDir)).toBe(true);
            expect(() => view.trackConsumerTerminationProof(Promise.resolve(true))).toThrowError(PdfDerivedViewError);
            try {
                view.trackConsumerTerminationProof(Promise.resolve(true));
            } catch (error) {
                expect(error).toBeInstanceOf(PdfDerivedViewError);
                expect((error as PdfDerivedViewError).code).toBe('DISPOSED');
            }
            expect(existsSync(view.stageDir)).toBe(true);

            consumerAProof.resolve(true);
            const result = await disposePromise;
            expect(result).toEqual({removed: true, terminationProven: true});
            expect(existsSync(view.stageDir)).toBe(false);
        }
    });

    it('decrypts the AES-256 R6 empty-password fixture for I1 raster inspection', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        const pageOpsBinary = resolveNativePageOpsPath()!;

        const broker = createTestBroker();
        const view = await createPdfDerivedView({
            kind: 'decrypt-empty-password',
            sourcePath: ENCRYPTED_FIXTURE_PATH,
            scratchRoot,
            broker,
        });
        try {
            expect(view.wasEncrypted).toBe(true);
            expect(view.encryptionRevision).toBe(6);
            expect(view.path).not.toBe(ENCRYPTED_FIXTURE_PATH);

            // Direct I1 on the encrypted input fails with typed `encrypted`.
            await expect(
                runNativeToolCommand(pageOpsBinary, ['inspect-scan-cleanup-pdf', '--input', ENCRYPTED_FIXTURE_PATH, '--pages', '1'], {
                    commandLabel: 'evb-pdf-page-ops(inspect-scan-cleanup-pdf)',
                }),
            ).rejects.toMatchObject({code: 'encrypted'});

            // Run I1 inspect-scan-cleanup-pdf on the decrypted derived view!
            const inspectResult = await runNativeToolCommand(
                pageOpsBinary,
                ['inspect-scan-cleanup-pdf', '--input', view.path, '--pages', '1'],
                {commandLabel: 'evb-pdf-page-ops(inspect-scan-cleanup-pdf)'},
            );
            const parsed = JSON.parse(inspectResult.stdout) as {
                pageCount?: number;
                pages?: Array<{pageNumber?: number; rasterInventoryIncompleteReason?: string}>;
            };
            expect(parsed.pageCount).toBe(1);
            expect(parsed.pages).toHaveLength(1);
            expect(parsed.pages?.[0]?.pageNumber).toBe(1);
            // P2-04 implemented ExtGState SMask group traversal, so I1 now completes the raster inventory cleanly.
            expect(parsed.pages?.[0]?.rasterInventoryIncompleteReason).toBeUndefined();
        } finally {
            await view.dispose();
        }
        expect(existsSync(view.stageDir)).toBe(false);
        const {used, parked} = broker.getSnapshot();
        expect(used).toEqual({cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes});
    });

    it('rejects an AES-256 R6 PDF that requires a non-empty password', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');

        const protectedPath = join(root, 'password-protected.pdf');
        await runDesktopQpdfWasm({
            command: 'fixture-encrypt',
            userPassword: 'secret-user',
            ownerPassword: 'secret-owner',
            revision: 6,
            inputPath: CROP_FIXTURE_PATH,
            outputPath: protectedPath,
        });
        const broker = createTestBroker();
        await expect(
            createPdfDerivedView({
                kind: 'decrypt-empty-password',
                sourcePath: protectedPath,
                scratchRoot,
                broker,
            }),
        ).rejects.toMatchObject({code: 'needs-password'});
        const {used, parked} = broker.getSnapshot();
        expect(used).toEqual({cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes});
    });

    it('rejects a 536,871,129-byte encrypted PDF as too-large', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');

        const sparsePath = join(root, 'sparse-536mb-encrypted.pdf');
        await copyFile(ENCRYPTED_FIXTURE_PATH, sparsePath);
        await truncate(sparsePath, 536_871_129);
        const broker = createTestBroker();
        await expect(
            createPdfDerivedView({
                kind: 'decrypt-empty-password',
                sourcePath: sparsePath,
                scratchRoot,
                broker,
            }),
        ).rejects.toMatchObject({code: 'too-large'});
        expect(broker.getSnapshot().active).toBe(0);
    });

    it('rejects a 127 MiB decrypt under an enclosing 128 MiB broker lease before running page-ops', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');

        const sparse127Path = join(root, 'sparse-127mib-encrypted.pdf');
        await copyFile(ENCRYPTED_FIXTURE_PATH, sparse127Path);
        await truncate(sparse127Path, 127 * MIB);
        const broker = createTestBroker(512 * MIB);
        let pageOpsCalls = 0;
        await broker.run(
            {
                ownerId: 'test:tight-enclosing-decrypt',
                kind: 'test-parent',
                priority: 'user',
                resources: {
                    cpuTokens: 1,
                    estimatedResidentBytes: 128 * MIB,
                    nativeProcesses: 1,
                    ioWeight: 2,
                },
            },
            async (brokerRun) => {
                await expect(
                    createPdfDerivedView({
                        kind: 'decrypt-empty-password',
                        sourcePath: sparse127Path,
                        scratchRoot,
                        brokerRun,
                        runPageOps: async (wasmPath, request, opts) => {
                            pageOpsCalls += 1;
                            return runDesktopPageOpsWasm(wasmPath, request, opts);
                        },
                    }),
                ).rejects.toMatchObject({code: 'MEMORY_BUDGET_EXCEEDED'});
            },
        );
        expect(pageOpsCalls).toBe(0);
        expect(broker.getSnapshot().active).toBe(0);
    });
});
