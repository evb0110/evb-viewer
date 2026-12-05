import {spawn} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync} from 'node:fs';
import {mkdir, mkdtemp, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {afterEach, describe, expect, it} from 'vitest';
import {encode as encodePng} from 'fast-png';
import type {INativeScanCleanupManifestV3, TNativeScanCleanupProgressV3} from '@contracts/scan-cleanup/nativeProtocolV3';
import {resolveScanCleanupConversionLeaseResidentBytes} from '@electron/features/scan-cleanup/engine/scanCleanupEngineBudget';
import {
    getScanCleanupEngineStatsForTests,
    resetScanCleanupEngineStatsForTests,
    shutdownScanCleanupEngineClient,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import {
    clearScanCleanupEngineIdentityCacheForTests,
    resolveScanCleanupSingleWasmPath,
    resolveScanCleanupThreadsWasmPath,
    setScanCleanupEngineWasmPathOverrideForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineModule';
import {
    estimateScanCleanupManifestPerPageResidentBytes,
    resolveScanCleanupManifestMaxInFlight,
    runScanCleanupEngineManifest,
} from '@electron/features/scan-cleanup/engine/runScanCleanupEngineManifest';
import {
    getScanCleanupPublicationJournalPath,
    recoverAndSweepAbandonedScanCleanupScratchDirs,
    ScanCleanupEnginePublicationTransaction,
    setBeforeDestinationRenameHookForTests,
} from '@electron/features/scan-cleanup/engine/scanCleanupEnginePublication';
import {
    resolveScanCleanupPreviewPath,
    resolveScanCleanupPreviewRasterAdmissionPolicy,
    resolveScanCleanupPreviewRasterSlotResidentBytes,
} from '@electron/features/scan-cleanup/scanCleanupPreviewPolicy';
import {estimateScanCleanupConversionPlannedPeakPixels} from '@electron/features/scan-cleanup/createScanCleanupService';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public';
import {replayScanCleanupPublicationJournal} from '@electron/features/scan-cleanup/worker/runScanCleanupSidecar';
import {runCliScanCleanupSidecar} from '@scripts/scanCleanupCliAdapters';
import {JobBroker, resolveMainJobBrokerCapacity} from '@electron/resources/jobBroker';
import {buildScanCleanupStampBuildIds} from '@evb/scan-cleanup/core/buildManifest';
import {
    openScanCleanupConversionCheckpoint,
    resolveScanCleanupCheckpointNativeToolIdentity,
} from '@evb/scan-cleanup/core/conversionCheckpoint';
import {PDFDocument} from 'pdf-lib';
import {
    buildScanCleanupProvenanceStamp,
    composeScanCleanupStampBuildIds,
    encodeScanCleanupProvenanceStampHex,
    verifyScanCleanupProvenanceStampHex,
} from '@evb/scan-cleanup/core/provenanceStamp';
import {sha256ScanCleanupFile} from '@evb/scan-cleanup/core/sha256ScanCleanupFile';
import type {IScanCleanupExecutedEngineModule} from '@evb/scan-cleanup/core/types';

const GIB = 1024 * 1024 * 1024;
const tempDirs: string[] = [];

function resolveNativeScanCleanupOracle(): string | null {
    const candidates = [
        process.env.EVB_SCAN_CLEANUP_PATH,
        '/Users/evb/WebstormProjects/evb-viewer/.tmp/scan-cleanup/darwin-arm64/bin/evb-scan-cleanup',
    ].filter((value): value is string => typeof value === 'string' && value.length > 0);
    return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

const nativeScanCleanupOracle = resolveNativeScanCleanupOracle();

async function createTempDir(prefix: string): Promise<string> {
    const dir = await mkdtemp(join(tmpdir(), prefix));
    tempDirs.push(dir);
    return dir;
}

function sha256Hex(bytes: Uint8Array): string {
    return createHash('sha256').update(bytes).digest('hex');
}

function createSyntheticSpreadPpm(width = 400, height = 160): Buffer {
    const pixels = Buffer.alloc(width * height * 3, 240);
    const inkLeaf = (startX: number, endX: number) => {
        for (let line = 0; line < 5; line += 1) {
            const topY = 16 + line * 26;
            for (let y = topY; y < topY + 8 && y < height; y += 1) {
                for (let x = startX; x < endX && x < width; x += 1) {
                    if ((x + line * 3) % 9 >= 6) {
                        continue;
                    }
                    const offset = (y * width + x) * 3;
                    pixels[offset] = 20;
                    pixels[offset + 1] = 20;
                    pixels[offset + 2] = 20;
                }
            }
        }
    };
    inkLeaf(24, Math.floor(width / 2) - 40);
    inkLeaf(Math.floor(width / 2) + 40, width - 24);
    return Buffer.concat([Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii'), pixels]);
}

function createInkBookPagePngs(thin: boolean): {rawPng: Buffer; maskPng: Buffer} {
    const width = 120;
    const height = 100;
    const raw = new Uint8Array(width * height).fill(250);
    const mask = new Uint8Array(width * height).fill(255);
    const gw = thin ? 4 : 5;
    const gh = thin ? 20 : 16;
    for (let row = 0; row < 4; row += 1) {
        for (let col = 0; col < 6; col += 1) {
            const left = 5 + col * 18;
            const top = 5 + row * 23;
            for (let y = top - 1; y < top + gh + 1; y += 1) {
                for (let x = left - 1; x < left + gw + 1; x += 1) {
                    raw[y * width + x] = 180;
                }
            }
            for (let y = top; y < top + gh; y += 1) {
                for (let x = left; x < left + gw; x += 1) {
                    raw[y * width + x] = 32;
                    mask[y * width + x] = 0;
                }
            }
        }
    }
    return {
        rawPng: Buffer.from(encodePng({width, height, data: raw, channels: 1, depth: 8})),
        maskPng: Buffer.from(encodePng({width, height, data: mask, channels: 1, depth: 8})),
    };
}

function createTestBroker(cpuTokens = 4): JobBroker {
    return new JobBroker({
        cpuTokens,
        estimatedResidentBytes: 4 * GIB,
        nativeProcesses: 4,
        ioWeight: 4,
    });
}

afterEach(async () => {
    setBeforeDestinationRenameHookForTests(null);
    setScanCleanupEngineWasmPathOverrideForTests(undefined);
    clearScanCleanupEngineIdentityCacheForTests();
    resetScanCleanupEngineStatsForTests();
    await shutdownScanCleanupEngineClient();
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop()!;
        await rm(dir, {recursive: true, force: true}).catch(() => undefined);
    }
});

describe('scanCleanupEnginePublication and runScanCleanupEngineManifest', () => {
    it('replays journal and restores originals when interrupted between two destination renames, and still replays native-format journals', async () => {
        const dir = await createTempDir('evb-p211-pub-');
        const inputPath = join(dir, 'spread.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm());

        const leftOut = join(dir, 'left.png');
        const leftMeta = join(dir, 'left.json');
        const rightOut = join(dir, 'right.png');
        const rightMeta = join(dir, 'right.json');
        const pageMeta = join(dir, 'page.json');
        await writeFile(leftOut, 'original-left-png');
        await writeFile(leftMeta, '{"original":"left"}');
        await writeFile(rightOut, 'original-right-png');

        const manifestPath = join(dir, 'manifest.json');
        const journalPath = getScanCleanupPublicationJournalPath(manifestPath);

        // 1. Simulate a hard crash/kill between two renames inside commitPageFiles:
        //    leave the journal (committed: false) on disk without calling rollback().
        const tx = await ScanCleanupEnginePublicationTransaction.begin(manifestPath, [leftOut, leftMeta, rightOut, rightMeta, pageMeta]);
        const staged1 = await tx.stageJsonFile(leftOut, 'new-left-png');
        const staged2 = await tx.stageJsonFile(leftMeta, '{"new":"left"}');
        const staged3 = await tx.stageJsonFile(rightMeta, '{"new":"right"}');
        setBeforeDestinationRenameHookForTests((_dest, renameIndex) => {
            if (renameIndex === 1) {
                throw new Error('simulated host crash between renames');
            }
        });
        await expect(tx.commitPageFiles([staged1, staged2, staged3])).rejects.toThrow('simulated host crash between renames');
        setBeforeDestinationRenameHookForTests(null);

        // First rename landed, second did not, and journal remains on disk (host died before rollback).
        expect(await readFile(leftOut, 'utf8')).toBe('new-left-png');
        expect(existsSync(journalPath)).toBe(true);

        // Replay recovers every pre-existing original and removes newly created destinations.
        expect(await replayScanCleanupPublicationJournal(manifestPath)).toBe(true);
        expect(await readFile(leftOut, 'utf8')).toBe('original-left-png');
        expect(await readFile(leftMeta, 'utf8')).toBe('{"original":"left"}');
        expect(await readFile(rightOut, 'utf8')).toBe('original-right-png');
        expect(existsSync(rightMeta)).toBe(false);
        expect(existsSync(pageMeta)).toBe(false);
        expect(existsSync(journalPath)).toBe(false);

        // 2. Native-format publication journal (written by native CLI) still replays cleanly.
        const nativeManifestPath = join(dir, 'native-manifest.json');
        const nativeJournalPath = getScanCleanupPublicationJournalPath(nativeManifestPath);
        const nativeTarget = join(dir, 'native-target.png');
        const nativeBackup = `${nativeTarget}.evb-tmp-99999-abc123`;
        const nativeNewFile = join(dir, 'native-new.png');
        await writeFile(nativeBackup, 'native-original-bytes');
        await writeFile(nativeTarget, 'native-partial-overwrite');
        await writeFile(nativeNewFile, 'native-partial-new');
        await writeFile(
            nativeJournalPath,
            JSON.stringify({
                version: 1,
                manifestPath: nativeManifestPath,
                committed: false,
                entries: [
                    {original: nativeTarget, backup: nativeBackup, remove: false},
                    {original: nativeNewFile, backup: null, remove: true},
                ],
            }),
        );
        expect(await replayScanCleanupPublicationJournal(nativeManifestPath)).toBe(true);
        expect(await readFile(nativeTarget, 'utf8')).toBe('native-original-bytes');
        expect(existsSync(nativeBackup)).toBe(false);
        expect(existsSync(nativeNewFile)).toBe(false);
        expect(existsSync(nativeJournalPath)).toBe(false);
    });

    it('enforces allowedPathRoot containment before any read/write or worker spawn', async () => {
        const rootDir = await createTempDir('evb-p211-root-');
        const outsideDir = await createTempDir('evb-p211-outside-');
        const outsideInput = join(outsideDir, 'outside.ppm');
        await writeFile(outsideInput, createSyntheticSpreadPpm(80, 60));

        const manifestPath = join(rootDir, 'manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'preview',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath: outsideInput,
                        sourcePageIndex: 0,
                        pageMetadataPath: join(rootDir, 'page.json'),
                        options: {dpi: 150, outputMode: 'bw', layout: 'force-single'},
                        outputs: [{outputPath: join(rootDir, 'out.png'), metadataPath: join(rootDir, 'out.json')}],
                    },
                ],
            }),
        );

        resetScanCleanupEngineStatsForTests();
        const broker = createTestBroker(2);
        await broker.run(
            {
                ownerId: 'test:allowed-root',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {cpuTokens: 2, estimatedResidentBytes: 512 * 1024 * 1024, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                await expect(
                    runScanCleanupEngineManifest(
                        'ignored-binary-path',
                        manifestPath,
                        new AbortController().signal,
                        () => undefined,
                        () => undefined,
                        {allowedPathRoot: rootDir, brokerRun},
                    ),
                ).rejects.toThrow(/outside its allowed root/u);
            },
        );
        expect(getScanCleanupEngineStatsForTests().totalWorkersSpawned).toBe(0);
    });

    it('gates preview admission on Wasm engine identity rather than EVB_SCAN_CLEANUP_PATH and stamps wasm-sha256 checkpoint identity', async () => {
        const wasmPath = resolveScanCleanupSingleWasmPath();
        expect(wasmPath).not.toBeNull();
        expect(resolveScanCleanupPreviewPath()).toBe(wasmPath);

        // Missing Wasm module refuses admission even if an external native binary env var exists.
        setScanCleanupEngineWasmPathOverrideForTests(null);
        expect(resolveScanCleanupPreviewPath()).toBeNull();
        setScanCleanupEngineWasmPathOverrideForTests(undefined);
        expect(resolveScanCleanupPreviewPath()).toBe(wasmPath);

        // Checkpoint tool identity uses wasm-sha256:<sha> for the cleanup role, isolating native-era sha256:<sha>.
        const dir = await createTempDir('evb-p211-identity-');
        const fakeNativeBinary = join(dir, 'evb-scan-cleanup');
        const fakeCombineWasm = join(dir, 'evb-pdf-image-combine-host.wasm');
        const fakeQpdf = join(dir, 'qpdf');
        const fakePdftoppm = join(dir, 'pdftoppm');
        await writeFile(fakeNativeBinary, 'native-cli-bytes');
        await writeFile(fakeCombineWasm, 'combine-wasm-bytes');
        await writeFile(fakeQpdf, 'qpdf-bytes');
        await writeFile(fakePdftoppm, 'pdftoppm-bytes');

        const wasmSha = await sha256ScanCleanupFile(wasmPath!);
        const nativeSha = await sha256ScanCleanupFile(fakeNativeBinary);

        const wasmIdentity = await resolveScanCleanupCheckpointNativeToolIdentity({
            scanCleanupBinary: wasmPath!,
            pdfImageCombineBinary: fakeCombineWasm,
            qpdfBinary: fakeQpdf,
            pdftoppmBinary: fakePdftoppm,
            tempDir: dir,
        });
        const nativeIdentity = await resolveScanCleanupCheckpointNativeToolIdentity({
            scanCleanupBinary: fakeNativeBinary,
            pdfImageCombineBinary: fakeCombineWasm,
            qpdfBinary: fakeQpdf,
            pdftoppmBinary: fakePdftoppm,
            tempDir: dir,
        });
        expect(wasmIdentity?.scanCleanup).toBe(`wasm-sha256:${wasmSha}`);
        expect(nativeIdentity?.scanCleanup).toBe(`sha256:${nativeSha}`);
        expect(wasmIdentity?.scanCleanup).not.toBe(nativeIdentity?.scanCleanup);

        // Provenance stamp hashes the Wasm module file for scanCleanup and verifies both Wasm and historical native stamps.
        const buildIds = await buildScanCleanupStampBuildIds({
            paths: {
                scanCleanupBinary: wasmPath!,
                pdfImageCombineBinary: fakeCombineWasm,
                qpdfBinary: fakeQpdf,
                pdftoppmBinary: fakePdftoppm,
                tempDir: dir,
            },
            assemblerBackend: 'host-wasm-pdf-image-combine',
            transportMode: 'file-ppm',
        });
        expect(buildIds.nativeBinarySha256s.scanCleanup).toBe(wasmSha);

        const historicalBuildIds = composeScanCleanupStampBuildIds({
            nativeBinarySha256s: {scanCleanup: nativeSha},
            assemblerBackend: 'native-pdf-image-combine',
            transportMode: 'file-png',
        });
        const sampleEffectiveOptions = {
            qualityPath: 'raster' as const,
            preserveOriginalQuality: false,
            layoutMode: 'force-single' as const,
            readingOrder: 'ltr' as const,
            dpi: 300,
            sourceDpi: 300,
            sourceHasBilevelLayer: false,
            sourceBackgroundDpi: null,
            requestedRenderDpi: 300,
            renderCrop: null,
            binarization: 'auto' as const,
            thickness: 0,
            normalizeIllumination: true,
            despeckle: true,
            despeckleLevel: 'normal' as const,
            outputMode: 'bw' as const,
            preferSoftAlphaForeground: null,
            resolvedTextToneDiagnostics: null,
            ocrMode: false,
            layout: 'force-single' as const,
            manualSplit: null,
            automaticSplit: null,
            manualSkewDegrees: null,
            manualContentBoxes: {},
            automaticSkewDegrees: {},
            automaticContentBoxes: {},
            manualZones: {picture: [], fill: []},
            cropContent: false,
            matchPageSize: false,
            pageAlignment: 'top-center' as const,
            placementOverrides: {},
            margins: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
            experimental: {autoDewarp: false, autoDewarpDepth: null},
            rotationDegrees: 0 as const,
            excluded: false,
            skipBlankPages: false,
            maxPixels: 160_000_000,
            maxDimensionPx: 40_000,
        };
        const sourceSha256 = 'a'.repeat(64);
        const wasmStamp = buildScanCleanupProvenanceStamp({
            sourceSha256,
            effectiveOptions: [{sourcePage: 1, options: sampleEffectiveOptions}],
            outputMappings: [{sourcePage: 1, half: 'full', outputOrdinal: 1, rotationDegrees: 0, excluded: false, blank: false}],
            pagePlanDigests: [],
            buildIds,
        });
        const historicalStamp = buildScanCleanupProvenanceStamp({
            sourceSha256,
            effectiveOptions: [{sourcePage: 1, options: sampleEffectiveOptions}],
            outputMappings: [{sourcePage: 1, half: 'full', outputOrdinal: 1, rotationDegrees: 0, excluded: false, blank: false}],
            pagePlanDigests: [],
            buildIds: historicalBuildIds,
        });
        expect(
            verifyScanCleanupProvenanceStampHex(encodeScanCleanupProvenanceStampHex(wasmStamp), {
                expectedSourceSha256: sourceSha256,
                expectedNativeBinarySha256s: {scanCleanup: wasmSha},
            }).status,
        ).toBe('valid');
        expect(
            verifyScanCleanupProvenanceStampHex(encodeScanCleanupProvenanceStampHex(historicalStamp), {
                expectedSourceSha256: sourceSha256,
                expectedNativeBinarySha256s: {scanCleanup: nativeSha},
            }).status,
        ).toBe('valid');
    });

    it('throttles background detection concurrency to at most half the lease CPU tokens while a preview is pending', async () => {
        const dir = await createTempDir('evb-p211-bg-yield-');
        const pages = [];
        for (let i = 0; i < 4; i += 1) {
            const inputPath = join(dir, `page-${String(i)}.ppm`);
            await writeFile(inputPath, createSyntheticSpreadPpm(160, 100));
            pages.push({
                inputPath,
                sourcePageIndex: i,
                pageMetadataPath: join(dir, `page-${String(i)}.json`),
                options: {
                    dpi: 150,
                    despeckle: false,
                    cropContent: false,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    outputMode: 'bw',
                    layout: 'force-single',
                },
                outputs: [],
            });
        }
        const manifestPath = join(dir, 'analyze-manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'analyze',
                analysisPurpose: 'page-plan',
                renderMode: 'preview',
                canvasScope: 'page',
                pages,
            }),
        );

        let inFlight = 0;
        let peakInFlight = 0;
        const broker = createTestBroker(4);
        await broker.run(
            {
                ownerId: 'test:bg-yield',
                kind: 'scan-cleanup-detect-all',
                priority: 'user',
                resources: {cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    'ignored',
                    manifestPath,
                    new AbortController().signal,
                    () => undefined,
                    (progress) => {
                        if (progress.stage === 'page-started') {
                            inFlight += 1;
                            peakInFlight = Math.max(peakInFlight, inFlight);
                        } else if (progress.stage === 'page-analyzed') {
                            inFlight = Math.max(0, inFlight - 1);
                        }
                    },
                    {
                        allowedPathRoot: dir,
                        brokerRun,
                        priority: 'background',
                        isPreviewPending: () => true,
                    },
                );
            },
        );
        // 4 CPU tokens halved while preview is pending -> at most 2 concurrent pages.
        expect(peakInFlight).toBeLessThanOrEqual(2);
        expect(peakInFlight).toBeGreaterThanOrEqual(1);
    });

    it.skipIf(nativeScanCleanupOracle === null)(
        'matches native evb-scan-cleanup byte-for-byte on 12-page ink book (monolithic, chunked with calibration/prior) and spread render + analyze manifests',
        async () => {
            const dir = await createTempDir('evb-p211-parity-');
            const nativeDir = join(dir, 'native');
            const wasmDir = join(dir, 'wasm');
            await mkdir(nativeDir, {recursive: true});
            await mkdir(wasmDir, {recursive: true});

            const thin = createInkBookPagePngs(true);
            const median = createInkBookPagePngs(false);
            const bgPng = Buffer.from(encodePng({width: 60, height: 50, data: new Uint8Array(60 * 50).fill(250), channels: 1, depth: 8}));
            const thinRaw = join(dir, 'thin.png');
            const thinMask = join(dir, 'thin-mask.png');
            const medianRaw = join(dir, 'median.png');
            const medianMask = join(dir, 'median-mask.png');
            const bgPath = join(dir, 'bg.png');
            await Promise.all([
                writeFile(thinRaw, thin.rawPng),
                writeFile(thinMask, thin.maskPng),
                writeFile(medianRaw, median.rawPng),
                writeFile(medianMask, median.maskPng),
                writeFile(bgPath, bgPng),
            ]);

            const buildInkManifest = (outDir: string, indices: number[], extra: Record<string, unknown> = {}) => ({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'document',
                ...extra,
                pages: indices.map((i) => ({
                    inputPath: i === 0 ? thinRaw : medianRaw,
                    trustedForegroundMaskPath: i === 0 ? thinMask : medianMask,
                    trustedMrcBackgroundPath: bgPath,
                    sourcePageIndex: i,
                    pageMetadataPath: join(outDir, `p${String(i)}.json`),
                    options: {
                        dpi: 150,
                        sourceDpi: 150,
                        sourceHasBilevelLayer: true,
                        despeckle: true,
                        pageAlignment: 'top-center',
                        sourceBackgroundDpi: 75,
                        outputMode: 'bw',
                        layout: 'force-single',
                        normalizeIllumination: false,
                        cropContent: true,
                        matchPageSize: false,
                        margins: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
                        automaticContentBoxes: {
                            full: {xNormalized: 0.04, yNormalized: 0.04, widthNormalized: 0.9, heightNormalized: 0.92, rotationDegrees: 0},
                        },
                    },
                    outputs: [
                        {
                            outputPath: join(outDir, `o${String(i)}.png`),
                            metadataPath: join(outDir, `o${String(i)}.json`),
                            bilevelOutputPath: join(outDir, `o${String(i)}.pbm`),
                        },
                    ],
                })),
            });

            const allIndices = Array.from({length: 12}, (_, index) => index);
            const nativeManifestPath = join(nativeDir, 'manifest.json');
            const wasmManifestPath = join(wasmDir, 'manifest.json');
            await writeFile(nativeManifestPath, JSON.stringify(buildInkManifest(nativeDir, allIndices)));
            await writeFile(wasmManifestPath, JSON.stringify(buildInkManifest(wasmDir, allIndices)));

            await runCliScanCleanupSidecar(
                nativeScanCleanupOracle!,
                nativeManifestPath,
                new AbortController().signal,
                () => undefined,
                () => undefined,
                {allowedPathRoot: dir},
            );

            const wasmProgress: TNativeScanCleanupProgressV3[] = [];
            const broker = createTestBroker(4);
            await broker.run(
                {
                    ownerId: 'test:12p-ink',
                    kind: 'scan-cleanup',
                    priority: 'user',
                    resources: {cpuTokens: 4, estimatedResidentBytes: 2 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await runScanCleanupEngineManifest(
                        'ignored',
                        wasmManifestPath,
                        new AbortController().signal,
                        () => undefined,
                        async (progress) => {
                            if (progress.stage === 'page-complete' && progress.pageNumber !== undefined) {
                                // Page-complete must only fire AFTER the page's outputs are committed to disk.
                                const idx = progress.pageNumber - 1;
                                expect((await stat(join(wasmDir, `o${String(idx)}.pbm`))).isFile()).toBe(true);
                                expect((await stat(join(wasmDir, `o${String(idx)}.json`))).isFile()).toBe(true);
                                expect((await stat(join(wasmDir, `p${String(idx)}.json`))).isFile()).toBe(true);
                            }
                            wasmProgress.push(progress);
                        },
                        {allowedPathRoot: dir, brokerRun},
                    );
                },
            );

            expect(wasmProgress[0]?.stage).toBe('started');
            expect(wasmProgress[wasmProgress.length - 1]?.stage).toBe('completed');
            for (const i of allIndices) {
                expect(sha256Hex(await readFile(join(wasmDir, `o${String(i)}.pbm`)))).toBe(
                    sha256Hex(await readFile(join(nativeDir, `o${String(i)}.pbm`))),
                );
                expect(await readFile(join(wasmDir, `o${String(i)}.json`), 'utf8')).toBe(
                    await readFile(join(nativeDir, `o${String(i)}.json`), 'utf8'),
                );
                expect(await readFile(join(wasmDir, `p${String(i)}.json`), 'utf8')).toBe(
                    await readFile(join(nativeDir, `p${String(i)}.json`), 'utf8'),
                );
            }

            // Chunked 2-part execution with inkCalibrationPages -> resolvedDocumentInkPrior -> second chunk reuse.
            const chunkDir = join(dir, 'wasm-chunked');
            await mkdir(chunkDir, {recursive: true});
            const calPages = allIndices.map((i) => ({
                sourcePageIndex: i,
                trustedForegroundMaskPath: i === 0 ? thinMask : medianMask,
                trustedMrcBackgroundPath: bgPath,
            }));
            const chunk1Path = join(chunkDir, 'chunk-1.json');
            const chunk2Path = join(chunkDir, 'chunk-2.json');
            await writeFile(
                chunk1Path,
                JSON.stringify(buildInkManifest(chunkDir, allIndices.slice(0, 6), {inkCalibrationPages: calPages})),
            );
            let resolvedPrior: unknown;
            await broker.run(
                {
                    ownerId: 'test:12p-ink-chunk1',
                    kind: 'scan-cleanup',
                    priority: 'user',
                    resources: {cpuTokens: 4, estimatedResidentBytes: 2 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await runScanCleanupEngineManifest(
                        'ignored',
                        chunk1Path,
                        new AbortController().signal,
                        () => undefined,
                        () => undefined,
                        {
                            allowedPathRoot: dir,
                            brokerRun,
                            onResult: (result) => {
                                resolvedPrior = result.documentInkPrior;
                            },
                        },
                    );
                },
            );
            expect(resolvedPrior).toMatchObject({status: 'calibrated', sampleCount: 12});

            await writeFile(chunk2Path, JSON.stringify(buildInkManifest(chunkDir, allIndices.slice(6), {documentInkPrior: resolvedPrior})));
            await broker.run(
                {
                    ownerId: 'test:12p-ink-chunk2',
                    kind: 'scan-cleanup',
                    priority: 'user',
                    resources: {cpuTokens: 4, estimatedResidentBytes: 2 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await runScanCleanupEngineManifest(
                        'ignored',
                        chunk2Path,
                        new AbortController().signal,
                        () => undefined,
                        () => undefined,
                        {allowedPathRoot: dir, brokerRun},
                    );
                },
            );
            for (const i of allIndices) {
                expect(sha256Hex(await readFile(join(chunkDir, `o${String(i)}.pbm`)))).toBe(
                    sha256Hex(await readFile(join(nativeDir, `o${String(i)}.pbm`))),
                );
            }
        },
        60_000,
    );

    it.skipIf(nativeScanCleanupOracle === null)(
        'matches native evb-scan-cleanup byte-for-byte on analyze (staged-window + lossless pdfPage + reconciliation) and spread render + detail preview',
        async () => {
            const dir = await createTempDir('evb-p211-analyze-detail-');
            const nativeDir = join(dir, 'native');
            const wasmDir = join(dir, 'wasm');
            await mkdir(nativeDir, {recursive: true});
            await mkdir(wasmDir, {recursive: true});

            const spreadPpm = createSyntheticSpreadPpm(400, 200);
            const spreadInput = join(dir, 'spread.ppm');
            await writeFile(spreadInput, spreadPpm);

            // 1. Analyze manifest with 3 pages, lossless pdfPage placement, and stagedInputWindow.
            const stagedNativeInputs = [0, 1, 2].map((i) => join(nativeDir, `staged-${String(i)}.ppm`));
            const stagedWasmInputs = [0, 1, 2].map((i) => join(wasmDir, `staged-${String(i)}.ppm`));
            const buildAnalyzeManifest = (outDir: string, inputs: string[]) => ({
                version: 3,
                operation: 'analyze',
                analysisPurpose: 'page-plan',
                renderMode: 'final',
                canvasScope: 'document',
                stagedInputWindow: 2,
                documentCanvas: {widthPoints: 288, heightPoints: 288, widthPx: 400, heightPx: 400},
                pages: inputs.map((inputPath, i) => ({
                    inputPath,
                    sourcePageIndex: i,
                    pageMetadataPath: join(outDir, `analyze-p${String(i)}.json`),
                    options: {
                        dpi: 100,
                        sourceDpi: 100,
                        despeckle: false,
                        outputMode: 'auto',
                        layout: 'auto',
                        cropContent: true,
                        matchPageSize: true,
                        pageAlignment: 'top-center',
                        margins: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
                    },
                    pdfPage: {
                        xPoints: 0,
                        yPoints: 0,
                        widthPoints: 288,
                        heightPoints: 144,
                        rotation: 0,
                        sourceDpi: 100,
                    },
                    outputs: [],
                })),
            });

            const nativeAnalyzePath = join(nativeDir, 'analyze.json');
            const wasmAnalyzePath = join(wasmDir, 'analyze.json');
            await writeFile(nativeAnalyzePath, JSON.stringify(buildAnalyzeManifest(nativeDir, stagedNativeInputs)));
            await writeFile(wasmAnalyzePath, JSON.stringify(buildAnalyzeManifest(wasmDir, stagedWasmInputs)));

            await runCliScanCleanupSidecar(
                nativeScanCleanupOracle!,
                nativeAnalyzePath,
                new AbortController().signal,
                () => undefined,
                async (progress) => {
                    if (progress.stage === 'page-input-required' && progress.pageNumber !== undefined) {
                        await writeFile(stagedNativeInputs[progress.pageNumber - 1]!, spreadPpm);
                    }
                },
                {allowedPathRoot: dir},
            );

            const leasedRequired: number[] = [];
            const leasedReleased: number[] = [];
            const pageCompleteOrder: number[] = [];
            const broker = createTestBroker(4);
            await broker.run(
                {
                    ownerId: 'test:analyze-parity',
                    kind: 'scan-cleanup-detect-all',
                    priority: 'user',
                    resources: {cpuTokens: 4, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await runScanCleanupEngineManifest(
                        'ignored',
                        wasmAnalyzePath,
                        new AbortController().signal,
                        () => undefined,
                        async (progress) => {
                            if (progress.stage === 'page-input-required' && progress.pageNumber !== undefined) {
                                leasedRequired.push(progress.pageNumber);
                                await writeFile(stagedWasmInputs[progress.pageNumber - 1]!, spreadPpm);
                            } else if (progress.stage === 'page-input-released' && progress.pageNumber !== undefined) {
                                leasedReleased.push(progress.pageNumber);
                            } else if (progress.stage === 'page-complete' && progress.pageNumber !== undefined) {
                                pageCompleteOrder.push(progress.pageNumber);
                            }
                        },
                        {allowedPathRoot: dir, brokerRun},
                    );
                },
            );

            expect(leasedRequired.length).toBeGreaterThanOrEqual(3);
            expect(leasedReleased.length).toBe(leasedRequired.length);
            expect(pageCompleteOrder).toEqual([1, 2, 3]);
            for (const i of [0, 1, 2]) {
                expect(await readFile(join(wasmDir, `analyze-p${String(i)}.json`), 'utf8')).toBe(
                    await readFile(join(nativeDir, `analyze-p${String(i)}.json`), 'utf8'),
                );
            }

            // 2. Base preview + detail preview parity on a spread (both leaves).
            const buildPreviewManifest = (outDir: string) => ({
                version: 3,
                operation: 'render',
                renderMode: 'preview',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath: spreadInput,
                        analysisInputPath: spreadInput,
                        analysisDpi: 100,
                        sourcePageIndex: 0,
                        pageMetadataPath: join(outDir, 'preview-page.json'),
                        options: {
                            dpi: 100,
                            sourceDpi: 100,
                            despeckle: true,
                            outputMode: 'bw',
                            layout: 'force-two-page',
                            cropContent: true,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            margins: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
                        },
                        outputs: [
                            {outputPath: join(outDir, 'preview-left.png'), metadataPath: join(outDir, 'preview-left.json')},
                            {outputPath: join(outDir, 'preview-right.png'), metadataPath: join(outDir, 'preview-right.json')},
                        ],
                    },
                ],
            });
            const nativePrevManifest = join(nativeDir, 'preview.json');
            const wasmPrevManifest = join(wasmDir, 'preview.json');
            await writeFile(nativePrevManifest, JSON.stringify(buildPreviewManifest(nativeDir)));
            await writeFile(wasmPrevManifest, JSON.stringify(buildPreviewManifest(wasmDir)));

            await runCliScanCleanupSidecar(
                nativeScanCleanupOracle!,
                nativePrevManifest,
                new AbortController().signal,
                () => undefined,
                () => undefined,
                {allowedPathRoot: dir},
            );
            await broker.run(
                {
                    ownerId: 'test:preview-parity',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    resources: {cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await runScanCleanupEngineManifest(
                        'ignored',
                        wasmPrevManifest,
                        new AbortController().signal,
                        () => undefined,
                        () => undefined,
                        {allowedPathRoot: dir, brokerRun},
                    );
                },
            );

            for (const file of ['preview-page.json', 'preview-left.json', 'preview-right.json', 'preview-left.png', 'preview-right.png']) {
                expect(sha256Hex(await readFile(join(wasmDir, file)))).toBe(sha256Hex(await readFile(join(nativeDir, file))));
            }

            // Detail preview refining the left leaf using roles 5, 6, 7.
            const detailTilePath = join(dir, 'detail-tile.ppm');
            await writeFile(detailTilePath, createSyntheticSpreadPpm(200, 200));
            const buildDetailManifest = (outDir: string) => ({
                version: 3,
                operation: 'render',
                renderMode: 'preview',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath: detailTilePath,
                        sourcePageIndex: 0,
                        pageMetadataPath: join(outDir, 'detail-page.json'),
                        options: {
                            dpi: 200,
                            sourceDpi: 200,
                            despeckle: true,
                            outputMode: 'bw',
                            layout: 'force-two-page',
                            cropContent: true,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            margins: {leftMm: 5, topMm: 5, rightMm: 5, bottomMm: 5},
                        },
                        detailRenderPlan: {
                            baseMetadataPath: join(outDir, 'preview-left.json'),
                            baseRasterPath: spreadInput,
                            baseCleanedRasterPath: join(outDir, 'preview-left.png'),
                            sourceCrop: {xPx: 0, yPx: 0, widthPx: 200, heightPx: 200},
                            fullSourceWidthPx: 800,
                            fullSourceHeightPx: 400,
                            scale: 2,
                            renderRegion: {xPx: 0, yPx: 0, widthPx: 100, heightPx: 100},
                            sampledRegion: {xPx: 0, yPx: 0, widthPx: 100, heightPx: 100},
                        },
                        outputs: [{outputPath: join(outDir, 'detail-left.png'), metadataPath: join(outDir, 'detail-left.json')}],
                    },
                ],
            });
            const nativeDetailManifest = join(nativeDir, 'detail.json');
            const wasmDetailManifest = join(wasmDir, 'detail.json');
            await writeFile(nativeDetailManifest, JSON.stringify(buildDetailManifest(nativeDir)));
            await writeFile(wasmDetailManifest, JSON.stringify(buildDetailManifest(wasmDir)));

            await runCliScanCleanupSidecar(
                nativeScanCleanupOracle!,
                nativeDetailManifest,
                new AbortController().signal,
                () => undefined,
                () => undefined,
                {allowedPathRoot: dir},
            );
            await broker.run(
                {
                    ownerId: 'test:detail-parity',
                    kind: 'scan-cleanup-preview',
                    priority: 'visible',
                    resources: {cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
                },
                async (brokerRun) => {
                    await runScanCleanupEngineManifest(
                        'ignored',
                        wasmDetailManifest,
                        new AbortController().signal,
                        () => undefined,
                        () => undefined,
                        {allowedPathRoot: dir, brokerRun},
                    );
                },
            );
            for (const file of ['detail-left.png', 'detail-left.json', 'detail-page.json']) {
                expect(sha256Hex(await readFile(join(wasmDir, file)))).toBe(sha256Hex(await readFile(join(nativeDir, file))));
            }
        },
        60_000,
    );

    it('terminates every engine worker and rolls back staged outputs cleanly on abort (K1)', async () => {
        const dir = await createTempDir('evb-p211-abort-');
        const inputPath = join(dir, 'page.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(200, 120));
        const existingOut = join(dir, 'out-0.png');
        await writeFile(existingOut, 'pre-existing-bytes');

        const pages = [0, 1, 2, 3].map((i) => ({
            inputPath,
            sourcePageIndex: i,
            pageMetadataPath: join(dir, `page-${String(i)}.json`),
            options: {
                dpi: 150,
                despeckle: true,
                cropContent: false,
                matchPageSize: false,
                pageAlignment: 'top-center',
                outputMode: 'bw',
                layout: 'force-single',
            },
            outputs: [{outputPath: join(dir, `out-${String(i)}.png`), metadataPath: join(dir, `out-${String(i)}.json`)}],
        }));
        const manifestPath = join(dir, 'abort-manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages,
            }),
        );

        const controller = new AbortController();
        const broker = createTestBroker(2);
        await broker.run(
            {
                ownerId: 'test:abort-k1',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                await expect(
                    runScanCleanupEngineManifest(
                        'ignored',
                        manifestPath,
                        controller.signal,
                        () => undefined,
                        (progress) => {
                            if (progress.stage === 'page-complete') {
                                controller.abort(new DOMException('Aborted after first page', 'AbortError'));
                            }
                        },
                        {allowedPathRoot: dir, brokerRun},
                    ),
                ).rejects.toThrow(/Abort/u);
            },
        );

        expect(getScanCleanupEngineStatsForTests().liveWorkers).toBe(0);
        // Rollback restored pre-existing output and removed journal & newly created outputs.
        expect(await readFile(existingOut, 'utf8')).toBe('pre-existing-bytes');
        expect(existsSync(getScanCleanupPublicationJournalPath(manifestPath))).toBe(false);
        expect(existsSync(join(dir, 'out-1.png'))).toBe(false);
    });

    it('bounds Wasm page concurrency by lease memory for 45 MP Mixed pages on a 16 GiB / 8-core host and budgets raster + Wasm lanes together (S1)', async () => {
        const MIB = 1024 * 1024;
        const dir = await createTempDir('evb-p211-s1-mem-');
        // Write valid 45 MP (10000 x 4500) P6 headers for two Mixed final pages.
        const page0Path = join(dir, 'mixed-45mp-0.ppm');
        const page1Path = join(dir, 'mixed-45mp-1.ppm');
        const ppm45MpHeader = Buffer.from('P6\n10000 4500\n255\n000', 'ascii');
        await writeFile(page0Path, ppm45MpHeader);
        await writeFile(page1Path, ppm45MpHeader);

        const mixed45MpManifest: INativeScanCleanupManifestV3 = {
            version: 3,
            operation: 'render',
            renderMode: 'final',
            canvasScope: 'page',
            pages: [page0Path, page1Path].map((inputPath, index) => ({
                inputPath,
                sourcePageIndex: index,
                pageMetadataPath: join(dir, `p${String(index)}.json`),
                options: {
                    dpi: 1200,
                    binarization: 'auto',
                    thickness: 0,
                    normalizeIllumination: true,
                    despeckle: true,
                    despeckleLevel: 'normal',
                    outputMode: 'mixed',
                    ocrMode: false,
                    ocrPolarityOnly: false,
                    layout: 'force-single',
                    manualContentBoxes: {},
                    cropContent: false,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    placementOverrides: {},
                    margins: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
                    experimental: {autoDewarp: false, autoDewarpDepth: null},
                    rotationDegrees: 0,
                    excluded: false,
                    skipBlankPages: false,
                    maxPixels: 80_000_000,
                    maxDimensionPx: 40_000,
                },
                outputs: [
                    {
                        outputPath: join(dir, `o${String(index)}.png`),
                        metadataPath: join(dir, `o${String(index)}.json`),
                        backgroundOutputPath: join(dir, `o${String(index)}-bg.ppm`),
                        foregroundMaskOutputPath: join(dir, `o${String(index)}-fg.pbm`),
                    },
                ],
            })),
        };

        const perPageBytes = await estimateScanCleanupManifestPerPageResidentBytes(mixed45MpManifest);
        // 128 MiB + 45,000,000 * 30 B/px = ~1,415 MiB per 45 MP Mixed page.
        expect(perPageBytes).toBeGreaterThan(1_350 * MIB);

        // On a 16 GiB / 8-core lease with 6-8 CPU tokens but only ~916 MiB or 1.5 GiB memory budget,
        // maxInFlight MUST stay 1 (never dispatching 2 x 45 MP Mixed pages simultaneously).
        expect(
            await resolveScanCleanupManifestMaxInFlight(mixed45MpManifest, {
                cpuTokens: 8,
                leaseResidentBytes: 916 * MIB,
                perPageResidentBytes: perPageBytes,
            }),
        ).toBe(1);
        expect(
            await resolveScanCleanupManifestMaxInFlight(mixed45MpManifest, {
                cpuTokens: 8,
                leaseResidentBytes: Math.round(1.5 * GIB),
                perPageResidentBytes: perPageBytes,
            }),
        ).toBe(1);
        // With >= 3 GiB lease budget, 2 x 45 MP Mixed pages fit cleanly.
        expect(
            await resolveScanCleanupManifestMaxInFlight(mixed45MpManifest, {
                cpuTokens: 8,
                leaseResidentBytes: 3 * GIB,
                perPageResidentBytes: perPageBytes,
            }),
        ).toBe(2);

        // Conversion lease resident-bytes helper budgets raster producers AND Wasm lanes together
        // while preserving one visible-preview raster slot under broker capacity.
        const capacity16GiB8Core = resolveMainJobBrokerCapacity({
            logicalCpus: 8,
            totalRamBytes: 16 * GIB,
            safeMode: false,
            detectedTier: 'medium',
            performanceMode: 'auto',
            tier: 'medium',
        });
        const rasterSlotBytes = 80_000_000 * 4;
        const leaseBytes = resolveScanCleanupConversionLeaseResidentBytes({
            capacity: capacity16GiB8Core,
            rasterConcurrency: 3,
            rasterSlotResidentBytes: rasterSlotBytes,
            rasterMaxPixels: 80_000_000,
            wasmLanes: 2,
            mayProduceLayeredFinalOutput: true,
            serializeStages: false,
        });
        expect(leaseBytes).toBeGreaterThan(3 * rasterSlotBytes + 2 * perPageBytes);
        expect(leaseBytes + rasterSlotBytes).toBeLessThanOrEqual(capacity16GiB8Core.estimatedResidentBytes);

        // Live manifest run under a tight memory lease (200 MiB) with 6 CPU tokens:
        // per-page base resident estimate (~129 MiB) caps live peak in-flight pages to 1.
        const smallPages = [];
        for (let i = 0; i < 4; i += 1) {
            const smallInput = join(dir, `small-${String(i)}.ppm`);
            await writeFile(smallInput, createSyntheticSpreadPpm(160, 100));
            smallPages.push({
                inputPath: smallInput,
                sourcePageIndex: i,
                pageMetadataPath: join(dir, `small-p${String(i)}.json`),
                options: {
                    dpi: 150,
                    despeckle: false,
                    cropContent: false,
                    matchPageSize: false,
                    pageAlignment: 'top-center',
                    outputMode: 'bw',
                    layout: 'force-single',
                },
                outputs: [{outputPath: join(dir, `small-o${String(i)}.png`), metadataPath: join(dir, `small-o${String(i)}.json`)}],
            });
        }
        const liveManifestPath = join(dir, 'live-mem-cap.json');
        await writeFile(
            liveManifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages: smallPages,
            }),
        );
        let inFlight = 0;
        let peakInFlight = 0;
        const broker = createTestBroker(6);
        await broker.run(
            {
                ownerId: 'test:s1-live-mem-cap',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {cpuTokens: 6, estimatedResidentBytes: 200 * MIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    'ignored',
                    liveManifestPath,
                    new AbortController().signal,
                    () => undefined,
                    (progress) => {
                        if (progress.stage === 'page-started') {
                            inFlight += 1;
                            peakInFlight = Math.max(peakInFlight, inFlight);
                        } else if (progress.stage === 'page-complete') {
                            inFlight = Math.max(0, inFlight - 1);
                        }
                    },
                    {allowedPathRoot: dir, brokerRun},
                );
            },
        );
        expect(peakInFlight).toBe(1);
    });

    it('recovers abandoned publication journals after a real child-process SIGKILL between destination renames (S3)', async () => {
        const tempRoot = await createTempDir('evb-p211-sigkill-');
        const externalOutDir = join(tempRoot, 'external-outputs');
        await mkdir(externalOutDir, {recursive: true});

        const dest1 = join(externalOutDir, 'out-1.png');
        const dest2 = join(externalOutDir, 'out-2.png');
        const newDest3 = join(externalOutDir, 'out-3-new.json');
        await writeFile(dest1, 'original-dest-1-bytes');
        await writeFile(dest2, 'original-dest-2-bytes');

        const childScript = `
            import {writeFile} from 'node:fs/promises';
            import {join} from 'node:path';
            import {createScanCleanupScratchDir} from '@evb/scan-cleanup/core/scratchCleanup';
            import {
                getScanCleanupPublicationJournalPath,
                ScanCleanupEnginePublicationTransaction,
                setBeforeDestinationRenameHookForTests,
            } from '@electron/features/scan-cleanup/engine/scanCleanupEnginePublication';

            const tempRoot = process.env.EVB_TEST_TEMP_ROOT;
            const dest1 = process.env.EVB_TEST_DEST1;
            const dest2 = process.env.EVB_TEST_DEST2;
            const newDest3 = process.env.EVB_TEST_DEST3;

            const scratchDir = await createScanCleanupScratchDir(tempRoot);
            const manifestPath = join(scratchDir, 'manifest.json');
            await writeFile(manifestPath, '{}', 'utf8');
            const tx = await ScanCleanupEnginePublicationTransaction.begin(manifestPath, [dest1, newDest3, dest2]);
            const s1 = await tx.stageJsonFile(dest1, 'partial-new-dest-1');
            const s3 = await tx.stageJsonFile(newDest3, 'partial-new-dest-3');
            const s2 = await tx.stageJsonFile(dest2, 'partial-new-dest-2');

            setBeforeDestinationRenameHookForTests(async (_dest, renameIndex) => {
                if (renameIndex === 2) {
                    process.stdout.write(JSON.stringify({
                        ready: true,
                        pid: process.pid,
                        scratchDir,
                        manifestPath,
                        journalPath: getScanCleanupPublicationJournalPath(manifestPath),
                    }) + '\\n');
                    // A bare unsettled await lets Node exit (code 13) once the
                    // loop empties, racing the parent's SIGKILL; a timer holds it.
                    setInterval(() => undefined, 60_000);
                    await new Promise(() => undefined);
                }
            });
            await tx.commitPageFiles([s1, s3, s2]);
        `;

        const child = spawn(process.execPath, ['--import', 'tsx', '-e', childScript], {
            cwd: process.cwd(),
            env: {
                ...process.env,
                EVB_TEST_TEMP_ROOT: tempRoot,
                EVB_TEST_DEST1: dest1,
                EVB_TEST_DEST2: dest2,
                EVB_TEST_DEST3: newDest3,
            },
            stdio: ['ignore', 'pipe', 'pipe'],
        });

        let stderr = '';
        child.stderr.on('data', (chunk: Buffer) => {
            stderr += chunk.toString('utf8');
        });

        let readyPayload: {
            ready: boolean;
            pid: number;
            scratchDir: string;
            manifestPath: string;
            journalPath: string;
        };
        try {
            readyPayload = await new Promise((resolveReady, rejectReady) => {
                let stdout = '';
                child.once('exit', (code, signal) => {
                    rejectReady(new Error(`Child exited early (code=${String(code)}, signal=${String(signal)}). stderr=${stderr}`));
                });
                child.stdout.on('data', (chunk: Buffer) => {
                    stdout += chunk.toString('utf8');
                    const nl = stdout.indexOf('\n');
                    if (nl !== -1) {
                        try {
                            resolveReady(JSON.parse(stdout.slice(0, nl)) as never);
                        } catch (error) {
                            rejectReady(error);
                        }
                    }
                });
            });

            // Verify mid-publication state before SIGKILL: dest1 & newDest3 landed, dest2 still backed up, journal on disk.
            expect(readyPayload.ready).toBe(true);
            expect(await readFile(dest1, 'utf8')).toBe('partial-new-dest-1');
            expect(await readFile(newDest3, 'utf8')).toBe('partial-new-dest-3');
            expect(existsSync(dest2)).toBe(false);
            expect(existsSync(readyPayload.journalPath)).toBe(true);

            // Hard-kill the child process between rename 2 and rename 3.
            const exitPromise = new Promise<{code: number | null; signal: NodeJS.Signals | null}>((resolveExit) => {
                child.once('exit', (code, signal) => resolveExit({code, signal}));
            });
            child.kill('SIGKILL');
            const exitInfo = await exitPromise;
            expect(exitInfo.signal).toBe('SIGKILL');
        } finally {
            if (child.exitCode === null && child.signalCode === null) {
                child.kill('SIGKILL');
            }
        }

        // Also create a live-PID scratch directory with a journal to confirm recovery skips live owners.
        const liveDir = join(tempRoot, `scan-cleanup-run-${String(process.pid)}-live`);
        await mkdir(liveDir, {recursive: true});
        const liveJournalPath = getScanCleanupPublicationJournalPath(join(liveDir, 'manifest.json'));
        await writeFile(liveJournalPath, '{"version":1,"manifestPath":"ignored","committed":false,"entries":[]}');

        // Invoke production abandoned-scratch recovery (even immediately, without waiting 24h!).
        const immediateRecovery = await recoverAndSweepAbandonedScanCleanupScratchDirs(tempRoot);
        expect(immediateRecovery.recoveredJournals).toBe(1);
        expect(await readFile(dest1, 'utf8')).toBe('original-dest-1-bytes');
        expect(await readFile(dest2, 'utf8')).toBe('original-dest-2-bytes');
        expect(existsSync(newDest3)).toBe(false);
        expect(existsSync(readyPayload.journalPath)).toBe(false);
        // Live-PID scratch directory was left completely untouched.
        expect(existsSync(liveJournalPath)).toBe(true);

        // Retrying publication on the same manifest after recovery succeeds cleanly.
        const retryTx = await ScanCleanupEnginePublicationTransaction.begin(readyPayload.manifestPath, [dest1, newDest3, dest2]);
        const r1 = await retryTx.stageJsonFile(dest1, 'retried-dest-1');
        const r3 = await retryTx.stageJsonFile(newDest3, 'retried-dest-3');
        const r2 = await retryTx.stageJsonFile(dest2, 'retried-dest-2');
        await retryTx.commitPageFiles([r1, r3, r2]);
        await retryTx.commit();
        expect(await readFile(dest1, 'utf8')).toBe('retried-dest-1');
        expect(await readFile(dest2, 'utf8')).toBe('retried-dest-2');
        expect(await readFile(newDest3, 'utf8')).toBe('retried-dest-3');
        expect(existsSync(readyPayload.journalPath)).toBe(false);

        // Stale-scratch sweep removes dead-PID scratch only AFTER replaying any surviving journal inside it.
        const staleSweep = await recoverAndSweepAbandonedScanCleanupScratchDirs(tempRoot, {
            maxAgeMs: 0,
            now: () => Date.now() + 60_000,
        });
        expect(staleSweep.removedDirs).toBeGreaterThanOrEqual(1);
        expect(existsSync(readyPayload.scratchDir)).toBe(false);
        expect(existsSync(liveDir)).toBe(true);
    });

    it('binds both single and threaded Wasm digests in checkpoint identity and records executed Rayon Host B digest in provenance (S4)', async () => {
        const singleWasmPath = resolveScanCleanupSingleWasmPath();
        const threadsWasmPath = resolveScanCleanupThreadsWasmPath();
        expect(singleWasmPath).not.toBeNull();
        expect(threadsWasmPath).not.toBeNull();

        const dir = await createTempDir('evb-p211-s4-dual-');
        const fakeCombineWasm = join(dir, 'evb-pdf-image-combine-host.wasm');
        const fakeQpdf = join(dir, 'qpdf');
        const fakePdftoppm = join(dir, 'pdftoppm');
        const mutableSingleWasm = join(dir, 'evb-scan-cleanup.wasm');
        const mutableThreadsWasm = join(dir, 'evb-scan-cleanup-threads.wasm');
        await Promise.all([
            writeFile(fakeCombineWasm, 'combine-wasm-bytes'),
            writeFile(fakeQpdf, 'qpdf-bytes'),
            writeFile(fakePdftoppm, 'pdftoppm-bytes'),
            writeFile(mutableSingleWasm, 'single-wasm-v1'),
            writeFile(mutableThreadsWasm, 'threads-wasm-v1'),
        ]);

        const singleCopySha = await sha256ScanCleanupFile(mutableSingleWasm);
        const threadsCopyShaV1 = await sha256ScanCleanupFile(mutableThreadsWasm);

        // 1. Checkpoint identity includes both single and threads digests when threads module is present.
        const dualIdentityV1 = await resolveScanCleanupCheckpointNativeToolIdentity({
            scanCleanupBinary: mutableSingleWasm,
            scanCleanupThreadsBinary: mutableThreadsWasm,
            pdfImageCombineBinary: fakeCombineWasm,
            qpdfBinary: fakeQpdf,
            pdftoppmBinary: fakePdftoppm,
            tempDir: dir,
        });
        expect(dualIdentityV1?.scanCleanup).toBe(`wasm-sha256:${singleCopySha}+threads:${threadsCopyShaV1}`);

        // Modifying ONLY the threaded module changes the checkpoint identity, invalidating checkpoint reuse.
        await writeFile(mutableThreadsWasm, 'threads-wasm-v2-modified');
        const threadsCopyShaV2 = await sha256ScanCleanupFile(mutableThreadsWasm);
        const dualIdentityV2 = await resolveScanCleanupCheckpointNativeToolIdentity({
            scanCleanupBinary: mutableSingleWasm,
            scanCleanupThreadsBinary: mutableThreadsWasm,
            pdfImageCombineBinary: fakeCombineWasm,
            qpdfBinary: fakeQpdf,
            pdftoppmBinary: fakePdftoppm,
            tempDir: dir,
        });
        expect(dualIdentityV2?.scanCleanup).toBe(`wasm-sha256:${singleCopySha}+threads:${threadsCopyShaV2}`);
        expect(dualIdentityV2?.scanCleanup).not.toBe(dualIdentityV1?.scanCleanup);

        // 2. A 1-page exclusive Rayon Host B run reports the threaded module's SHA-256 and stamps it in provenance.
        const realSingleSha = await sha256ScanCleanupFile(singleWasmPath!);
        const realThreadsSha = await sha256ScanCleanupFile(threadsWasmPath!);
        expect(realThreadsSha).not.toBe(realSingleSha);

        const inputPath = join(dir, 'exclusive-page.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(200, 120));
        const exclusiveManifestPath = join(dir, 'exclusive-manifest.json');
        await writeFile(
            exclusiveManifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath,
                        sourcePageIndex: 0,
                        pageMetadataPath: join(dir, 'ex-page.json'),
                        options: {
                            dpi: 150,
                            despeckle: false,
                            cropContent: false,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            outputMode: 'bw',
                            layout: 'force-single',
                        },
                        outputs: [{outputPath: join(dir, 'ex-out.png'), metadataPath: join(dir, 'ex-out.json')}],
                    },
                ],
            }),
        );

        let executedModules: readonly IScanCleanupExecutedEngineModule[] | undefined;
        const broker = createTestBroker(4);
        await broker.run(
            {
                ownerId: 'test:s4-rayon-provenance',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    singleWasmPath!,
                    exclusiveManifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    {
                        allowedPathRoot: dir,
                        brokerRun,
                        onResult: (result) => {
                            executedModules = result.executedEngineModules;
                        },
                    },
                );
            },
        );
        expect(executedModules).toEqual([{variant: 'threads', moduleSha256: realThreadsSha}]);

        const buildIds = await buildScanCleanupStampBuildIds({
            paths: {
                scanCleanupBinary: singleWasmPath!,
                scanCleanupThreadsBinary: threadsWasmPath!,
                pdfImageCombineBinary: fakeCombineWasm,
                qpdfBinary: fakeQpdf,
                pdftoppmBinary: fakePdftoppm,
                tempDir: dir,
            },
            assemblerBackend: 'host-wasm-pdf-image-combine',
            transportMode: 'file-ppm',
            ...(executedModules === undefined ? {} : {executedScanCleanupModules: executedModules}),
        });
        expect(buildIds.nativeBinarySha256s.scanCleanup).toBe(realThreadsSha);
        expect(buildIds.nativeBinarySha256s.scanCleanup).not.toBe(realSingleSha);

        const sourceSha256 = 'b'.repeat(64);
        const threadsStamp = buildScanCleanupProvenanceStamp({
            sourceSha256,
            effectiveOptions: [
                {
                    sourcePage: 1,
                    options: {
                        qualityPath: 'raster',
                        preserveOriginalQuality: false,
                        layoutMode: 'force-single',
                        readingOrder: 'ltr',
                        dpi: 150,
                        sourceDpi: 150,
                        sourceHasBilevelLayer: false,
                        sourceBackgroundDpi: null,
                        requestedRenderDpi: 150,
                        renderCrop: null,
                        binarization: 'auto',
                        thickness: 0,
                        normalizeIllumination: true,
                        despeckle: false,
                        despeckleLevel: 'off',
                        outputMode: 'bw',
                        preferSoftAlphaForeground: null,
                        resolvedTextToneDiagnostics: null,
                        ocrMode: false,
                        layout: 'force-single',
                        manualSplit: null,
                        automaticSplit: null,
                        manualSkewDegrees: null,
                        manualContentBoxes: {},
                        automaticSkewDegrees: {},
                        automaticContentBoxes: {},
                        manualZones: {picture: [], fill: []},
                        cropContent: false,
                        matchPageSize: false,
                        pageAlignment: 'top-center',
                        placementOverrides: {},
                        margins: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
                        experimental: {autoDewarp: false, autoDewarpDepth: null},
                        rotationDegrees: 0,
                        excluded: false,
                        skipBlankPages: false,
                        maxPixels: 160_000_000,
                        maxDimensionPx: 40_000,
                    },
                },
            ],
            outputMappings: [{sourcePage: 1, half: 'full', outputOrdinal: 1, rotationDegrees: 0, excluded: false, blank: false}],
            pagePlanDigests: [],
            buildIds,
        });
        expect(
            verifyScanCleanupProvenanceStampHex(encodeScanCleanupProvenanceStampHex(threadsStamp), {
                expectedSourceSha256: sourceSha256,
                expectedNativeBinarySha256s: {scanCleanup: realThreadsSha},
            }).status,
        ).toBe('valid');
    });

    it('subtracts overlapping raster producer reservations before sizing concurrent Wasm lanes (S1 R2)', async () => {
        const capacity9GiB8Core = resolveMainJobBrokerCapacity({
            logicalCpus: 8,
            totalRamBytes: 9 * GIB,
            safeMode: false,
            detectedTier: 'medium',
            performanceMode: 'auto',
            tier: 'medium',
        });
        const autoOptions = {
            preserveOriginalQuality: false,
            outputMode: 'auto' as const,
            pageOverrides: {},
        };
        const policy = resolveScanCleanupPreviewRasterAdmissionPolicy(capacity9GiB8Core, autoOptions, 8, {
            overlapSidecarProcess: false,
        });
        expect(policy.serializeStages).toBe(false);
        const rasterSlotBytes = resolveScanCleanupPreviewRasterSlotResidentBytes(autoOptions, policy.rasterMaxPixels);
        const producerReservationBytes = policy.rasterConcurrency * rasterSlotBytes;
        const leaseBytes = resolveScanCleanupConversionLeaseResidentBytes({
            capacity: capacity9GiB8Core,
            rasterConcurrency: policy.rasterConcurrency,
            rasterSlotResidentBytes: rasterSlotBytes,
            rasterMaxPixels: policy.rasterMaxPixels ?? 160_000_000,
            wasmLanes: policy.sidecarThreads ?? 1,
            mayProduceLayeredFinalOutput: true,
            serializeStages: false,
        });

        const dir = await createTempDir('evb-p211-s1-r2-');
        const makeMixedPage = (index: number) => ({
            inputPath: join(dir, `p${String(index + 1)}.ppm`),
            sourcePageIndex: index,
            pageMetadataPath: join(dir, `p${String(index + 1)}.json`),
            options: {
                dpi: 300,
                binarization: 'auto' as const,
                thickness: 0,
                normalizeIllumination: true,
                despeckle: false,
                despeckleLevel: 'off' as const,
                outputMode: 'mixed' as const,
                ocrMode: false,
                ocrPolarityOnly: false,
                layout: 'force-single' as const,
                manualContentBoxes: {},
                cropContent: false,
                matchPageSize: false,
                pageAlignment: 'top-center' as const,
                placementOverrides: {},
                margins: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
                experimental: {autoDewarp: false, autoDewarpDepth: null},
                rotationDegrees: 0 as const,
                excluded: false,
                skipBlankPages: false,
                maxPixels: 80_000_000,
                maxDimensionPx: 40_000,
            },
            outputs: [
                {
                    outputPath: join(dir, `out-${String(index + 1)}.png`),
                    metadataPath: join(dir, `out-${String(index + 1)}.json`),
                    backgroundOutputPath: join(dir, `out-${String(index + 1)}-bg.jpg`),
                    foregroundMaskOutputPath: join(dir, `out-${String(index + 1)}-fg.pbm`),
                },
            ],
        });
        const manifest80MpMixed: INativeScanCleanupManifestV3 = {
            version: 3,
            operation: 'render',
            renderMode: 'final',
            canvasScope: 'page',
            stagedInputPeakPixels: 80_000_000,
            pages: [makeMixedPage(0), makeMixedPage(1), makeMixedPage(2)],
        };
        const perPageBytes = await estimateScanCleanupManifestPerPageResidentBytes(manifest80MpMixed);
        const admittedLanes = await resolveScanCleanupManifestMaxInFlight(manifest80MpMixed, {
            cpuTokens: policy.sidecarThreads ?? 4,
            leaseResidentBytes: leaseBytes,
            perPageResidentBytes: perPageBytes,
            reservedProducerResidentBytes: producerReservationBytes,
        });
        expect(admittedLanes).toBe(1);
        expect(admittedLanes * perPageBytes + producerReservationBytes).toBeLessThanOrEqual(leaseBytes);
    });

    it('shares one recovery promise per scratch root so concurrent sweeps never clobber restored backups (S3 R2)', async () => {
        const tempRoot = await createTempDir('evb-p211-s3-r2-concurrent-');
        const deadScratchDir = join(tempRoot, 'scan-cleanup-run-99999999-dead');
        await mkdir(deadScratchDir, {recursive: true});
        const manifestPath = join(deadScratchDir, 'manifest.json');
        const dest1 = join(tempRoot, 'restored-1.json');
        const dest2 = join(tempRoot, 'restored-2.json');
        await writeFile(dest1, 'original-v1');
        await writeFile(dest2, 'original-v2');

        const tx = await ScanCleanupEnginePublicationTransaction.begin(manifestPath, [dest1, dest2]);
        const s1 = await tx.stageJsonFile(dest1, 'partial-1');
        const s2 = await tx.stageJsonFile(dest2, 'partial-2');
        setBeforeDestinationRenameHookForTests(async (_destinationPath, renameIndex) => {
            if (renameIndex === 1) {
                throw new Error('simulated crash mid-commit');
            }
        });
        await expect(tx.commitPageFiles([s1, s2])).rejects.toThrow('simulated crash mid-commit');
        setBeforeDestinationRenameHookForTests(null);

        // Simulate two concurrent sweeps (e.g., app startup + first conversion) targeting the same scratch root.
        const [sweepA, sweepB] = await Promise.all([
            recoverAndSweepAbandonedScanCleanupScratchDirs(tempRoot, {isProcessAlive: () => false}),
            recoverAndSweepAbandonedScanCleanupScratchDirs(tempRoot, {isProcessAlive: () => false}),
        ]);
        expect(sweepA.recoveredJournals).toBe(1);
        expect(sweepB.recoveredJournals).toBe(1);
        expect(await readFile(dest1, 'utf8')).toBe('original-v1');
        expect(await readFile(dest2, 'utf8')).toBe('original-v2');
        expect(existsSync(getScanCleanupPublicationJournalPath(manifestPath))).toBe(false);
    });

    it('persists and restores executed Wasm engine module digests across page checkpoints (S4 R2)', async () => {
        const singleWasmPath = resolveScanCleanupSingleWasmPath()!;
        const threadsWasmPath = resolveScanCleanupThreadsWasmPath()!;
        const realThreadsSha = await sha256ScanCleanupFile(threadsWasmPath);
        const dir = await createTempDir('evb-p211-s4-r2-checkpoint-');
        const checkpointRoot = join(dir, 'checkpoints');
        const scratch1 = join(dir, 'scratch-1');
        const scratch2 = join(dir, 'scratch-2');
        await Promise.all([mkdir(scratch1, {recursive: true}), mkdir(scratch2, {recursive: true})]);

        // Produce real page artifacts via a 1-page exclusive Rayon Host B render.
        const inputPath = join(scratch1, 'input-1.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(200, 120));
        const pageMetaPath = join(scratch1, 'clean-1-page.json');
        const outputPngPath = join(scratch1, 'clean-1-0.png');
        const outputMetaPath = join(scratch1, 'clean-1-0.json');
        const manifestPath = join(scratch1, 'manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath,
                        sourcePageIndex: 0,
                        pageMetadataPath: pageMetaPath,
                        options: {
                            dpi: 150,
                            despeckle: false,
                            cropContent: false,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            outputMode: 'bw',
                            layout: 'force-single',
                        },
                        outputs: [{outputPath: outputPngPath, metadataPath: outputMetaPath}],
                    },
                ],
            }),
        );
        let executedModules: readonly IScanCleanupExecutedEngineModule[] | undefined;
        const broker = createTestBroker(4);
        await broker.run(
            {
                ownerId: 'test:s4-r2-checkpoint-render',
                kind: 'scan-cleanup',
                priority: 'user',
                resources: {cpuTokens: 2, estimatedResidentBytes: 1 * GIB, nativeProcesses: 0, ioWeight: 1},
            },
            async (brokerRun) => {
                await runScanCleanupEngineManifest(
                    singleWasmPath,
                    manifestPath,
                    new AbortController().signal,
                    () => undefined,
                    () => undefined,
                    {
                        allowedPathRoot: scratch1,
                        brokerRun,
                        onResult: (result) => {
                            executedModules = result.executedEngineModules;
                        },
                    },
                );
            },
        );
        expect(executedModules).toEqual([{variant: 'threads', moduleSha256: realThreadsSha}]);

        const planSig = 'a'.repeat(64);
        const witness = {
            witnessId: 'f'.repeat(64),
            sourceSha256: 'd'.repeat(64),
            optionsSignature: 'e'.repeat(64),
        };
        const cp1 = await openScanCleanupConversionCheckpoint({
            checkpointDir: checkpointRoot,
            sourcePdfPath: join(dir, 'source.pdf'),
            ownerId: 'owner-1',
            witness,
            documentPageCount: 1,
            mode: 'batch',
            log: () => undefined,
        });
        expect(cp1).not.toBeNull();
        await cp1!.commitCompletedPages(
            [
                {
                    pageNumber: 1,
                    executedEngineModules: executedModules,
                    artifacts: [
                        {scratchPath: pageMetaPath, fileName: 'clean-1-page.json'},
                        {scratchPath: outputPngPath, fileName: 'clean-1-0.png'},
                        {scratchPath: outputMetaPath, fileName: 'clean-1-0.json'},
                    ],
                },
            ],
            planSig,
        );
        await cp1!.close();

        // Resume on a fresh scratch dir: no fresh render runs, yet the restored module digest preserves Rayon Host B provenance.
        const cp2 = await openScanCleanupConversionCheckpoint({
            checkpointDir: checkpointRoot,
            sourcePdfPath: join(dir, 'source.pdf'),
            ownerId: 'owner-2',
            witness,
            documentPageCount: 1,
            mode: 'batch',
            log: () => undefined,
        });
        expect(cp2?.resumed).toBe(true);
        const restoredModules: IScanCleanupExecutedEngineModule[] = [];
        const restored = await cp2!.restoreCompletedPages(scratch2, [1], planSig, undefined, undefined, (page) => {
            if (page.executedEngineModules !== undefined) {
                restoredModules.push(...page.executedEngineModules);
            }
        });
        await cp2!.close();

        expect([...restored]).toEqual([1]);
        expect(restoredModules).toEqual([{variant: 'threads', moduleSha256: realThreadsSha}]);
        const fakeCombineWasm = join(dir, 'combine.wasm');
        const fakeQpdf = join(dir, 'qpdf');
        const fakePdftoppm = join(dir, 'pdftoppm');
        await Promise.all([writeFile(fakeCombineWasm, 'c'), writeFile(fakeQpdf, 'q'), writeFile(fakePdftoppm, 'p')]);
        const resumedBuildIds = await buildScanCleanupStampBuildIds({
            paths: {
                scanCleanupBinary: singleWasmPath,
                scanCleanupThreadsBinary: threadsWasmPath,
                pdfImageCombineBinary: fakeCombineWasm,
                qpdfBinary: fakeQpdf,
                pdftoppmBinary: fakePdftoppm,
                tempDir: dir,
            },
            assemblerBackend: 'host-wasm-pdf-image-combine',
            transportMode: 'file-ppm',
            executedScanCleanupModules: restoredModules,
        });
        expect(resumedBuildIds.nativeBinarySha256s.scanCleanup).toBe(realThreadsSha);
    });

    it('honors cancellation triggered during raster-header preflight before emitting started (S5 R2)', async () => {
        const dir = await createTempDir('evb-p211-s5-r2-abort-');
        const inputPath = join(dir, 'page-1.ppm');
        await writeFile(inputPath, createSyntheticSpreadPpm(160, 100));
        const manifestPath = join(dir, 'manifest.json');
        await writeFile(
            manifestPath,
            JSON.stringify({
                version: 3,
                operation: 'render',
                renderMode: 'final',
                canvasScope: 'page',
                pages: [
                    {
                        inputPath,
                        sourcePageIndex: 0,
                        pageMetadataPath: join(dir, 'p1-meta.json'),
                        options: {
                            dpi: 150,
                            despeckle: false,
                            cropContent: false,
                            matchPageSize: false,
                            pageAlignment: 'top-center',
                            outputMode: 'bw',
                            layout: 'force-single',
                        },
                        outputs: [{outputPath: join(dir, 'out-1.png'), metadataPath: join(dir, 'out-1.json')}],
                    },
                ],
            }),
        );

        const preAborted = new AbortController();
        preAborted.abort();
        await expect(
            estimateScanCleanupManifestPerPageResidentBytes(
                {
                    version: 3,
                    operation: 'render',
                    renderMode: 'final',
                    canvasScope: 'page',
                    pages: [
                        {
                            inputPath,
                            sourcePageIndex: 0,
                            pageMetadataPath: join(dir, 'p1-meta.json'),
                            options: {
                                dpi: 150,
                                binarization: 'auto',
                                thickness: 0,
                                normalizeIllumination: true,
                                despeckle: false,
                                despeckleLevel: 'off',
                                outputMode: 'bw',
                                ocrMode: false,
                                ocrPolarityOnly: false,
                                layout: 'force-single',
                                manualContentBoxes: {},
                                cropContent: false,
                                matchPageSize: false,
                                pageAlignment: 'top-center',
                                placementOverrides: {},
                                margins: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
                                experimental: {autoDewarp: false, autoDewarpDepth: null},
                                rotationDegrees: 0,
                                excluded: false,
                                skipBlankPages: false,
                                maxPixels: 160_000_000,
                                maxDimensionPx: 40_000,
                            },
                            outputs: [{outputPath: join(dir, 'out-1.png'), metadataPath: join(dir, 'out-1.json')}],
                        },
                    ],
                },
                preAborted.signal,
            ),
        ).rejects.toMatchObject({name: 'AbortError'});

        // Trigger timeout during preflight (1ms timeout with a huge batch of probes or immediate abort) and verify zero `started` progress events.
        const controller = new AbortController();
        const stages: string[] = [];
        // Schedule abort on the very next microtask/timer tick while preflight manifest/header I/O is in flight.
        queueMicrotask(() => controller.abort());
        await expect(
            runScanCleanupEngineManifest(
                resolveScanCleanupSingleWasmPath()!,
                manifestPath,
                controller.signal,
                () => undefined,
                (progress) => {
                    stages.push(progress.stage);
                },
                {allowedPathRoot: dir},
            ),
        ).rejects.toMatchObject({name: 'AbortError'});
        expect(stages).not.toContain('started');
    });

    it('sizes conversion broker admission from planned raster dimensions so a small 1-page Auto job admits on 4 GiB / 1 GiB available (S6 R2)', async () => {
        const dir = await createTempDir('evb-p211-s6-r2-planned-');
        const pdfDoc = await PDFDocument.create();
        // Embed a 300 DPI Letter raster (2550x3300 = 8.415 MP) on a 612x792 pt page so dominant-image DPI is 300.
        const letterPng = encodePng({width: 2550, height: 3300, data: new Uint8Array(2550 * 3300).fill(240), channels: 1, depth: 8});
        const embedded = await pdfDoc.embedPng(letterPng);
        const page = pdfDoc.addPage([612, 792]);
        page.drawImage(embedded, {x: 0, y: 0, width: 612, height: 792});
        const smallPdfPath = join(dir, 'small-letter.pdf');
        await writeFile(smallPdfPath, await pdfDoc.save());

        const capacity4GiB2Core = resolveMainJobBrokerCapacity({
            logicalCpus: 2,
            totalRamBytes: 4 * GIB,
            safeMode: false,
            detectedTier: 'low',
            performanceMode: 'auto',
            tier: 'low',
        });
        const autoOptions = {
            outputMode: 'auto' as const,
            layoutMode: 'auto' as const,
            readingOrder: 'ltr' as const,
            binarization: 'auto' as const,
            thickness: 0,
            normalizeIllumination: true,
            despeckle: false,
            despeckleLevel: 'off' as const,
            crop: true,
            matchPageSize: false,
            pageAlignment: 'top-center' as const,
            marginsMm: {leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0},
            preserveOriginalQuality: false,
            skipBlankPages: false,
            ocrMode: false,
            experimental: {autoDewarp: false},
            pageOverrides: {},
        };
        const policy = resolveScanCleanupPreviewRasterAdmissionPolicy(capacity4GiB2Core, autoOptions, 2, {
            overlapSidecarProcess: false,
        });
        const plannedPeakPixels = await estimateScanCleanupConversionPlannedPeakPixels({
            sourcePdfPath: smallPdfPath,
            options: autoOptions,
            fallbackMaxPixels: policy.rasterMaxPixels ?? 160_000_000,
            pdfPageOpsBinary: resolveNativePageOpsPath(),
            tempDir: dir,
        });
        expect(plannedPeakPixels).toBeGreaterThan(8_000_000);
        expect(plannedPeakPixels).toBeLessThan(10_000_000);
        // When matchPageSize is enabled, admission bounds the matched canvas from inspected
        // page geometry (including margins and deskew headroom) instead of inflating a 1-page
        // scan to the 160 MP mode maximum (which deadlocks multi-lane leases on mid-RAM hosts).
        const matchedPeakPixels = await estimateScanCleanupConversionPlannedPeakPixels({
            sourcePdfPath: smallPdfPath,
            options: {...autoOptions, matchPageSize: true},
            fallbackMaxPixels: policy.rasterMaxPixels ?? 160_000_000,
            pdfPageOpsBinary: resolveNativePageOpsPath(),
            tempDir: dir,
        });
        expect(matchedPeakPixels).toBeGreaterThanOrEqual(plannedPeakPixels);
        expect(matchedPeakPixels).toBeLessThan(12_000_000);

        // Mixed-size books under matchPageSize scale up to the cross-page bounding envelope.
        const mixedPdf = await PDFDocument.create();
        mixedPdf.addPage([200, 800]);
        mixedPdf.addPage([700, 300]);
        const mixedPdfPath = join(dir, 'mixed-sizes.pdf');
        await writeFile(mixedPdfPath, await mixedPdf.save());
        const mixedMatchedPixels = await estimateScanCleanupConversionPlannedPeakPixels({
            sourcePdfPath: mixedPdfPath,
            options: {...autoOptions, matchPageSize: true},
            fallbackMaxPixels: policy.rasterMaxPixels ?? 160_000_000,
            pdfPageOpsBinary: resolveNativePageOpsPath(),
            tempDir: dir,
        });
        expect(mixedMatchedPixels).toBeGreaterThan(9_000_000);

        // Multi-lane high-capacity leases also scale down to live OS headroom rather than stalling.
        const highCapacity = {
            cpuTokens: 8,
            estimatedResidentBytes: 32 * GIB,
            nativeProcesses: 5,
            ioWeight: 5,
        };
        const scaledLeaseBytes = resolveScanCleanupConversionLeaseResidentBytes({
            capacity: highCapacity,
            rasterConcurrency: 4,
            rasterSlotResidentBytes: 640 * 1024 * 1024,
            rasterMaxPixels: 160_000_000,
            wasmLanes: 4,
            mayProduceLayeredFinalOutput: false,
            serializeStages: false,
            liveMemoryHeadroomBytes: 6 * GIB,
        });
        expect(scaledLeaseBytes).toBeLessThanOrEqual(6 * GIB);

        const plannedLeaseBytes = resolveScanCleanupConversionLeaseResidentBytes({
            capacity: capacity4GiB2Core,
            rasterConcurrency: policy.rasterConcurrency,
            rasterSlotResidentBytes: resolveScanCleanupPreviewRasterSlotResidentBytes(autoOptions, plannedPeakPixels),
            rasterMaxPixels: plannedPeakPixels,
            wasmLanes: policy.sidecarThreads ?? 1,
            mayProduceLayeredFinalOutput: true,
            serializeStages: policy.serializeStages === true,
        });
        // Must fit comfortably inside 1 GiB available RAM (unlike the 1,438 MiB mode-maximum lease).
        expect(plannedLeaseBytes).toBeLessThan(512 * 1024 * 1024);

        const broker = new JobBroker(capacity4GiB2Core, {
            readSystemMemoryInfo: () => ({availableBytes: 1 * GIB, freeBytes: 1 * GIB, totalBytes: 4 * GIB}),
        });
        const admitted = await broker.run(
            {
                ownerId: 'test:s6-small-auto-job',
                kind: 'scan-cleanup-conversion',
                priority: 'user',
                resources: {
                    cpuTokens: policy.cpuTokens ?? 1,
                    estimatedResidentBytes: plannedLeaseBytes,
                    nativeProcesses: policy.nativeProcesses ?? 1,
                    ioWeight: policy.ioWeight ?? 1,
                },
            },
            async () => 'admitted',
        );
        expect(admitted).toBe('admitted');
    });
});
