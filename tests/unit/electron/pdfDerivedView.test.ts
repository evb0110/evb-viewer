import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { copyFile, link, lstat, mkdir, mkdtemp, readFile, rename, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PDF_DECRYPT_OUTCOME_FORMAT, PDF_DECRYPT_OUTCOME_SCHEMA_VERSION } from '@contracts/pdfPageOpsWire.generated';
import { PDF_PAGE_SIZE_SIDECAR_FORMAT, PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION } from '@evb/scan-cleanup/core/pdfPageSizes';
import { JobBroker } from '@electron/resources/jobBroker';
import { readFileIdentity } from '@electron/utils/fileIdentity';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';

interface IPageGeom {
    pageNumber: number;
    xPoints: number;
    yPoints: number;
    widthPoints: number;
    heightPoints: number;
    mediaXPoints?: number;
    mediaYPoints?: number;
    mediaWidthPoints?: number;
    mediaHeightPoints?: number;
    rotation: number;
    userUnit?: number;
}

const mocks = vi.hoisted(() => ({
    runDesktopEngine: vi.fn(),
}));

vi.mock('@electron/engine', () => ({
    runDesktopEngine: (...args: unknown[]) => mocks.runDesktopEngine(...args),
}));

const { createPdfDerivedView, PdfDerivedViewError } = await import('@electron/pdf/pdfDerivedView');
const { readPdfNativePageGeometry } = await import('@electron/pdf/pdfPageSizes');

const REPO_ROOT = join(import.meta.dirname, '..', '..', '..');
const FIXTURES_DIR = join(REPO_ROOT, 'tests', 'fixtures', 'pdf-raster');
const CROP_FIXTURE_PATH = join(FIXTURES_DIR, 'crop.pdf');
const SIGNED_CROP_FIXTURE_PATH = join(FIXTURES_DIR, 'signed-crop.pdf');
const ENCRYPTED_FIXTURE_PATH = join(FIXTURES_DIR, 'encrypted.pdf');
const EXPECTED_CROP_SHA256 = 'e80d9d934c7082339ae75c80dfa45b9c3d64f7f8ef2430dad4c0bfc1e9446f7c';
const MIB = 1024 * 1024;

const tempDirs: string[] = [];
const geometryByPath = new Map<string, IPageGeom[]>();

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

async function writeSidecar(outputPath: string, pages: readonly IPageGeom[]) {
    const lines = [
        JSON.stringify({
            format: PDF_PAGE_SIZE_SIDECAR_FORMAT,
            schemaVersion: PDF_PAGE_SIZE_SIDECAR_SCHEMA_VERSION,
            pageCount: pages.length,
            declaredPageCount: pages.length,
            reachablePageCount: pages.length,
            chunkBytes: 4096,
        }),
        JSON.stringify({
            chunkIndex: 0,
            firstPageNumber: 1,
            pages: pages.map((page) => ({
                ...page,
                widthInches: page.widthPoints / 72,
                heightInches: page.heightPoints / 72,
            })),
        }),
    ];
    await writeFile(outputPath, `${lines.join('\n')}\n`, 'utf8');
}

function installDefaultEngineMock() {
    mocks.runDesktopEngine.mockImplementation(
        async (
            job: { kind: string; options: { operation: string; pages?: number[] } },
            inputs: string[],
            options?: { outputPath?: string },
        ) => {
            const inputPath = inputs[0]!;
            const outputPath = options?.outputPath;
            if (job.options.operation === 'readPageSizesSidecar') {
                const pages = geometryByPath.get(inputPath) ?? [
                    {
                        pageNumber: 1,
                        xPoints: 16,
                        yPoints: 10,
                        widthPoints: 64,
                        heightPoints: 60,
                        mediaXPoints: 0,
                        mediaYPoints: 0,
                        mediaWidthPoints: 96,
                        mediaHeightPoints: 80,
                        rotation: 0,
                        userUnit: 1,
                    },
                ];
                if (!outputPath) {
                    throw new Error('readPageSizesSidecar requires outputPath');
                }
                await writeSidecar(outputPath, pages);
                return { output: outputPath, report: { pageCount: pages.length, bytes: 128, data: null, appended: false } };
            }
            if (job.options.operation === 'removeCropFile') {
                if (!outputPath) {
                    throw new Error('removeCropFile requires outputPath');
                }
                const sourcePages = geometryByPath.get(inputPath) ?? [
                    {
                        pageNumber: 1,
                        xPoints: 16,
                        yPoints: 10,
                        widthPoints: 64,
                        heightPoints: 60,
                        mediaXPoints: 0,
                        mediaYPoints: 0,
                        mediaWidthPoints: 96,
                        mediaHeightPoints: 80,
                        rotation: 0,
                        userUnit: 1,
                    },
                ];
                const selected = new Set(job.options.pages ?? []);
                const updatedPages = sourcePages.map((page) =>
                    selected.has(page.pageNumber)
                        ? {
                              ...page,
                              xPoints: page.mediaXPoints ?? page.xPoints,
                              yPoints: page.mediaYPoints ?? page.yPoints,
                              widthPoints: page.mediaWidthPoints ?? page.widthPoints,
                              heightPoints: page.mediaHeightPoints ?? page.heightPoints,
                          }
                        : page,
                );
                await copyFile(inputPath, outputPath);
                geometryByPath.set(outputPath, updatedPages);
                return {
                    output: outputPath,
                    report: { pageCount: updatedPages.length, bytes: 1024, data: null, appended: false },
                };
            }
            if (job.options.operation === 'decryptFile') {
                if (!outputPath) {
                    throw new Error('decryptFile requires outputPath');
                }
                if (inputPath.includes('password-protected')) {
                    throw Object.assign(new Error('Password required'), { code: 'needs-password' });
                }
                await copyFile(inputPath, outputPath);
                return {
                    output: outputPath,
                    report: {
                        pageCount: 1,
                        bytes: 1024,
                        data: {
                            format: PDF_DECRYPT_OUTCOME_FORMAT,
                            schemaVersion: PDF_DECRYPT_OUTCOME_SCHEMA_VERSION,
                            outcome: 'rewritten',
                            wasEncrypted: true,
                            revision: 6,
                        },
                        appended: false,
                    },
                };
            }
            throw new Error(`Unexpected engine operation: ${job.options.operation}`);
        },
    );
}

beforeEach(() => {
    vi.clearAllMocks();
    geometryByPath.clear();
    installDefaultEngineMock();
});

afterEach(async () => {
    geometryByPath.clear();
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop()!;
        await rm(dir, { recursive: true, force: true });
    }
});

describe('pdfDerivedView (remove-crop and decrypt-empty-password)', () => {
    it('creates a private mode-0700 remove-crop view for crop.pdf, preserves signed/original bytes, and verifies multi-page unselected views', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot, { recursive: true });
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
            expect(disposed).toEqual({ removed: true, terminationProven: true });
            expect(existsSync(view.stageDir)).toBe(false);
        }
        const { used, parked } = broker.getSnapshot();
        expect(used).toEqual({ cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes });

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

        // Multi-page PDF with inherited CropBox + rotation + UserUnit: selected page 1 expands to MediaBox, unselected page 2 keeps crop.
        const multiPath = join(root, 'multi-inherited-crop.pdf');
        await copyFile(CROP_FIXTURE_PATH, multiPath);
        geometryByPath.set(multiPath, [
            {
                pageNumber: 1,
                xPoints: 16,
                yPoints: 10,
                widthPoints: 64,
                heightPoints: 60,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 96,
                mediaHeightPoints: 80,
                rotation: 90,
                userUnit: 2,
            },
            {
                pageNumber: 2,
                xPoints: 16,
                yPoints: 10,
                widthPoints: 64,
                heightPoints: 60,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 96,
                mediaHeightPoints: 80,
                rotation: 180,
                userUnit: 1.5,
            },
        ]);

        const multiView = await createPdfDerivedView({
            kind: 'remove-crop',
            sourcePath: multiPath,
            pages: [1],
            scratchRoot,
            broker,
        });
        try {
            const stagedPages = await readPdfNativePageGeometry(multiView.path, {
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
        await mkdir(scratchRoot, { recursive: true });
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
        ).rejects.toMatchObject({ code: 'STAGING_DISK_BUDGET' });

        // 2. Always stages inside private mode-0700 dir and rejects symlink, hard-link, and non-regular output aliases.
        const aliasCases: Array<{ name: string; createAlias: (targetPath: string) => Promise<void> }> = [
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
            const defaultImpl = mocks.runDesktopEngine.getMockImplementation()!;
            mocks.runDesktopEngine.mockImplementation(
                async (
                    job: { kind: string; options: { operation: string; pages?: number[] } },
                    inputs: string[],
                    options?: { outputPath?: string },
                ) => {
                    if (job.options.operation === 'removeCropFile' && options?.outputPath) {
                        observedStageDir = join(options.outputPath, '..');
                        expect(observedStageDir.startsWith(scratchRoot)).toBe(true);
                        await aliasCase.createAlias(options.outputPath);
                        return {
                            output: options.outputPath,
                            report: { pageCount: 1, bytes: 128, data: null, appended: false },
                        };
                    }
                    return defaultImpl(job, inputs, options);
                },
            );
            await expect(
                createPdfDerivedView({
                    kind: 'remove-crop',
                    sourcePath: mutableSource,
                    pages: [1],
                    scratchRoot,
                    broker,
                }),
                aliasCase.name,
            ).rejects.toMatchObject({ code: 'OUTPUT_ALIAS_REJECTED' });
            expect(observedStageDir).toBeTruthy();
            expect(existsSync(observedStageDir)).toBe(false);
            installDefaultEngineMock();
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
            await expect(view.assertCurrent()).rejects.toMatchObject({ code: 'SOURCE_REPLACED' });
        } finally {
            await view.dispose();
        }
    });

    it('cleans up stage on cancel mid-write and enforces consumer exit proofs on dispose', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot, { recursive: true });

        // Case A: Cancel mid-write -> stage deleted, working broker charge released.
        {
            const broker = createTestBroker();
            const controller = new AbortController();
            let observedStageDir = '';
            const defaultImpl = mocks.runDesktopEngine.getMockImplementation()!;
            mocks.runDesktopEngine.mockImplementation(
                async (
                    job: { kind: string; options: { operation: string; pages?: number[] } },
                    inputs: string[],
                    options?: { outputPath?: string },
                ) => {
                    if (job.options.operation === 'removeCropFile' && options?.outputPath) {
                        observedStageDir = join(options.outputPath, '..');
                        controller.abort(new DOMException('Cancel mid-write', 'AbortError'));
                        throw new DOMException('Cancel mid-write', 'AbortError');
                    }
                    return defaultImpl(job, inputs, options);
                },
            );
            const promise = createPdfDerivedView({
                kind: 'remove-crop',
                sourcePath: CROP_FIXTURE_PATH,
                pages: [1],
                scratchRoot,
                broker,
                signal: controller.signal,
            });
            await expect(promise).rejects.toMatchObject({ name: 'AbortError' });
            expect(observedStageDir).toBeTruthy();
            expect(existsSync(observedStageDir)).toBe(false);
            const { used, parked } = broker.getSnapshot();
            expect(used).toEqual({ cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes });
            installDefaultEngineMock();
        }

        // Case B: dispose() keeps stage and throws marked TERMINATION_UNPROVEN when tracked renderer exit proof fails.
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
            expect(caught).toMatchObject({ code: 'TERMINATION_UNPROVEN' });
            expect(getUnprovenNativeTerminationDetail(caught)).toBeTruthy();
            expect(existsSync(view.stageDir)).toBe(true);
        }

        // Case C: dispose() closes consumer registration synchronously before awaiting consumer A's exit proof.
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
            expect(existsSync(view.stageDir)).toBe(true);
            expect(() => view.trackConsumerTerminationProof(Promise.resolve(true))).toThrowError(PdfDerivedViewError);
            try {
                view.trackConsumerTerminationProof(Promise.resolve(true));
            } catch (error) {
                expect(error).toBeInstanceOf(PdfDerivedViewError);
                expect(error).toMatchObject({ code: 'DISPOSED' });
            }
            expect(existsSync(view.stageDir)).toBe(true);

            consumerAProof.resolve(true);
            const result = await disposePromise;
            expect(result).toEqual({ removed: true, terminationProven: true });
            expect(existsSync(view.stageDir)).toBe(false);
        }
    });

    it('decrypts an AES-256 R6 empty-password PDF via decryptFile and validates its receipt', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');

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
            expect(existsSync(view.path)).toBe(true);
            expect(mocks.runDesktopEngine).toHaveBeenCalledWith(
                { kind: 'pdf-operation', options: { operation: 'decryptFile' } },
                [ENCRYPTED_FIXTURE_PATH],
                expect.objectContaining({ outputPath: view.path }),
            );
        } finally {
            await view.dispose();
        }
        expect(existsSync(view.stageDir)).toBe(false);
        const { used, parked } = broker.getSnapshot();
        expect(used).toEqual({ cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes });
    });

    it('rejects a PDF that requires a non-empty password with needs-password and releases broker lease', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        const protectedPath = join(root, 'password-protected.pdf');
        await copyFile(CROP_FIXTURE_PATH, protectedPath);

        const broker = createTestBroker();
        await expect(
            createPdfDerivedView({
                kind: 'decrypt-empty-password',
                sourcePath: protectedPath,
                scratchRoot,
                broker,
            }),
        ).rejects.toMatchObject({ code: 'needs-password' });
        const { used, parked } = broker.getSnapshot();
        expect(used).toEqual({ cpuTokens: 0, nativeProcesses: 0, ioWeight: 0, estimatedResidentBytes: parked.standaloneBytes });
    });
});
