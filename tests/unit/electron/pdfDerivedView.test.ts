import {createHash} from 'node:crypto';
import {existsSync} from 'node:fs';
import {copyFile, link, lstat, mkdir, mkdtemp, open, readFile, rename, rm, stat, symlink, writeFile} from 'node:fs/promises';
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
    PDF_DERIVED_VIEW_DECRYPT_MAX_INPUT_BYTES,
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
        expect(broker.getSnapshot().active).toBe(0);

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
                    runCommand: async (command, args, opts) => {
                        if (args[0] === 'remove-crop') {
                            const outPath = args[args.indexOf('--output') + 1]!;
                            observedStageDir = join(outPath, '..');
                            expect(observedStageDir.startsWith(scratchRoot)).toBe(true);
                            await aliasCase.createAlias(outPath);
                            opts?.onTerminationProof?.(Promise.resolve(true));
                            return {exitCode: 0, stdout: '', stderr: ''};
                        }
                        return runNativeToolCommand(command, args, opts);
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

        // Case A: Cancel mid-write with PROVEN worker termination -> stage deleted, broker active returns to 0.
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
                runCommand: async (command, args, opts) => {
                    if (args[0] === 'remove-crop') {
                        const outIdx = args.indexOf('--output');
                        observedStageDir = join(args[outIdx + 1]!, '..');
                        opts?.onTerminationProof?.(Promise.resolve(true));
                        controller.abort(new DOMException('Cancel mid-write proven', 'AbortError'));
                        throw new DOMException('Cancel mid-write proven', 'AbortError');
                    }
                    return runNativeToolCommand(command, args, opts);
                },
            });
            await expect(promise).rejects.toMatchObject({name: 'AbortError'});
            expect(observedStageDir).toBeTruthy();
            expect(existsSync(observedStageDir)).toBe(false);
            expect(broker.getSnapshot().active).toBe(0);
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
                    runCommand: async (command, args, opts) => {
                        if (args[0] === 'remove-crop') {
                            const outIdx = args.indexOf('--output');
                            observedStageDir = join(args[outIdx + 1]!, '..');
                            opts?.onTerminationProof?.(Promise.resolve(false));
                            controller.abort(new DOMException('Cancel mid-write unproven', 'AbortError'));
                            throw new DOMException('Cancel mid-write unproven', 'AbortError');
                        }
                        return runNativeToolCommand(command, args, opts);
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

    it('decrypts AES-256 R6 empty-password fixture so I1 runs on it, rejects 536,871,129 B sparse file as too-large, and bounds 128 MiB RSS under charge', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot, {recursive: true});
        const pageOpsBinary = resolveNativePageOpsPath()!;

        // 1. AES-256 R6 empty-password fixture: decrypt-empty-password succeeds and I1 (inspect-scan-cleanup-pdf) runs on the derived view!
        {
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
            expect(broker.getSnapshot().active).toBe(0);
        }

        // 2. Non-empty user password PDF -> typed `needs-password` and stage cleaned up!
        {
            const protectedPath = join(root, 'password-protected.pdf');
            await runDesktopQpdfWasm(['--encrypt', 'secret-user', 'secret-owner', '256', '--', CROP_FIXTURE_PATH, protectedPath]);
            const broker = createTestBroker();
            await expect(
                createPdfDerivedView({
                    kind: 'decrypt-empty-password',
                    sourcePath: protectedPath,
                    scratchRoot,
                    broker,
                }),
            ).rejects.toMatchObject({code: 'needs-password'});
            expect(broker.getSnapshot().active).toBe(0);
        }

        // 3. 536,871,129-byte sparse encrypted file -> typed `too-large` without creating a stage!
        {
            const sparsePath = join(root, 'sparse-536mb-encrypted.pdf');
            const encBytes = await readFile(ENCRYPTED_FIXTURE_PATH);
            const handle = await open(sparsePath, 'w');
            try {
                await handle.write(encBytes, 0, encBytes.byteLength, 0);
                await handle.truncate(536_871_129);
            } finally {
                await handle.close();
            }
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
        }

        // 4. Enclosing 128 MiB brokerRun lease refuses a 127 MiB decrypt BEFORE calling page-ops (S3).
        {
            const sparse127Path = join(root, 'sparse-127mib-encrypted.pdf');
            const encBytes = await readFile(ENCRYPTED_FIXTURE_PATH);
            const handle = await open(sparse127Path, 'w');
            try {
                await handle.write(encBytes, 0, encBytes.byteLength, 0);
                await handle.truncate(127 * MIB);
            } finally {
                await handle.close();
            }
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
                            runCommand: async (command, args, opts) => {
                                pageOpsCalls += 1;
                                return runNativeToolCommand(command, args, opts);
                            },
                        }),
                    ).rejects.toMatchObject({code: 'MEMORY_BUDGET_EXCEEDED'});
                },
            );
            expect(pageOpsCalls).toBe(0);
            expect(broker.getSnapshot().active).toBe(0);
            await rm(sparse127Path, {force: true});
        }

        // 5. Real ~128 MiB multi-stream AES-256 R6 empty-password encrypted PDF: decrypted view succeeds
        //    and peak incremental RSS stays strictly under the calibrated 5 * size + 64 MiB D23 charge (S6).
        await runAes256R6DecryptRssCase(root, scratchRoot, 'multi-stream-128mib', 64, 2 * MIB - 1024);
    });

    it('bounds worst-case single-stream 127 MiB AES-256 R6 decrypt RSS strictly under calibrated 5 * size + 64 MiB D23 charge (S6)', async () => {
        const root = await makeTempDir();
        const scratchRoot = join(root, 'scratch');
        await mkdir(scratchRoot, {recursive: true});
        await runAes256R6DecryptRssCase(root, scratchRoot, 'single-stream-127mib', 1, 127 * MIB);
    });
});

async function runAes256R6DecryptRssCase(root: string, scratchRoot: string, label: string, numStreams: number, streamBytes: number) {
    const plainPath = join(root, `plain-${label}.pdf`);
    const encPath = join(root, `enc-${label}.pdf`);
    const refs = Array.from({length: numStreams}, (_, i) => `/S${i} ${4 + i} 0 R`).join(' ');
    const parts = [
        '%PDF-1.7\n',
        '1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n',
        '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 100 100] >>\nendobj\n',
        `3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << >> /EVBPads << ${refs} >> >>\nendobj\n`,
    ];
    let pos = parts[0]!.length;
    const offs: number[] = [];
    for (let i = 1; i < parts.length; i += 1) {
        offs.push(pos);
        pos += parts[i]!.length;
    }
    const handle = await open(plainPath, 'w');
    try {
        await handle.write(Buffer.from(parts.join(''), 'ascii'), 0, pos, 0);
        const objEnd = Buffer.from('\nendstream\nendobj\n', 'ascii');
        for (let i = 0; i < numStreams; i += 1) {
            offs.push(pos);
            const head = Buffer.from(`${4 + i} 0 obj\n<< /Length ${streamBytes} >>\nstream\n`, 'ascii');
            await handle.write(head, 0, head.byteLength, pos);
            pos += head.byteLength + streamBytes;
            await handle.write(objEnd, 0, objEnd.byteLength, pos);
            pos += objEnd.byteLength;
        }
        const xrefOff = pos;
        const trailer = Buffer.from(
            `xref\n0 ${4 + numStreams}\n0000000000 65535 f \n${offs
                .map((o) => `${String(o).padStart(10, '0')} 00000 n \n`)
                .join('')}trailer\n<< /Root 1 0 R /Size ${4 + numStreams} >>\nstartxref\n${xrefOff}\n%%EOF\n`,
            'ascii',
        );
        await handle.write(trailer, 0, trailer.byteLength, pos);
    } finally {
        await handle.close();
    }

    try {
        await runDesktopQpdfWasm([
            '--stream-data=preserve',
            '--object-streams=disable',
            '--encrypt',
            '',
            'owner',
            '256',
            '--',
            plainPath,
            encPath,
        ]);
    } finally {
        await rm(plainPath, {force: true}).catch(() => undefined);
    }

    try {
        const encStat = await stat(encPath);
        expect(encStat.size).toBeGreaterThanOrEqual(127 * MIB);
        expect(encStat.size).toBeLessThanOrEqual(PDF_DERIVED_VIEW_DECRYPT_MAX_INPUT_BYTES);

        const chargeBytes = estimatePdfDecryptDerivedViewMemoryBytes(encStat.size);
        expect(chargeBytes).toBe(encStat.size * 5 + 64 * MIB);

        const broker = createTestBroker(896 * MIB);
        const rssStart = process.memoryUsage().rss;
        let peakRss = rssStart;
        const sampler = setInterval(() => {
            peakRss = Math.max(peakRss, process.memoryUsage().rss);
        }, 20);
        let view;
        try {
            view = await createPdfDerivedView({
                kind: 'decrypt-empty-password',
                sourcePath: encPath,
                scratchRoot,
                broker,
            });
        } finally {
            clearInterval(sampler);
        }
        peakRss = Math.max(peakRss, process.memoryUsage().rss);
        try {
            expect(view.wasEncrypted).toBe(true);
            expect(view.encryptionRevision).toBe(6);
            expect(peakRss - rssStart).toBeLessThan(chargeBytes);
        } finally {
            await view.dispose();
        }
        expect(existsSync(view.stageDir)).toBe(false);
        expect(broker.getSnapshot().active).toBe(0);
    } finally {
        await rm(encPath, {force: true}).catch(() => undefined);
    }
}
