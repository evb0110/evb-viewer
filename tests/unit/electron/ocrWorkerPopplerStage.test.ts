import { existsSync, readFileSync } from 'node:fs';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { deflateSync } from 'node:zlib';
import { PDFDocument, PDFName, PDFNumber, PDFRawStream, StandardFonts, degrees } from 'pdf-lib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { PdfPageOpsNativeError } from '@node-runtime/pdfPageOpsHost';
import { createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest } from '@node-runtime/pdfPageOpsWasmRunner';
import { computePnmByteLength, encodePnm, parsePnmHeader } from '@ocr-core/ppmRaster';
import {
    planOcrPageRaster,
    renderOcrPagesWithPdfRasterHost,
    type IOcrPdfRasterHostPagePlan,
    type TOcrHostRasterTarget,
} from '@electron/features/ocr/pipeline/popplerStage';
import type { IOcrPageSizeInches } from '@electron/features/ocr/pipeline/pdfPageSizeProbe';
import type { TRunDesktopPageOps } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { PdfDerivedViewError, type IPdfDerivedView } from '@electron/pdf/pdfDerivedView';
import {
    estimatePdfRasterScratchBytes,
    PdfRasterHostError,
    type IOpenPdfRasterJobOptions,
    type IPdfRasterJob,
    type IPdfRasterPageProbeRequest,
    type IPdfRasterPageRequest,
    type IPdfRasterPageResult,
} from '@electron/pdf/pdfRasterHost';
import type { IPdfPageSize } from '@electron/pdf/pdfPageSizes';
import { JobBroker } from '@electron/resources/jobBroker';
import { readFileIdentity } from '@electron/utils/fileIdentity';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';

const FAKE_WASM_PATH = '/mock/evb-pdf-page-ops.wasm';
const REAL_WASM_PATH = resolve(process.cwd(), 'public/wasm/evb-pdf-page-ops.wasm');

function makePageSize(pageNumber: number, overrides: Partial<IPdfPageSize> = {}): IOcrPageSizeInches {
    const geometry: IPdfPageSize = {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: 72,
        heightPoints: 144,
        rotation: 0,
        userUnit: 1,
        mediaXPoints: 0,
        mediaYPoints: 0,
        mediaWidthPoints: 72,
        mediaHeightPoints: 144,
        ...overrides,
    };
    const userUnit = geometry.userUnit ?? 1;
    const swaps = Math.abs(Math.round(geometry.rotation / 90)) % 2 === 1;
    return {
        width: ((swaps ? geometry.heightPoints : geometry.widthPoints) * userUnit) / 72,
        height: ((swaps ? geometry.widthPoints : geometry.heightPoints) * userUnit) / 72,
        ...(userUnit === 1 ? {} : { userUnit }),
        geometry,
    };
}

function makeRenderTarget(
    pageNumber: number,
    dpi = 72,
    overrides: Partial<IPdfPageSize> = {},
): Extract<TOcrHostRasterTarget, { kind: 'render' }> {
    const plan = planOcrPageRaster(makePageSize(pageNumber, overrides), dpi);
    if (!plan.hostPlan) {
        throw new Error(`Expected render hostPlan for page ${pageNumber}`);
    }
    return { kind: 'render', pageNumber, hostPlan: plan.hostPlan };
}

function makeP6Bytes(width: number, height: number, fillByte = 200): Uint8Array {
    return encodePnm(width, height, 3, new Uint8Array(width * height * 3).fill(fillByte));
}

function createMockHostOpener(
    tempDir: string,
    hooks?: {
        onOpen?: (options: IOpenPdfRasterJobOptions) => Promise<void> | void;
        onRender?: (request: IPdfRasterPageRequest, stagedDir: string) => Promise<IPdfRasterPageResult>;
        onProbe?: (request: IPdfRasterPageProbeRequest) => Promise<{
            seq: number;
            page: number;
            view: [number, number, number, number];
            userUnit: number;
            rotate: 0 | 90 | 180 | 270;
        }>;
    },
) {
    const openCalls: IOpenPdfRasterJobOptions[] = [];
    const renderCalls: IPdfRasterPageRequest[] = [];
    const probeCalls: IPdfRasterPageProbeRequest[] = [];
    const hostStagedDirs: string[] = [];
    let cleanupCount = 0;
    let seq = 0;

    const openRasterJob = vi.fn(async (options: IOpenPdfRasterJobOptions): Promise<IPdfRasterJob> => {
        openCalls.push(options);
        await hooks?.onOpen?.(options);
        const jobDir = join(tempDir, `mock-host-job-${openCalls.length}`);
        const stagedDir = join(jobDir, 'staged');
        await mkdir(stagedDir, { recursive: true });
        hostStagedDirs.push(stagedDir);
        let closed = false;
        return {
            jobId: `host-job-${openCalls.length}`,
            revisionId: `rev-${openCalls.length}`,
            numPages: 10,
            rendererPid: 9000 + openCalls.length,
            rendererStartTime: '1000',
            engineIdentity: 'pdfjs-test',
            stagedDir,
            sourceWitness: options.expectedSourceWitness ?? { dev: '1', ino: '1', size: '16', mtimeNs: '1' },
            get isClosed() {
                return closed;
            },
            probePage: async (request) => {
                probeCalls.push(request);
                if (hooks?.onProbe) {
                    return hooks.onProbe(request);
                }
                return { seq: ++seq, page: request.page, view: [0, 0, 72, 144], userUnit: 1, rotate: 0 };
            },
            renderPage: async (request) => {
                renderCalls.push(request);
                if (hooks?.onRender) {
                    return hooks.onRender(request, stagedDir);
                }
                const width = Math.max(
                    1,
                    Math.ceil(
                        ((request.rotation === 90 || request.rotation === 270 ? request.box.heightPoints : request.box.widthPoints) *
                            request.userUnit *
                            request.dpi) /
                            72,
                    ),
                );
                const height = Math.max(
                    1,
                    Math.ceil(
                        ((request.rotation === 90 || request.rotation === 270 ? request.box.widthPoints : request.box.heightPoints) *
                            request.userUnit *
                            request.dpi) /
                            72,
                    ),
                );
                const bytes = makeP6Bytes(width, height, 180);
                const outputPath = join(stagedDir, `host-page-${request.page}.ppm`);
                await writeFile(outputPath, bytes);
                return {
                    seq: ++seq,
                    page: request.page,
                    outputPath,
                    width,
                    height,
                    channels: 3,
                    format: 'P6',
                    bytes: bytes.byteLength,
                    headerBytes: bytes.byteLength - width * height * 3,
                    renderDurationMs: 1,
                    downloadDurationMs: 1,
                    verifyDurationMs: 1,
                    totalDurationMs: 3,
                    rendererWorkingSetKb: 1024,
                };
            },
            getMetrics: () => ({
                jobId: `host-job-${openCalls.length}`,
                rendererPid: 9000 + openCalls.length,
                rendererStartTime: '1000',
                engineIdentity: 'pdfjs-test',
                rangeRequests: 1,
                aggregateReadBytes: 128,
                uniqueReadBytes: 128,
                pagesRendered: renderCalls.length,
                peakScratchReservedBytes: 4096,
                peakRendererWorkingSetKb: 1024,
                openDurationMs: 1,
                closeDurationMs: 1,
                terminationProven: true,
            }),
            close: async (closeOptions) => {
                closed = true;
                if (!closeOptions?.keepStagedOutputs) {
                    await rm(jobDir, { recursive: true, force: true });
                }
                return {
                    terminationProven: true,
                    closeDurationMs: 1,
                    scratchRemoved: !closeOptions?.keepStagedOutputs,
                    stagedDir,
                };
            },
            cleanupStagedOutputs: async () => {
                cleanupCount += 1;
                await rm(jobDir, { recursive: true, force: true });
            },
        };
    });

    return {
        openRasterJob,
        openCalls,
        renderCalls,
        probeCalls,
        hostStagedDirs,
        get cleanupCount() {
            return cleanupCount;
        },
    };
}

function createTestBroker(maxResidentBytes: number) {
    return new JobBroker({
        cpuTokens: 4,
        estimatedResidentBytes: maxResidentBytes,
        nativeProcesses: 4,
        ioWeight: 16,
    });
}

describe('OCR raster admission before rendering (SRCH-006)', () => {
    it('budgets missing geometry at physical DPI and refuses oversized pages before probing', () => {
        expect(
            planOcrPageRaster(
                {
                    width: 8.5,
                    height: 11,
                },
                300,
            ),
        ).toEqual({
            hostProbeReason: 'missing-geometry',
            rasterBytes: 2550 * 3300 * 3 + 64,
        });
        expect(planOcrPageRaster({ width: 140, height: 1 }, 300).hostRefusal).toMatchObject({
            reason: 'raster-too-large',
            widthPx: 42000,
            heightPx: 300,
        });
        expect(planOcrPageRaster({ width: 24, height: 36 }, 300).hostRefusal).toMatchObject({
            reason: 'raster-too-large',
            widthPx: 7200,
            heightPx: 10800,
        });
    });
});

describe('Desktop OCR Rust Op 48 raster pre-pass before hidden PDF.js', () => {
    let tempDir = '';
    let sourcePdfPath = '';

    beforeEach(async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-rust-raster-'));
        sourcePdfPath = join(tempDir, 'source.pdf');
        await writeFile(sourcePdfPath, '%PDF-1.7\n%ocr-rust-test\n%%EOF\n');
    });

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('renders an all-Rust exact batch without launching hidden PDF.js, reuses/closes a session, and cleans staged outputs', async () => {
        const witness = await readFileIdentity(sourcePdfPath);
        const host = createMockHostOpener(tempDir);
        const pageOpsCalls: TDesktopPageOpsRequest[] = [];
        const runPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            pageOpsCalls.push(request);
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true } as never;
            }
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request kind: ${request.kind}`);
            }
            const width = request.instructions.pageNumber === 1 ? 72 : 108;
            const height = request.instructions.pageNumber === 1 ? 144 : 72;
            const bytes = makeP6Bytes(width, height, request.instructions.pageNumber === 1 ? 210 : 120);
            await writeFile(request.outputPath, bytes);
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width,
                    height,
                    compatibility: 'exact',
                    byteLength: bytes.byteLength,
                },
            } as never;
        });

        const targets: TOcrHostRasterTarget[] = [
            makeRenderTarget(1, 72),
            makeRenderTarget(2, 72, {
                widthPoints: 72,
                heightPoints: 108,
                mediaWidthPoints: 72,
                mediaHeightPoints: 108,
                rotation: 90,
            }),
        ];

        const result = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets,
            brokerOwnerId: 'ocr:all-rust',
            openRasterJob: host.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });

        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(result.failedPages).toEqual([]);
        expect(result.renderedPages.map(({ pageNumber, width, height }) => ({ pageNumber, width, height }))).toEqual([
            { pageNumber: 1, width: 72, height: 144 },
            { pageNumber: 2, width: 108, height: 72 },
        ]);
        expect(result.stagedDir).toBeDefined();
        expect(existsSync(result.stagedDir!)).toBe(true);
        for (const page of result.renderedPages) {
            expect(existsSync(page.outputPath)).toBe(true);
            expect(page.bytes).toBe(computePnmByteLength(page.width, page.height, 3).totalBytes);
        }

        const renderRequests = pageOpsCalls.filter(
            (call): call is TDesktopPageOpsRequest<'renderScanCleanupRaster'> => call.kind === 'renderScanCleanupRaster',
        );
        expect(renderRequests).toHaveLength(2);
        expect(renderRequests[0]!.instructions).toEqual({
            pageNumber: 1,
            dpi: 72,
            renderBox: 'cropBox',
            includeAnnotations: true,
            nativeSamplesOnly: true,
            maxPixels: 45_000_000,
        });
        expect(renderRequests[1]!.instructions).toEqual({
            pageNumber: 2,
            dpi: 72,
            renderBox: 'cropBox',
            includeAnnotations: true,
            nativeSamplesOnly: true,
            maxPixels: 45_000_000,
        });
        expect(renderRequests[0]!.sessionId).toEqual(expect.any(Number));
        expect(renderRequests[1]!.sessionId).toBe(renderRequests[0]!.sessionId);
        expect(pageOpsCalls.at(-1)).toEqual({
            kind: 'closeScanCleanupSession',
            sessionId: renderRequests[0]!.sessionId,
        });

        await result.cleanupStagedOutputs!();
        expect(existsSync(result.stagedDir!)).toBe(false);
    });

    it('falls back only unsupported, near-compatible, probed, and non-unit UserUnit pages while preserving order, scratch carry, witness pinning, and dual cleanup', async () => {
        const host = createMockHostOpener(tempDir);
        const nearTempPaths: string[] = [];
        const runPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true } as never;
            }
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            if (request.instructions.pageNumber === 1) {
                const bytes = makeP6Bytes(72, 144, 200);
                await writeFile(request.outputPath, bytes);
                return {
                    written: true,
                    report: {
                        status: 'rendered',
                        format: 'ppm',
                        width: 72,
                        height: 144,
                        compatibility: 'exact',
                        byteLength: bytes.byteLength,
                    },
                } as never;
            }
            if (request.instructions.pageNumber === 2) {
                return {
                    written: false,
                    report: {
                        status: 'unsupported',
                        unsupported: 'page has annotations to draw',
                        reason: 'page has annotations to draw',
                    },
                } as never;
            }
            // Page 3: near compatibility must be declined and its temp output deleted.
            nearTempPaths.push(request.outputPath);
            const bytes = makeP6Bytes(72, 144, 150);
            await writeFile(request.outputPath, bytes);
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 72,
                    height: 144,
                    compatibility: 'near',
                    byteLength: bytes.byteLength,
                },
            } as never;
        });

        const targets: TOcrHostRasterTarget[] = [
            makeRenderTarget(1, 72),
            makeRenderTarget(2, 72),
            makeRenderTarget(3, 72),
            { kind: 'probe', pageNumber: 4, dpi: 72, probeReason: 'missing-geometry' },
            makeRenderTarget(5, 72, { userUnit: 2 }),
        ];

        const result = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: null,
            scratchRoot: tempDir,
            targets,
            brokerOwnerId: 'ocr:mixed',
            openRasterJob: host.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });

        expect(result.failedPages).toEqual([]);
        expect(result.renderedPages.map((page) => page.pageNumber)).toEqual([1, 2, 3, 4, 5]);
        // Rejected near-compatible Rust output was deleted immediately.
        expect(nearTempPaths).toHaveLength(1);
        expect(existsSync(nearTempPaths[0]!)).toBe(false);
        // Host only rendered pages 2, 3, 4, 5 (never page 1), and received pinned witness + Rust retained bytes.
        expect(host.openCalls).toHaveLength(1);
        expect(host.openCalls[0]!.expectedSourceWitness).toEqual(await readFileIdentity(sourcePdfPath));
        expect(host.probeCalls.map((call) => call.page)).toEqual([4]);
        expect(host.renderCalls.map((call) => call.page)).toEqual([2, 3, 4, 5]);
        const page1Bytes = computePnmByteLength(72, 144, 3).totalBytes;
        expect(host.renderCalls[0]!.retainedCallerPagesBytes).toBe(page1Bytes);
        expect(host.renderCalls[1]!.retainedCallerPagesBytes).toBe(page1Bytes * 2);

        // Mixed batch cleans both Rust and host staged dirs cleanly.
        const page1Path = result.renderedPages[0]!.outputPath;
        const page2Path = result.renderedPages[1]!.outputPath;
        expect(existsSync(page1Path)).toBe(true);
        expect(existsSync(page2Path)).toBe(true);
        expect(result.stagedDir).toBeUndefined();
        await result.cleanupStagedOutputs!();
        expect(existsSync(page1Path)).toBe(false);
        expect(existsSync(page2Path)).toBe(false);
        expect(host.cleanupCount).toBe(1);
    });

    it('uses derivedView path, mediaBox, currency checks, and termination proof tracking for off-crop MediaBox pages', async () => {
        const derivedPath = join(tempDir, 'derived-remove-crop.pdf');
        await writeFile(derivedPath, '%PDF-1.7\n%derived\n%%EOF\n');
        const sourceWitness = (await readFileIdentity(sourcePdfPath))!;
        const derivedWitness = (await readFileIdentity(derivedPath))!;
        let assertCurrentCalls = 0;
        let failAssertCurrent = false;
        const trackedProofs: Promise<boolean>[] = [];

        const derivedView: IPdfDerivedView = {
            kind: 'remove-crop',
            path: derivedPath,
            stageDir: tempDir,
            sourceWitness,
            witness: derivedWitness,
            assertCurrent: async () => {
                assertCurrentCalls += 1;
                if (failAssertCurrent) {
                    throw new PdfDerivedViewError('SOURCE_REPLACED', 'Derived view source replaced');
                }
            },
            trackConsumerTerminationProof: (proof) => {
                trackedProofs.push(proof);
            },
            dispose: async () => ({ removed: true, terminationProven: true }),
        };

        const host = createMockHostOpener(tempDir);
        const requests: TDesktopPageOpsRequest[] = [];
        const runPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request, options) => {
            requests.push(request);
            options?.onTerminationProof?.(Promise.resolve(true));
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            const bytes = makeP6Bytes(144, 144, 225);
            await writeFile(request.outputPath, bytes);
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 144,
                    height: 144,
                    compatibility: 'exact',
                    byteLength: bytes.byteLength,
                },
            } as never;
        });

        const offCropTarget = makeRenderTarget(1, 72, {
            renderBox: 'mediabox',
            widthPoints: 144,
            heightPoints: 144,
            mediaWidthPoints: 144,
            mediaHeightPoints: 144,
            cropXPoints: 10,
            cropYPoints: 10,
            cropWidthPoints: 100,
            cropHeightPoints: 100,
        });
        expect(offCropTarget.hostPlan.requiresRemoveCrop).toBe(true);

        const result = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            derivedView,
            expectedSourceWitness: sourceWitness,
            scratchRoot: tempDir,
            targets: [offCropTarget],
            brokerOwnerId: 'ocr:derived',
            openRasterJob: host.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });

        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(result.renderedPages).toHaveLength(1);
        expect(assertCurrentCalls).toBe(2);
        expect(trackedProofs).toHaveLength(1);
        expect(requests).toHaveLength(1);
        const req = requests[0] as TDesktopPageOpsRequest<'renderScanCleanupRaster'>;
        expect(req.inputPath).toBe(derivedPath);
        expect(req.instructions.renderBox).toBe('mediaBox');
        expect(req.instructions.includeAnnotations).toBe(true);
        expect(req.instructions.nativeSamplesOnly).toBe(true);
        await result.cleanupStagedOutputs!();

        // Derived view source replacement fails fatally with PdfRasterHostError('SOURCE_REPLACED') and no host fallback.
        failAssertCurrent = true;
        await expect(
            renderOcrPagesWithPdfRasterHost({
                sourcePdfPath,
                derivedView,
                expectedSourceWitness: sourceWitness,
                scratchRoot: tempDir,
                targets: [offCropTarget],
                brokerOwnerId: 'ocr:derived-replaced',
                openRasterJob: host.openRasterJob,
                pageOpsWasmPath: FAKE_WASM_PATH,
                runPageOps,
                onUnprovenTermination: vi.fn(),
                log: vi.fn(),
                signal: new AbortController().signal,
            }),
        ).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'SOURCE_REPLACED' });
        expect(host.openRasterJob).not.toHaveBeenCalled();
    });

    it('fails fatally with SOURCE_REPLACED when immutable source bytes change before or during Rust Op 48', async () => {
        const host = createMockHostOpener(tempDir);
        const staleWitness = { dev: '999', ino: '999', size: '1', mtimeNs: '1' };
        const runPageOps = vi.fn();

        // Pre-flight witness mismatch never invokes PageOps or hidden PDF.js.
        await expect(
            renderOcrPagesWithPdfRasterHost({
                sourcePdfPath,
                expectedSourceWitness: staleWitness,
                scratchRoot: tempDir,
                targets: [makeRenderTarget(1, 72)],
                brokerOwnerId: 'ocr:witness-pre',
                openRasterJob: host.openRasterJob,
                pageOpsWasmPath: FAKE_WASM_PATH,
                runPageOps: runPageOps as unknown as TRunDesktopPageOps,
                onUnprovenTermination: vi.fn(),
                log: vi.fn(),
                signal: new AbortController().signal,
            }),
        ).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'SOURCE_REPLACED' });
        expect(runPageOps).not.toHaveBeenCalled();
        expect(host.openRasterJob).not.toHaveBeenCalled();

        // Mid-render replacement fails fatally and removes staged Rust output.
        const initialWitness = await readFileIdentity(sourcePdfPath);
        let writtenOutputPath = '';
        const mutatingRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            writtenOutputPath = request.outputPath;
            const bytes = makeP6Bytes(72, 144);
            await writeFile(request.outputPath, bytes);
            await writeFile(sourcePdfPath, '%PDF-1.7\n%modified-mid-render\n%%EOF\n');
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 72,
                    height: 144,
                    compatibility: 'exact',
                    byteLength: bytes.byteLength,
                },
            } as never;
        });

        await expect(
            renderOcrPagesWithPdfRasterHost({
                sourcePdfPath,
                expectedSourceWitness: initialWitness,
                scratchRoot: tempDir,
                targets: [makeRenderTarget(1, 72)],
                brokerOwnerId: 'ocr:witness-mid',
                openRasterJob: host.openRasterJob,
                pageOpsWasmPath: FAKE_WASM_PATH,
                runPageOps: mutatingRunPageOps,
                onUnprovenTermination: vi.fn(),
                log: vi.fn(),
                signal: new AbortController().signal,
            }),
        ).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'SOURCE_REPLACED' });
        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(existsSync(writtenOutputPath)).toBe(false);
    });

    it('preserves JobBroker budgeting for enclosing brokerRun leases and standalone custom brokers', async () => {
        const witness = await readFileIdentity(sourcePdfPath);
        const target = makeRenderTarget(1, 72);

        // (a) Enclosing lease smaller than PageOps resident floor (128 MiB) declines Op 48 and falls back to host.
        const tightBroker = createTestBroker(512 * 1024 * 1024);
        const host = createMockHostOpener(tempDir);
        const skippedRunPageOps = vi.fn();
        await tightBroker.run(
            {
                ownerId: 'ocr:tight',
                kind: 'ocr-test-parent',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 32 * 1024 * 1024, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                const res = await renderOcrPagesWithPdfRasterHost({
                    sourcePdfPath,
                    expectedSourceWitness: witness,
                    scratchRoot: tempDir,
                    targets: [target],
                    brokerOwnerId: 'ocr:tight',
                    brokerRun,
                    openRasterJob: host.openRasterJob,
                    pageOpsWasmPath: FAKE_WASM_PATH,
                    runPageOps: skippedRunPageOps as unknown as TRunDesktopPageOps,
                    onUnprovenTermination: vi.fn(),
                    log: vi.fn(),
                    signal: new AbortController().signal,
                });
                expect(skippedRunPageOps).not.toHaveBeenCalled();
                expect(host.openRasterJob).toHaveBeenCalledTimes(1);
                expect(res.renderedPages).toHaveLength(1);
                await res.cleanupStagedOutputs!();
            },
        );

        // (b) Enclosing lease >= PageOps resident budget runs Op 48 under brokerRun without launching host.
        const roomyBroker = createTestBroker(1024 * 1024 * 1024);
        const roomyUnusedHost = createMockHostOpener(tempDir);
        await roomyBroker.run(
            {
                ownerId: 'ocr:roomy',
                kind: 'ocr-test-parent',
                priority: 'user',
                memoryAdmissionTimeoutMs: null,
                resources: { cpuTokens: 1, estimatedResidentBytes: 512 * 1024 * 1024, nativeProcesses: 0, ioWeight: 1 },
            },
            async (brokerRun) => {
                const enclosingRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request, options) => {
                    expect(options?.brokerRun?.lease).toBe(brokerRun.lease);
                    if (request.kind !== 'renderScanCleanupRaster') {
                        throw new Error(`Unexpected request: ${request.kind}`);
                    }
                    const bytes = makeP6Bytes(72, 144);
                    await writeFile(request.outputPath, bytes);
                    return {
                        written: true,
                        report: {
                            status: 'rendered',
                            format: 'ppm',
                            width: 72,
                            height: 144,
                            compatibility: 'exact',
                            byteLength: bytes.byteLength,
                        },
                    } as never;
                });
                const res = await renderOcrPagesWithPdfRasterHost({
                    sourcePdfPath,
                    expectedSourceWitness: witness,
                    scratchRoot: tempDir,
                    targets: [target],
                    brokerOwnerId: 'ocr:roomy',
                    brokerRun,
                    openRasterJob: roomyUnusedHost.openRasterJob,
                    pageOpsWasmPath: FAKE_WASM_PATH,
                    runPageOps: enclosingRunPageOps,
                    onUnprovenTermination: vi.fn(),
                    log: vi.fn(),
                    signal: new AbortController().signal,
                });
                expect(roomyUnusedHost.openRasterJob).not.toHaveBeenCalled();
                expect(res.renderedPages).toHaveLength(1);
                await res.cleanupStagedOutputs!();
            },
        );

        // (c) Standalone custom broker is charged with brokerOwnerId and PageOps resources on all-Rust render.
        const customBroker = createTestBroker(512 * 1024 * 1024);
        const brokerRunSpy = vi.spyOn(customBroker, 'run');
        const unusedHost = createMockHostOpener(tempDir);
        const runPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request, options) => {
            expect(options?.brokerRun?.broker).toBe(customBroker);
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            const bytes = makeP6Bytes(72, 144);
            await writeFile(request.outputPath, bytes);
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 72,
                    height: 144,
                    compatibility: 'exact',
                    byteLength: bytes.byteLength,
                },
            } as never;
        });

        const standaloneResult = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [target],
            brokerOwnerId: 'ocr:standalone-broker',
            broker: customBroker,
            openRasterJob: unusedHost.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(unusedHost.openRasterJob).not.toHaveBeenCalled();
        expect(brokerRunSpy).toHaveBeenCalledWith(
            expect.objectContaining({
                ownerId: 'ocr:standalone-broker',
                kind: 'pdf-page-ops',
                admissionClass: 'leaf',
            }),
            expect.any(Function),
        );
        expect(standaloneResult.renderedPages).toHaveLength(1);
        await standaloneResult.cleanupStagedOutputs!();
    });

    it('preserves RASTER_TOO_LARGE, SCRATCH_BUDGET_EXCEEDED, and ENOSPC refusals without launching hidden PDF.js', async () => {
        const witness = await readFileIdentity(sourcePdfPath);
        const host = createMockHostOpener(tempDir);
        const runPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true } as never;
            }
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            const bytes = makeP6Bytes(72, 144);
            await writeFile(request.outputPath, bytes);
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 72,
                    height: 144,
                    compatibility: 'exact',
                    byteLength: bytes.byteLength,
                },
            } as never;
        });

        // (a) Oversized target (> 45 MP) fails directly with RASTER_TOO_LARGE and never opens host.
        const oversizedPlan: IOcrPdfRasterHostPagePlan = {
            dpi: 300,
            box: { xPoints: 0, yPoints: 0, widthPoints: 2400, heightPoints: 2400 },
            rotation: 0,
            userUnit: 1,
            widthPx: 10_000,
            heightPx: 10_000,
            pnmBytes: computePnmByteLength(10_000, 10_000, 3).totalBytes,
            requiresRemoveCrop: false,
        };
        const oversizedRes = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [{ kind: 'render', pageNumber: 1, hostPlan: oversizedPlan }],
            brokerOwnerId: 'ocr:oversized',
            openRasterJob: host.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(oversizedRes.renderedPages).toEqual([]);
        expect(oversizedRes.failedPages).toEqual([expect.objectContaining({ pageNumber: 1, code: 'RASTER_TOO_LARGE' })]);

        // (b) Tight maxScratchBytes admits page 1 and refuses page 2 with SCRATCH_BUDGET_EXCEEDED without host launch.
        const pageBytes = computePnmByteLength(72, 144, 3).totalBytes;
        const tightScratchRes = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [makeRenderTarget(1, 72), makeRenderTarget(2, 72)],
            brokerOwnerId: 'ocr:scratch',
            maxScratchBytes: estimatePdfRasterScratchBytes(pageBytes, 0),
            openRasterJob: host.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(tightScratchRes.renderedPages.map((page) => page.pageNumber)).toEqual([1]);
        expect(tightScratchRes.failedPages).toEqual([expect.objectContaining({ pageNumber: 2, code: 'SCRATCH_BUDGET_EXCEEDED' })]);
        await tightScratchRes.cleanupStagedOutputs!();

        // (c) Mid-batch ENOSPC preserves verified page 1, records page 2 SCRATCH_BUDGET_EXCEEDED, and leaves page 3 unrendered.
        const enospcRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true } as never;
            }
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            if (request.instructions.pageNumber === 2) {
                throw new PdfPageOpsNativeError('io', 'write failed: ENOSPC');
            }
            const bytes = makeP6Bytes(72, 144);
            await writeFile(request.outputPath, bytes);
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 72,
                    height: 144,
                    compatibility: 'exact',
                    byteLength: bytes.byteLength,
                },
            } as never;
        });
        const enospcRes = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [makeRenderTarget(1, 72), makeRenderTarget(2, 72), makeRenderTarget(3, 72)],
            brokerOwnerId: 'ocr:enospc',
            openRasterJob: host.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps: enospcRunPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(enospcRes.renderedPages.map((page) => page.pageNumber)).toEqual([1]);
        expect(enospcRes.failedPages).toEqual([expect.objectContaining({ pageNumber: 2, code: 'SCRATCH_BUDGET_EXCEEDED' })]);
        await enospcRes.cleanupStagedOutputs!();
    });

    it('propagates cancellation and K1 unproven termination immediately without launching hidden PDF.js', async () => {
        const witness = await readFileIdentity(sourcePdfPath);
        const host = createMockHostOpener(tempDir);

        // (a) Abort during page 2 removes page 1 staged file, closes session, and rejects with AbortError.
        const controller = new AbortController();
        let page1Path = '';
        let closedSession = false;
        const abortRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind === 'closeScanCleanupSession') {
                closedSession = true;
                return { closed: true } as never;
            }
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            if (request.instructions.pageNumber === 1) {
                page1Path = request.outputPath;
                const bytes = makeP6Bytes(72, 144);
                await writeFile(request.outputPath, bytes);
                return {
                    written: true,
                    report: {
                        status: 'rendered',
                        format: 'ppm',
                        width: 72,
                        height: 144,
                        compatibility: 'exact',
                        byteLength: bytes.byteLength,
                    },
                } as never;
            }
            controller.abort(new DOMException('Canceled during Op 48', 'AbortError'));
            throw new DOMException('Canceled during Op 48', 'AbortError');
        });

        await expect(
            renderOcrPagesWithPdfRasterHost({
                sourcePdfPath,
                expectedSourceWitness: witness,
                scratchRoot: tempDir,
                targets: [makeRenderTarget(1, 72), makeRenderTarget(2, 72)],
                brokerOwnerId: 'ocr:abort',
                openRasterJob: host.openRasterJob,
                pageOpsWasmPath: FAKE_WASM_PATH,
                runPageOps: abortRunPageOps,
                onUnprovenTermination: vi.fn(),
                log: vi.fn(),
                signal: controller.signal,
            }),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(closedSession).toBe(true);
        expect(existsSync(page1Path)).toBe(false);

        // (b) K1 unproven termination notifies onUnprovenTermination, keeps staged scratch intact, and never opens host.
        const onUnprovenTermination = vi.fn();
        let unprovenStagedPath = '';
        const unprovenError = markUnprovenNativeTermination(new Error('PageOps worker PID still alive'), 'PageOps worker PID still alive');
        const unprovenRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            unprovenStagedPath = request.outputPath;
            await writeFile(request.outputPath, makeP6Bytes(72, 144));
            if (request.instructions.pageNumber === 2) {
                throw unprovenError;
            }
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 72,
                    height: 144,
                    compatibility: 'exact',
                    byteLength: computePnmByteLength(72, 144, 3).totalBytes,
                },
            } as never;
        });

        let caught: unknown;
        try {
            await renderOcrPagesWithPdfRasterHost({
                sourcePdfPath,
                expectedSourceWitness: witness,
                scratchRoot: tempDir,
                targets: [makeRenderTarget(1, 72), makeRenderTarget(2, 72)],
                brokerOwnerId: 'ocr:unproven',
                openRasterJob: host.openRasterJob,
                pageOpsWasmPath: FAKE_WASM_PATH,
                runPageOps: unprovenRunPageOps,
                onUnprovenTermination,
                log: vi.fn(),
                signal: new AbortController().signal,
            });
        } catch (error) {
            caught = error;
        }
        expect(caught).toBe(unprovenError);
        expect(getUnprovenNativeTerminationDetail(caught)).toContain('PageOps worker PID still alive');
        expect(onUnprovenTermination).toHaveBeenCalledWith(unprovenError);
        expect(host.openRasterJob).not.toHaveBeenCalled();
        expect(existsSync(unprovenStagedPath)).toBe(true);
    });

    it('preserves verified Rust pages on host open refusal, cleans up Rust scratch on fatal host failure, and stops batch Op 48 on encrypted PDFs', async () => {
        const witness = await readFileIdentity(sourcePdfPath);

        // (a) Mixed batch: page 1 renders in Rust, page 2 falls back to host, host open throws STAGING_DISK_BUDGET -> page 1 preserved.
        const diskRefusalHost = createMockHostOpener(tempDir, {
            onOpen: () => {
                throw new PdfRasterHostError('open', 'STAGING_DISK_BUDGET', 'Host staging contention');
            },
        });
        const mixedRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true } as never;
            }
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            if (request.instructions.pageNumber === 1) {
                const bytes = makeP6Bytes(72, 144);
                await writeFile(request.outputPath, bytes);
                return {
                    written: true,
                    report: {
                        status: 'rendered',
                        format: 'ppm',
                        width: 72,
                        height: 144,
                        compatibility: 'exact',
                        byteLength: bytes.byteLength,
                    },
                } as never;
            }
            return { written: false, report: { status: 'unsupported', reason: 'vector content' } } as never;
        });

        const preserved = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [makeRenderTarget(1, 72), makeRenderTarget(2, 72)],
            brokerOwnerId: 'ocr:mixed-disk-refusal',
            openRasterJob: diskRefusalHost.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps: mixedRunPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(preserved.renderedPages.map((p) => p.pageNumber)).toEqual([1]);
        expect(preserved.failedPages).toEqual([expect.objectContaining({ pageNumber: 2, code: 'STAGING_DISK_BUDGET' })]);
        expect(existsSync(preserved.renderedPages[0]!.outputPath)).toBe(true);
        await preserved.cleanupStagedOutputs!();
        expect(existsSync(preserved.renderedPages[0]!.outputPath)).toBe(false);

        // (b) Mixed batch: fatal host error cleans up already-staged Rust file before rethrowing.
        let stagedPage1Path = '';
        const fatalHost = createMockHostOpener(tempDir, {
            onOpen: () => {
                throw new PdfRasterHostError('open', 'DEADLINE_EXCEEDED', 'Host open timed out');
            },
        });
        await expect(
            renderOcrPagesWithPdfRasterHost({
                sourcePdfPath,
                expectedSourceWitness: witness,
                scratchRoot: tempDir,
                targets: [makeRenderTarget(1, 72), makeRenderTarget(2, 72)],
                brokerOwnerId: 'ocr:mixed-fatal',
                openRasterJob: fatalHost.openRasterJob,
                pageOpsWasmPath: FAKE_WASM_PATH,
                runPageOps: vi.fn(async (_wasmPath, request) => {
                    if (request.kind === 'closeScanCleanupSession') {
                        return { closed: true } as never;
                    }
                    if (request.kind === 'renderScanCleanupRaster' && request.instructions.pageNumber === 1) {
                        stagedPage1Path = request.outputPath;
                        const bytes = makeP6Bytes(72, 144);
                        await writeFile(request.outputPath, bytes);
                        return {
                            written: true,
                            report: {
                                status: 'rendered',
                                format: 'ppm',
                                width: 72,
                                height: 144,
                                compatibility: 'exact',
                                byteLength: bytes.byteLength,
                            },
                        } as never;
                    }
                    return { written: false, report: { status: 'unsupported', reason: 'vector content' } } as never;
                }) as TRunDesktopPageOps,
                onUnprovenTermination: vi.fn(),
                log: vi.fn(),
                signal: new AbortController().signal,
            }),
        ).rejects.toMatchObject({ name: 'PdfRasterHostError', code: 'DEADLINE_EXCEEDED' });
        expect(existsSync(stagedPage1Path)).toBe(false);

        // (c) Document-wide encrypted error stops trying Op 48 after page 1 and falls back all 3 pages to host.
        const encryptedHost = createMockHostOpener(tempDir);
        let renderAttempts = 0;
        const encryptedRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind === 'closeScanCleanupSession') {
                return { closed: true } as never;
            }
            renderAttempts += 1;
            throw new PdfPageOpsNativeError('encrypted', 'Document is encrypted');
        });
        const encryptedRes = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [makeRenderTarget(1, 72), makeRenderTarget(2, 72), makeRenderTarget(3, 72)],
            brokerOwnerId: 'ocr:encrypted',
            openRasterJob: encryptedHost.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps: encryptedRunPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(renderAttempts).toBe(1);
        expect(encryptedHost.renderCalls.map((call) => call.page)).toEqual([1, 2, 3]);
        expect(encryptedRes.renderedPages.map((p) => p.pageNumber)).toEqual([1, 2, 3]);
        await encryptedRes.cleanupStagedOutputs!();

        // (d) Corrupt P6 header written by Op 48 is rejected, deleted, and falls back to host.
        let corruptPath = '';
        const corruptHost = createMockHostOpener(tempDir);
        const expectedTotalBytes = computePnmByteLength(72, 144, 3).totalBytes;
        const corruptRunPageOps: TRunDesktopPageOps = vi.fn(async (_wasmPath, request) => {
            if (request.kind !== 'renderScanCleanupRaster') {
                throw new Error(`Unexpected request: ${request.kind}`);
            }
            corruptPath = request.outputPath;
            await writeFile(request.outputPath, new Uint8Array(expectedTotalBytes).fill(0x58));
            return {
                written: true,
                report: {
                    status: 'rendered',
                    format: 'ppm',
                    width: 72,
                    height: 144,
                    compatibility: 'exact',
                    byteLength: expectedTotalBytes,
                },
            } as never;
        });
        const corruptRes = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [makeRenderTarget(1, 72)],
            brokerOwnerId: 'ocr:corrupt-p6',
            openRasterJob: corruptHost.openRasterJob,
            pageOpsWasmPath: FAKE_WASM_PATH,
            runPageOps: corruptRunPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(existsSync(corruptPath)).toBe(false);
        expect(corruptHost.openRasterJob).toHaveBeenCalledTimes(1);
        expect(corruptRes.renderedPages.map((p) => p.pageNumber)).toEqual([1]);
        await corruptRes.cleanupStagedOutputs!();
    });
});

/** Adds a full-page RGB scan image XObject to a PDFDocument page (flate-compressed, exact Op 48 paint). */
function addExactRgbScanPage(
    doc: PDFDocument,
    options: {
        widthPt: number;
        heightPt: number;
        imageWidthPx: number;
        imageHeightPx: number;
        rgbPixels: Uint8Array;
        rotation?: 0 | 90 | 180 | 270;
        ctm?: string;
        cropBox?: [number, number, number, number];
        addAnnotation?: boolean;
    },
) {
    const page = doc.addPage([options.widthPt, options.heightPt]);
    if (options.rotation) {
        page.setRotation(degrees(options.rotation));
    }
    if (options.cropBox) {
        page.setCropBox(
            options.cropBox[0],
            options.cropBox[1],
            options.cropBox[2] - options.cropBox[0],
            options.cropBox[3] - options.cropBox[1],
        );
    }
    const compressed = deflateSync(Buffer.from(options.rgbPixels));
    const imageDict = doc.context.obj({
        Type: PDFName.of('XObject'),
        Subtype: PDFName.of('Image'),
        Width: PDFNumber.of(options.imageWidthPx),
        Height: PDFNumber.of(options.imageHeightPx),
        ColorSpace: PDFName.of('DeviceRGB'),
        BitsPerComponent: PDFNumber.of(8),
        Filter: PDFName.of('FlateDecode'),
        Length: PDFNumber.of(compressed.byteLength),
    });
    const imageRef = doc.context.register(PDFRawStream.of(imageDict, compressed));
    page.node.set(
        PDFName.of('Resources'),
        doc.context.obj({
            XObject: { Im0: imageRef },
        }),
    );
    const ctm = options.ctm ?? `${options.widthPt} 0 0 ${options.heightPt} 0 0`;
    const content = `q ${ctm} cm /Im0 Do Q\n`;
    const contentStream = doc.context.flateStream(content);
    page.node.set(PDFName.of('Contents'), doc.context.register(contentStream));

    if (options.addAnnotation) {
        const annotRef = doc.context.register(
            doc.context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Highlight'),
                Rect: [10, 10, 40, 20],
            }),
        );
        page.node.set(PDFName.of('Annots'), doc.context.obj([annotRef]));
    }
}

describe.runIf(existsSync(REAL_WASM_PATH))('Real Rust Op 48 WASM OCR raster execution', () => {
    let tempDir = '';
    let scanPdfPath = '';
    const wasmModule = existsSync(REAL_WASM_PATH) ? new WebAssembly.Module(readFileSync(REAL_WASM_PATH)) : null;

    beforeEach(async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-ocr-rust-wasm-'));
        scanPdfPath = join(tempDir, 'real-scan.pdf');

        const doc = await PDFDocument.create();
        const widthPx = 144;
        const heightPx = 108;

        // Page 1: Solid red-ish top half, blue-ish bottom half at 72 DPI (144x108).
        const p1Pixels = new Uint8Array(widthPx * heightPx * 3);
        for (let y = 0; y < heightPx; y += 1) {
            for (let x = 0; x < widthPx; x += 1) {
                const offset = (y * widthPx + x) * 3;
                if (y < heightPx / 2) {
                    p1Pixels[offset] = 220;
                    p1Pixels[offset + 1] = 30;
                    p1Pixels[offset + 2] = 40;
                } else {
                    p1Pixels[offset] = 20;
                    p1Pixels[offset + 1] = 60;
                    p1Pixels[offset + 2] = 230;
                }
            }
        }
        addExactRgbScanPage(doc, {
            widthPt: 144,
            heightPt: 108,
            imageWidthPx: widthPx,
            imageHeightPx: heightPx,
            rgbPixels: p1Pixels,
        });

        // Page 2: /Rotate 90 with upright device-aligned scan image (108x144 image painted with 90° CCW CTM).
        // Under /Rotate 90, device transform is [0, s, s, 0, 0, 0]; placement [0, 108, -144, 0, 144, 0]
        // composes to a positive axis-aligned 108x144 grid.
        const p2WidthPx = 108;
        const p2HeightPx = 144;
        const p2Pixels = new Uint8Array(p2WidthPx * p2HeightPx * 3);
        for (let y = 0; y < p2HeightPx; y += 1) {
            for (let x = 0; x < p2WidthPx; x += 1) {
                const offset = (y * p2WidthPx + x) * 3;
                if (x < p2WidthPx / 2) {
                    p2Pixels[offset] = 15;
                    p2Pixels[offset + 1] = 180;
                    p2Pixels[offset + 2] = 60;
                } else {
                    p2Pixels[offset] = 240;
                    p2Pixels[offset + 1] = 190;
                    p2Pixels[offset + 2] = 10;
                }
            }
        }
        addExactRgbScanPage(doc, {
            widthPt: 144,
            heightPt: 108,
            imageWidthPx: p2WidthPx,
            imageHeightPx: p2HeightPx,
            rgbPixels: p2Pixels,
            rotation: 90,
            ctm: '0 108 -144 0 144 0',
        });

        // Page 3: Inset CropBox [18, 18, 126, 90] -> 108x72 cropBox, 144x108 mediaBox.
        addExactRgbScanPage(doc, {
            widthPt: 144,
            heightPt: 108,
            imageWidthPx: widthPx,
            imageHeightPx: heightPx,
            rgbPixels: p1Pixels,
            cropBox: [18, 18, 126, 90],
        });

        // Page 4: Scanned image WITH annotation -> must decline under includeAnnotations: true.
        addExactRgbScanPage(doc, {
            widthPt: 144,
            heightPt: 108,
            imageWidthPx: widthPx,
            imageHeightPx: heightPx,
            rgbPixels: p1Pixels,
            addAnnotation: true,
        });

        // Page 5: Vector text page -> must decline as unsupported and fall back to PDF.js.
        const vectorPage = doc.addPage([144, 108]);
        const font = await doc.embedFont(StandardFonts.Helvetica);
        vectorPage.drawText('Vector OCR page', { x: 12, y: 50, size: 12, font });

        await writeFile(scanPdfPath, await doc.save());
    });

    afterEach(async () => {
        if (tempDir) {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it('renders exact scanned, rotated, cropped, and MediaBox pages via real Rust Op 48 without PDF.js, and falls back annotated and vector pages', async () => {
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule!);
        const runPageOps: TRunDesktopPageOps = async (_wasmPath, request) => executeDesktopPageOpsRequest(wasmRunner, request) as never;
        const witness = await readFileIdentity(scanPdfPath);

        // 1. All-Rust batch: pages 1 (standard), 2 (rotated 90°), 3 (cropped) -> zero PDF.js launches!
        const allRustHost = createMockHostOpener(tempDir);
        const allRustTargets: TOcrHostRasterTarget[] = [
            makeRenderTarget(1, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 }),
            makeRenderTarget(2, 72, {
                widthPoints: 144,
                heightPoints: 108,
                mediaWidthPoints: 144,
                mediaHeightPoints: 108,
                rotation: 90,
            }),
            makeRenderTarget(3, 72, {
                xPoints: 18,
                yPoints: 18,
                widthPoints: 108,
                heightPoints: 72,
                mediaXPoints: 0,
                mediaYPoints: 0,
                mediaWidthPoints: 144,
                mediaHeightPoints: 108,
                cropXPoints: 18,
                cropYPoints: 18,
                cropWidthPoints: 108,
                cropHeightPoints: 72,
            }),
        ];

        const logs: unknown[] = [];
        const allRustResult = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath: scanPdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: allRustTargets,
            brokerOwnerId: 'ocr:real-wasm-all-rust',
            openRasterJob: allRustHost.openRasterJob,
            pageOpsWasmPath: REAL_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: (level, msg, data) => logs.push({ level, msg, data }),
            signal: new AbortController().signal,
        });

        expect(logs).toEqual([]);
        expect(allRustHost.openRasterJob).not.toHaveBeenCalled();
        expect(allRustResult.failedPages).toEqual([]);
        expect(allRustResult.renderedPages.map(({ pageNumber, width, height }) => ({ pageNumber, width, height }))).toEqual([
            { pageNumber: 1, width: 144, height: 108 },
            { pageNumber: 2, width: 108, height: 144 },
            { pageNumber: 3, width: 108, height: 72 },
        ]);

        // Verify actual P6 RGB pixel fidelity for upright page 1 and 90°-rotated page 2.
        const p1Bytes = await readFile(allRustResult.renderedPages[0]!.outputPath);
        const p1Header = parsePnmHeader(p1Bytes)!;
        expect(p1Header).toMatchObject({ format: 'P6', width: 144, height: 108 });
        // Top-left pixel of page 1 is red (220, 30, 40); bottom-left is blue (20, 60, 230).
        expect([...p1Bytes.subarray(p1Header.headerBytes, p1Header.headerBytes + 3)]).toEqual([220, 30, 40]);
        const p1BottomOffset = p1Header.headerBytes + 107 * 144 * 3;
        expect([...p1Bytes.subarray(p1BottomOffset, p1BottomOffset + 3)]).toEqual([20, 60, 230]);

        const p2Bytes = await readFile(allRustResult.renderedPages[1]!.outputPath);
        const p2Header = parsePnmHeader(p2Bytes)!;
        expect(p2Header).toMatchObject({ format: 'P6', width: 108, height: 144 });
        // Rotated 90° page renders upright 108x144: left half green (15, 180, 60), right half gold (240, 190, 10).
        expect([...p2Bytes.subarray(p2Header.headerBytes, p2Header.headerBytes + 3)]).toEqual([15, 180, 60]);
        const p2RightOffset = p2Header.headerBytes + 107 * 3;
        expect([...p2Bytes.subarray(p2RightOffset, p2RightOffset + 3)]).toEqual([240, 190, 10]);

        await allRustResult.cleanupStagedOutputs!();

        // 2. Off-crop MediaBox on page 3 renders full 144x108 MediaBox via Op 48 without PDF.js.
        const mediaBoxTarget = makeRenderTarget(3, 72, {
            renderBox: 'mediabox',
            widthPoints: 144,
            heightPoints: 108,
            mediaWidthPoints: 144,
            mediaHeightPoints: 108,
            cropXPoints: 18,
            cropYPoints: 18,
            cropWidthPoints: 108,
            cropHeightPoints: 72,
        });
        expect(mediaBoxTarget.hostPlan.requiresRemoveCrop).toBe(true);
        const mediaBoxResult = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath: scanPdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [mediaBoxTarget],
            brokerOwnerId: 'ocr:real-wasm-mediabox',
            openRasterJob: allRustHost.openRasterJob,
            pageOpsWasmPath: REAL_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(allRustHost.openRasterJob).not.toHaveBeenCalled();
        expect(mediaBoxResult.renderedPages).toEqual([expect.objectContaining({ pageNumber: 3, width: 144, height: 108 })]);
        await mediaBoxResult.cleanupStagedOutputs!();

        // 3. Mixed batch with page 1 (exact scan), page 4 (annotated scan), page 5 (vector text):
        //    only pages 4 and 5 fall back to hidden PDF.js!
        const mixedHost = createMockHostOpener(tempDir);
        const mixedResult = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath: scanPdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [
                makeRenderTarget(1, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 }),
                makeRenderTarget(4, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 }),
                makeRenderTarget(5, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 }),
            ],
            brokerOwnerId: 'ocr:real-wasm-mixed',
            openRasterJob: mixedHost.openRasterJob,
            pageOpsWasmPath: REAL_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(mixedHost.openRasterJob).toHaveBeenCalledTimes(1);
        expect(mixedHost.renderCalls.map((call) => call.page)).toEqual([4, 5]);
        expect(mixedResult.renderedPages.map((page) => page.pageNumber)).toEqual([1, 4, 5]);
        expect(mixedResult.failedPages).toEqual([]);
        await mixedResult.cleanupStagedOutputs!();
        expect(mixedHost.cleanupCount).toBe(1);
    });

    it('renders annotated, vector, and JPEG scan pages via in-worker evb-pdf-tile P6 without launching BrowserWindow fallback', async () => {
        const tileWasmPath = resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm');
        if (!existsSync(tileWasmPath)) {
            return;
        }
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule!);
        const seenKinds: string[] = [];
        const runPageOps: TRunDesktopPageOps = async (_wasmPath, request) => {
            seenKinds.push(request.kind);
            return executeDesktopPageOpsRequest(wasmRunner, request, { tileWasmPath }) as never;
        };
        const witness = await readFileIdentity(scanPdfPath);
        const unusedHost = createMockHostOpener(tempDir);

        // Page 1 (exact scan -> Op 48), Page 4 (annotated scan -> tile P6), Page 5 (vector text -> tile P6).
        const result = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath: scanPdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [
                makeRenderTarget(1, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 }),
                makeRenderTarget(4, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 }),
                makeRenderTarget(5, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 }),
            ],
            brokerOwnerId: 'ocr:real-wasm-tile-ppm',
            openRasterJob: unusedHost.openRasterJob,
            useWorkerTileRaster: true,
            pageOpsWasmPath: REAL_WASM_PATH,
            runPageOps,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });

        expect(unusedHost.openRasterJob).not.toHaveBeenCalled();
        expect(seenKinds).toContain('renderPdfPageTilePpm');
        expect(result.failedPages).toEqual([]);
        expect(result.renderedPages.map(({ pageNumber, width, height }) => ({ pageNumber, width, height }))).toEqual([
            { pageNumber: 1, width: 144, height: 108 },
            { pageNumber: 4, width: 144, height: 108 },
            { pageNumber: 5, width: 144, height: 108 },
        ]);
        for (const page of result.renderedPages) {
            const bytes = await readFile(page.outputPath);
            const header = parsePnmHeader(bytes)!;
            expect(header).toMatchObject({ format: 'P6', width: 144, height: 108 });
            expect(bytes.byteLength).toBe(computePnmByteLength(144, 108, 3).totalBytes);
        }
        await result.cleanupStagedOutputs!();
    });

    it('runs pure-WASM Rust rasterization concurrently without blocking on the BrowserWindow serialization queue', async () => {
        const witness = await readFileIdentity(scanPdfPath);
        let releaseHostOpen!: () => void;
        const hostOpenStarted = new Promise<void>((resolve) => {
            releaseHostOpen = resolve;
        });
        let allowHostFinish!: () => void;
        const hostGate = new Promise<void>((resolve) => {
            allowHostFinish = resolve;
        });

        const slowHost = createMockHostOpener(tempDir, {
            onOpen: async () => {
                releaseHostOpen();
                await hostGate;
            },
        });

        // Start a BrowserWindow fallback batch (pageOpsWasmPath: null) that holds the BrowserWindow queue.
        const slowFallbackPromise = renderOcrPagesWithPdfRasterHost({
            sourcePdfPath: scanPdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [makeRenderTarget(1, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 })],
            brokerOwnerId: 'ocr:slow-host-queue',
            openRasterJob: slowHost.openRasterJob,
            pageOpsWasmPath: null,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });

        await hostOpenStarted;

        // While the BrowserWindow queue is held, a pure-WASM tile/Op48 batch completes immediately!
        const wasmRunner = createPdfPageOpsWasmRunner(wasmModule!);
        const tileWasmPath = resolve(process.cwd(), 'public/wasm/evb-pdf-tile.wasm');
        const fastRustResult = await renderOcrPagesWithPdfRasterHost({
            sourcePdfPath: scanPdfPath,
            expectedSourceWitness: witness,
            scratchRoot: tempDir,
            targets: [makeRenderTarget(1, 72, { widthPoints: 144, heightPoints: 108, mediaWidthPoints: 144, mediaHeightPoints: 108 })],
            brokerOwnerId: 'ocr:parallel-wasm',
            pageOpsWasmPath: REAL_WASM_PATH,
            useWorkerTileRaster: true,
            runPageOps: async (_wasmPath, request) => executeDesktopPageOpsRequest(wasmRunner, request, { tileWasmPath }) as never,
            onUnprovenTermination: vi.fn(),
            log: vi.fn(),
            signal: new AbortController().signal,
        });
        expect(fastRustResult.renderedPages).toHaveLength(1);
        await fastRustResult.cleanupStagedOutputs!();

        allowHostFinish();
        const slowResult = await slowFallbackPromise;
        expect(slowResult.renderedPages).toHaveLength(1);
        await slowResult.cleanupStagedOutputs!();
    });
});
