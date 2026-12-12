import {createHash} from 'node:crypto';
import {spawn, type ChildProcess} from 'node:child_process';
import {EventEmitter} from 'node:events';
import {constants as fsConstants, existsSync} from 'node:fs';
import {access, mkdir, mkdtemp, readFile, rm, stat, writeFile} from 'node:fs/promises';
import {basename, dirname, join, posix} from 'node:path';
import {fileURLToPath} from 'node:url';
import {tmpdir} from 'node:os';
import {createCanvas} from '@napi-rs/canvas';
import {decode as decodePng} from 'fast-png';
import {getDocument, type PDFDocumentLoadingTask, type PDFDocumentProxy} from 'pdfjs-dist/legacy/build/pdf.mjs';
import {
    findExternalExecutableOnPath,
    isBundledPopplerResourcePath,
    isExternalPdfOracleTool,
    resolveExternalPdfOracle,
} from './externalPdfOracle.mjs';
import type {IScanCleanupDetectionResult} from '@contracts/scan-cleanup/electronApiScanCleanup';
import {admitNativeWasmTool, type INativeWasmStandardExports} from '@contracts/admitNativeWasmTool';
import {getCheckedWasmMemoryView} from '@contracts/getCheckedWasmMemoryView';
import {PDF_IMAGE_COMBINE_HOST_ABI_VERSION, PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} from '@contracts/pdfImageCombineHostAbi';
import {createImageCombineHostBinder} from '@contracts/pdfImageCombineHostImports';
import {createScanCleanupRenderers} from '@evb/scan-cleanup/adapters/createScanCleanupRenderers';
import {parseScanCleanupCompactManifest} from '@evb/scan-cleanup/core/compactManifest';
import {SCAN_CLEANUP_MAX_BILEVEL_PIXELS, SCAN_CLEANUP_MAX_DIMENSION_PX} from '@evb/scan-cleanup/core/policy/effectiveOptions';
import {
    createPdfPageOpsWasmRunner,
    executeDesktopPageOpsRequest,
    loadPdfPageOpsWasmModule,
    resolvePdfPageOpsWasmPath,
    type IPdfPageOpsWasmRunner,
} from '@node-runtime/pdfPageOpsWasmRunner';
import {buildQpdfCommandArgs} from '@pdf-core/qpdfCommands';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';
import {
    getScanCleanupEngineIdentitySync,
    resolveScanCleanupSingleWasmPath,
    resolveScanCleanupThreadsWasmPath,
    runScanCleanupEngineManifest as runElectronScanCleanupEngineManifest,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import {
    setScanCleanupEngineLaneOpenerForTests,
    type TScanCleanupEngineLaneOpener,
} from '@electron/features/scan-cleanup/engine/scanCleanupEngineClient';
import {createScanCleanupEngineHostAdapter} from '@electron/features/scan-cleanup/engine/scanCleanupEngineHostAdapter';
import {
    createDesktopEngineHostController,
    type IDesktopEngineHostController,
    type IDesktopEngineUtilityProcess,
} from '@electron/utils/desktopEngineHostClient';
import {
    decodeDesktopEngineHostEvent,
    decodeDesktopEngineHostRequest,
    serializeDesktopEngineError,
    type IDesktopEngineGroupAdapter,
    type IDesktopEngineGroupLaneInstance,
    type TDesktopEngineHostEvent,
} from '@electron/utils/desktopEngineHostProtocol';
import type {
    IScanCleanupProcessResult,
    TScanCleanupRenderPage,
    TScanCleanupRunCommand,
    IScanCleanupRunCommandOptions,
    TScanCleanupRunPageOps,
    TScanCleanupRunQpdf,
} from '@evb/scan-cleanup/core/types';

class InProcessCliScanCleanupUtilityChild extends EventEmitter implements IDesktopEngineUtilityProcess {
    readonly pid = process.pid;
    private readonly lanes = new Map<number, {controller: IDesktopEngineGroupLaneInstance; exited: boolean}>();
    private exited = false;

    constructor(
        private readonly adapter: IDesktopEngineGroupAdapter,
        private readonly bundleDir: string,
    ) {
        super();
    }

    private emitEvent(event: TDesktopEngineHostEvent): void {
        if (this.exited) {
            return;
        }
        const decoded = decodeDesktopEngineHostEvent(event);
        if (!decoded) {
            throw new Error(`Invalid host event emitted by CLI scan-cleanup adapter: ${JSON.stringify(event)}`);
        }
        this.emit('message', decoded);
    }

    postMessage(rawRequest: unknown): void {
        if (this.exited) {
            return;
        }
        const request = decodeDesktopEngineHostRequest(rawRequest);
        if (!request) {
            throw new Error('Invalid host request sent to CLI scan-cleanup adapter');
        }
        switch (request.type) {
            case 'start': {
                const laneId = request.lane;
                const entry = {
                    controller: null as unknown as IDesktopEngineGroupLaneInstance,
                    exited: false,
                };
                try {
                    const instance = this.adapter.startLane({
                        family: 'scan-cleanup',
                        lane: laneId,
                        start: request.start,
                        hostDir: this.bundleDir,
                        resolveWorkerPath: (bundleId) => join(this.bundleDir, WORKER_BUNDLES_BY_ID[bundleId].fileName),
                        callbacks: {
                            emitReady: (details) => {
                                if (!entry.exited) {
                                    this.emitEvent({type: 'ready', lane: laneId, ...(details !== undefined ? {details} : {})});
                                }
                            },
                            emitReply: (message, opts) => {
                                if (!entry.exited) {
                                    this.emitEvent({
                                        type: 'reply',
                                        lane: laneId,
                                        ...(opts?.requestId !== undefined ? {requestId: opts.requestId} : {}),
                                        ...(opts?.progress !== undefined ? {progress: opts.progress} : {}),
                                        message,
                                    });
                                }
                            },
                            emitError: (error, opts) => {
                                if (!entry.exited) {
                                    this.emitEvent({
                                        type: 'error',
                                        lane: laneId,
                                        ...(opts?.requestId !== undefined ? {requestId: opts.requestId} : {}),
                                        error: serializeDesktopEngineError(error),
                                    });
                                }
                            },
                            emitExited: (code) => {
                                if (entry.exited) {
                                    return;
                                }
                                entry.exited = true;
                                this.lanes.delete(laneId);
                                this.emitEvent({type: 'exited', lane: laneId, code});
                            },
                        },
                    });
                    if (instance instanceof Promise) {
                        throw new Error('CLI scan-cleanup adapter startLane should return synchronously');
                    }
                    entry.controller = instance;
                    this.lanes.set(laneId, entry);
                } catch (error) {
                    this.emitEvent({type: 'error', lane: laneId, error: serializeDesktopEngineError(error)});
                    this.emitEvent({type: 'exited', lane: laneId, code: 1});
                }
                return;
            }
            case 'run': {
                const entry = this.lanes.get(request.lane);
                if (entry && !entry.exited) {
                    entry.controller.run(request.message, request.requestId !== undefined ? {requestId: request.requestId} : undefined);
                }
                return;
            }
            case 'cancel': {
                const entry = this.lanes.get(request.lane);
                if (entry && !entry.exited) {
                    entry.controller.cancel?.({
                        ...(request.requestId !== undefined ? {requestId: request.requestId} : {}),
                        ...(request.reason !== undefined ? {reason: request.reason} : {}),
                        ...(request.message !== undefined ? {message: request.message} : {}),
                    });
                }
                return;
            }
            case 'end': {
                const entry = this.lanes.get(request.lane);
                if (!entry) {
                    this.emitEvent({type: 'exited', lane: request.lane, code: 1});
                    return;
                }
                void entry.controller.terminate();
                return;
            }
            case 'shutdown': {
                const pending = Array.from(this.lanes.values(), (entry) => entry.controller.terminate());
                void Promise.allSettled(pending).finally(() => this.finishExit(0));
                return;
            }
        }
    }

    private finishExit(code: number): void {
        if (this.exited) {
            return;
        }
        this.exited = true;
        this.lanes.clear();
        this.emit('exit', code);
    }

    kill(): boolean {
        const pending = Array.from(this.lanes.values(), (entry) => entry.controller.terminate());
        void Promise.allSettled(pending).finally(() => this.finishExit(15));
        return true;
    }
}

let cliScanCleanupHostController: IDesktopEngineHostController | null = null;

function getCliScanCleanupHostController() {
    if (cliScanCleanupHostController !== null) {
        return cliScanCleanupHostController;
    }
    const bundleDir = join(dirname(fileURLToPath(import.meta.url)), '..', 'dist-electron');
    const adapter = createScanCleanupEngineHostAdapter();
    const controller = createDesktopEngineHostController({
        family: 'scan-cleanup',
        hostPath: join(bundleDir, WORKER_BUNDLES_BY_ID['desktop-engine-host'].fileName),
        fork() {
            const child = new InProcessCliScanCleanupUtilityChild(adapter, bundleDir);
            queueMicrotask(() => child.emit('spawn'));
            return child;
        },
    });
    cliScanCleanupHostController = controller;
    return controller;
}

/** Also used by the standalone OCR quality runner, which bundles its own copy of the engine client. */
export const openCliScanCleanupLane: TScanCleanupEngineLaneOpener = (start, options) =>
    getCliScanCleanupHostController().openLane(start, options);

/**
 * Node CLI wrapper for Scan Cleanup manifest execution. Explicitly installs an
 * in-process adapter host controller because standalone Node lacks
 * `electron.utilityProcess`.
 */
export const runScanCleanupEngineManifest: typeof runElectronScanCleanupEngineManifest = (...args) => {
    setScanCleanupEngineLaneOpenerForTests(openCliScanCleanupLane);
    return runElectronScanCleanupEngineManifest(...args);
};

export interface IScanCleanupCompactDetectionVerdict {
    pageNumber: number;
    classification: IScanCleanupDetectionResult['classification'];
    confidence: number;
    cutterXPx: number | null;
    tier1Verdict: IScanCleanupDetectionResult['tier1Verdict'];
    reconciled: boolean;
    clusterAgreement: number;
    documentPrior: IScanCleanupDetectionResult['documentPrior'];
    splitDiagnostics?: IScanCleanupDetectionResult['splitDiagnostics'];
}

export function compactScanCleanupDetectionVerdicts(
    results: readonly IScanCleanupDetectionResult[],
): IScanCleanupCompactDetectionVerdict[] {
    return results.map((result) => ({
        pageNumber: result.pageNumber,
        classification: result.classification,
        confidence: result.confidence,
        cutterXPx: result.cutterXPx,
        tier1Verdict: result.tier1Verdict,
        reconciled: result.reconciled,
        clusterAgreement: result.clusterAgreement,
        documentPrior: result.documentPrior,
        ...(result.splitDiagnostics === undefined ? {} : {splitDiagnostics: result.splitDiagnostics}),
    }));
}

/** Returns only raw PBM planes that the combiner may symbol-code. */
export function compactScanCleanupBilevelMaskPath(pageSpec: string) {
    const fields = pageSpec.split('\t');
    switch (fields[0]) {
        case 'image-bilevel':
        case 'mask':
            return fields.length === 4 ? fields[3] : undefined;
        case 'layered-jpeg':
            return fields.length === 6 ? fields[5] : undefined;
        case 'affine-masked-layered-jpeg':
            return fields.length === 13 || fields.length === 14 ? fields[6] : undefined;
        case undefined:
            return undefined;
        default:
            return undefined;
    }
}

export interface ICliRawMaskEvidence {
    outputOrdinal: number;
    relativePath: string;
}

export async function snapshotCliDiagnosticMasks(manifestPath: string, outputPages: readonly number[], evidenceDirectory: string) {
    const selected = new Set(outputPages);
    const pageSpecs = parseScanCleanupCompactManifest(await readFile(manifestPath, 'utf8'));
    await mkdir(join(evidenceDirectory, 'raw-masks'), {recursive: true});
    const evidence: ICliRawMaskEvidence[] = [];
    for (const [index, pageSpec] of pageSpecs.entries()) {
        const outputOrdinal = index + 1;
        if (!selected.has(outputOrdinal)) {
            continue;
        }
        const maskPath = compactScanCleanupBilevelMaskPath(pageSpec);
        if (maskPath === undefined) {
            continue;
        }
        const payload = await readFile(maskPath);
        if (payload[0] !== 0x50 || payload[1] !== 0x34) {
            continue;
        }
        // The evidence manifest is portable JSON, so its relative paths use
        // forward slashes on every platform.
        const relativePath = posix.join('raw-masks', `output-${String(outputOrdinal).padStart(4, '0')}.pbm`);
        await writeFile(join(evidenceDirectory, relativePath), payload);
        evidence.push({
            outputOrdinal,
            relativePath,
        });
    }
    const missing = outputPages.filter((page) => !evidence.some((item) => item.outputOrdinal === page));
    if (missing.length > 0) {
        throw new Error(`Diagnostic mask pages have no raw PBM plane: ${missing.join(', ')}`);
    }
    return evidence;
}

export function buildCliRawMaskEvidenceManifest(
    outputPdf: string,
    evidence: readonly ICliRawMaskEvidence[],
    reportPages: ReadonlyArray<{
        outputOrdinal: number;
        outputPageNumber: number;
        sourcePageNumber: number;
        half: string;
    }>,
) {
    const reportPageByOrdinal = new Map(reportPages.map((page) => [page.outputOrdinal, page]));
    return {
        schemaVersion: 1,
        outputPdf,
        pages: evidence.map((item) => {
            const page = reportPageByOrdinal.get(item.outputOrdinal);
            if (page === undefined) {
                throw new Error(`Diagnostic evidence cannot resolve output ordinal ${String(item.outputOrdinal)}`);
            }
            return {
                outputPage: page.outputPageNumber,
                sourcePage: page.sourcePageNumber,
                half: page.half,
                rawMaskPath: item.relativePath,
            };
        }),
    };
}

type TCliPdfCombineWasmPageKind = 'image' | 'mask' | 'layered' | 'layered-color';

interface ICliPdfCombineWasmInput {
    fileName: string;
    data: Uint8Array;
}

const CLI_PDF_COMBINE_WASM_PATH = join(
    dirname(fileURLToPath(import.meta.url)),
    '..',
    'public',
    'wasm',
    PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME,
);
const CLI_PDF_COMBINE_WASM_REQUEST_MAGIC = 'EPIC';
const CLI_PDF_COMBINE_WASM_VERSION_PAGE_SPECS = 4;
const CLI_PDF_COMBINE_WASM_PAGE_KIND_CODES: Record<TCliPdfCombineWasmPageKind, number> = {
    image: 1,
    mask: 2,
    layered: 3,
    'layered-color': 4,
};
const CLI_PDF_COMBINE_WASM_REQUEST_HEADER_BYTES = 4 + 6 * 4;
const CLI_PDF_COMBINE_WASM_PAGE_SPEC_HEADER_BYTES = 4 + 2 * 8 + 2 * 4;
const CLI_WASM_IMAGE_SAMPLE_LIMIT = 200_000;
let cliPdfCombineWasmExportsPromise: Promise<INativeWasmStandardExports | null> | null = null;

type TCliPdfCombineWasmPageInput =
    | {
          kind: 'image';
          imagePath: string;
      }
    | {
          kind: 'mask';
          imagePath: string;
      }
    | {
          kind: 'layered' | 'layered-color';
          backgroundPath: string;
          maskPath: string;
          foregroundColor?: readonly [number, number, number];
      };

export interface ICliPdfCombineWasmPage {
    heightPoints: number;
    input: TCliPdfCombineWasmPageInput;
    jpegQuality?: number;
    widthPoints: number;
}

function writeCliWasmU32(view: DataView, offset: number, value: number) {
    view.setUint32(offset, value, true);
    return offset + 4;
}

function writeCliWasmF64(view: DataView, offset: number, value: number) {
    view.setFloat64(offset, value, true);
    return offset + 8;
}

function cliWasmInputPaths(page: ICliPdfCombineWasmPage) {
    const input = page.input;
    if (input.kind === 'image' || input.kind === 'mask') {
        return [input.imagePath];
    }
    return [input.backgroundPath, input.maskPath];
}

function cliWasmPageKind(page: ICliPdfCombineWasmPage) {
    return page.input.kind;
}

async function loadCliPdfCombineWasm() {
    const pending =
        cliPdfCombineWasmExportsPromise ??
        (async () => {
            try {
                const bytes = await readFile(CLI_PDF_COMBINE_WASM_PATH);
                // The in-memory entry calls no host import; with no call bound, each would answer `invalid-request`.
                const instantiated = await WebAssembly.instantiate(bytes, createImageCombineHostBinder().imports);
                const exports = instantiated instanceof WebAssembly.Instance ? instantiated.exports : instantiated.instance.exports;
                const admitted = admitNativeWasmTool(exports, {
                    prefix: 'evb_pdf_image_combine',
                    runExport: 'build_pdf',
                    abiVersion: {export: 'evb_pdf_image_combine_host_abi_version', version: PDF_IMAGE_COMBINE_HOST_ABI_VERSION},
                });
                return admitted.ok ? admitted.tool : null;
            } catch {
                return null;
            }
        })();
    cliPdfCombineWasmExportsPromise = pending;
    const exports = await pending;
    if (exports === null && cliPdfCombineWasmExportsPromise === pending) {
        cliPdfCombineWasmExportsPromise = null;
    }
    return exports;
}

function cliWasmEncodedInput(path: string, data: Uint8Array) {
    return {
        fileName: basename(path),
        data,
    } satisfies ICliPdfCombineWasmInput;
}

function cliWasmPageInputs(page: ICliPdfCombineWasmPage, dataByPath: Map<string, Uint8Array>) {
    return cliWasmInputPaths(page).map((path) => cliWasmEncodedInput(path, dataByPath.get(path)!));
}

function buildCliWasmPageRequest(page: ICliPdfCombineWasmPage, inputs: ICliPdfCombineWasmInput[]) {
    const kind = cliWasmPageKind(page);
    const requestLength =
        CLI_PDF_COMBINE_WASM_REQUEST_HEADER_BYTES +
        CLI_PDF_COMBINE_WASM_PAGE_SPEC_HEADER_BYTES +
        inputs.reduce((total, input) => total + 8 + input.fileName.length + input.data.byteLength, 0) +
        (kind === 'layered-color' ? 12 : 0);
    const request = new Uint8Array(requestLength);
    const view = new DataView(request.buffer);
    let offset = 0;
    request.set(Buffer.from(CLI_PDF_COMBINE_WASM_REQUEST_MAGIC, 'ascii'), offset);
    offset += 4;
    offset = writeCliWasmU32(view, offset, CLI_PDF_COMBINE_WASM_VERSION_PAGE_SPECS);
    offset = writeCliWasmU32(view, offset, 0);
    offset = writeCliWasmU32(view, offset, 500);
    offset = writeCliWasmU32(view, offset, 80_000_000);
    offset = writeCliWasmU32(view, offset, 250);
    offset = writeCliWasmU32(view, offset, 1);
    offset = writeCliWasmU32(view, offset, CLI_PDF_COMBINE_WASM_PAGE_KIND_CODES[kind]);
    offset = writeCliWasmF64(view, offset, page.widthPoints);
    offset = writeCliWasmF64(view, offset, page.heightPoints);
    offset = writeCliWasmU32(view, offset, page.jpegQuality ?? 0);
    offset = writeCliWasmU32(view, offset, 0);
    for (const input of inputs) {
        const name = Buffer.from(input.fileName, 'utf8');
        offset = writeCliWasmU32(view, offset, name.byteLength);
        offset = writeCliWasmU32(view, offset, input.data.byteLength);
        request.set(name, offset);
        offset += name.byteLength;
        request.set(input.data, offset);
        offset += input.data.byteLength;
    }
    if (kind === 'layered-color') {
        const color = page.input.kind === 'layered-color' ? (page.input.foregroundColor ?? [0, 0, 0]) : [0, 0, 0];
        for (const channel of color) {
            offset = writeCliWasmU32(view, offset, channel);
        }
    }
    return request;
}

function readCliWasmBytes(exports: INativeWasmStandardExports, pointer: number, length: number) {
    return getCheckedWasmMemoryView(exports.memory, pointer, length, 'CLI PDF image combine WASM').slice();
}

async function normalizeCliWasmMask(
    inputPath: string,
    temporaryDirectory: string,
    magickBinary: string,
    pageIndex: number,
    options: IScanCleanupRunCommandOptions,
) {
    if (inputPath.toLowerCase().endsWith('.pbm')) {
        return inputPath;
    }
    const normalizedPath = join(temporaryDirectory, `wasm-mask-${String(pageIndex)}.pbm`);
    await runCliNativeToolCommand(
        magickBinary,
        [inputPath, '-colorspace', 'Gray', '-threshold', '50%', '-type', 'Bilevel', normalizedPath],
        options,
    );
    return normalizedPath;
}

interface ICliWasmImageTone {
    grayscale: boolean;
}

async function inspectCliWasmPngTone(inputPath: string): Promise<ICliWasmImageTone | null> {
    if (!inputPath.toLowerCase().endsWith('.png')) {
        return null;
    }
    const decoded = decodePng(await readFile(inputPath));
    const pixelCount = decoded.width * decoded.height;
    const stride = Math.max(1, Math.ceil(pixelCount / CLI_WASM_IMAGE_SAMPLE_LIMIT));
    let coloredPixels = 0;
    for (let pixel = 0; pixel < pixelCount; pixel += stride) {
        const offset = pixel * decoded.channels;
        if (
            decoded.channels >= 3 &&
            (decoded.data[offset] !== decoded.data[offset + 1] || decoded.data[offset] !== decoded.data[offset + 2])
        ) {
            coloredPixels += 1;
        }
    }
    const grayscale = coloredPixels === 0;
    return {grayscale};
}

async function normalizeCliWasmImage(
    inputPath: string,
    temporaryDirectory: string,
    magickBinary: string,
    pageIndex: number,
    options: IScanCleanupRunCommandOptions,
): Promise<{
    imagePath: string;
    kind: 'image' | 'mask';
}> {
    const tone = await inspectCliWasmPngTone(inputPath);
    if (tone?.grayscale === true) {
        const normalizedPath = join(temporaryDirectory, `wasm-image-${String(pageIndex)}.pgm`);
        await runCliNativeToolCommand(magickBinary, [inputPath, '-colorspace', 'Gray', '-depth', '8', normalizedPath], options);
        return {
            imagePath: normalizedPath,
            kind: 'image',
        };
    }
    if (tone !== null) {
        const normalizedPath = join(temporaryDirectory, `wasm-image-${String(pageIndex)}.ppm`);
        await runCliNativeToolCommand(magickBinary, [inputPath, '-depth', '8', normalizedPath], options);
        return {
            imagePath: normalizedPath,
            kind: 'image',
        };
    }
    return {
        imagePath: inputPath,
        kind: 'image',
    };
}

export async function writeCliWasmPdfPage(
    page: ICliPdfCombineWasmPage,
    outputPath: string,
    temporaryDirectory: string,
    magickBinary: string,
    pageIndex: number,
    options: IScanCleanupRunCommandOptions,
) {
    const exports = await loadCliPdfCombineWasm();
    if (exports === null) {
        return false;
    }
    const pageInput = page.input;
    const input =
        pageInput.kind === 'image'
            ? page.jpegQuality === undefined
                ? pageInput
                : await normalizeCliWasmImage(pageInput.imagePath, temporaryDirectory, magickBinary, pageIndex, options)
            : pageInput.kind === 'mask'
              ? {
                    ...pageInput,
                    imagePath: await normalizeCliWasmMask(pageInput.imagePath, temporaryDirectory, magickBinary, pageIndex, options),
                }
              : {
                    ...pageInput,
                    maskPath: await normalizeCliWasmMask(pageInput.maskPath, temporaryDirectory, magickBinary, pageIndex, options),
                };
    const normalizedPage: ICliPdfCombineWasmPage = {
        ...page,
        input,
    };
    const paths = cliWasmInputPaths(normalizedPage);
    const dataByPath = new Map<string, Uint8Array>();
    for (const path of paths) {
        dataByPath.set(path, await readFile(path));
    }
    const request = buildCliWasmPageRequest(normalizedPage, cliWasmPageInputs(normalizedPage, dataByPath));
    const pointer = exports.alloc(request.byteLength);
    if (pointer === 0) {
        throw new Error('CLI PDF image combine WASM allocation failed');
    }
    try {
        const requestMemory = getCheckedWasmMemoryView(
            exports.memory,
            pointer,
            request.byteLength,
            'CLI PDF image combine WASM allocation',
        );
        requestMemory.set(request);
        const resultCode = exports.run(pointer, request.byteLength);
        if (resultCode !== 0) {
            const errorPointer = exports.errorPtr();
            const errorLength = exports.errorLen();
            const error =
                errorLength === 0
                    ? `code ${String(resultCode)}`
                    : new TextDecoder().decode(readCliWasmBytes(exports, errorPointer, errorLength));
            throw new Error(`CLI PDF image combine WASM failed: ${error}`);
        }
        const outputLength = exports.outputLen();
        if (outputLength === 0) {
            throw new Error('CLI PDF image combine WASM returned an empty PDF');
        }
        await writeFile(outputPath, readCliWasmBytes(exports, exports.outputPtr(), outputLength));
        return true;
    } finally {
        exports.free(pointer, request.byteLength);
    }
}

function terminateCliChild(child: ChildProcess) {
    const pid = child.pid;
    if (typeof pid !== 'number' || pid < 1) {
        child.kill('SIGTERM');
        return;
    }
    try {
        if (process.platform === 'win32') {
            child.kill('SIGTERM');
        } else {
            process.kill(-pid, 'SIGTERM');
        }
    } catch {
        child.kill('SIGTERM');
    }
    setTimeout(() => {
        if (child.exitCode === null && child.signalCode === null) {
            try {
                if (process.platform === 'win32') {
                    child.kill('SIGKILL');
                } else {
                    process.kill(-pid, 'SIGKILL');
                }
            } catch {
                child.kill('SIGKILL');
            }
        }
    }, 1_500).unref();
}

const cliPageOpsRunners = new Map<string, Promise<IPdfPageOpsWasmRunner>>();

function getCliPageOpsRunner(wasmPath: string) {
    let runnerPromise = cliPageOpsRunners.get(wasmPath);
    if (!runnerPromise) {
        runnerPromise = readFile(wasmPath)
            .then((bytes) => createHash('sha256').update(bytes).digest('hex'))
            .then((sha256) => loadPdfPageOpsWasmModule(wasmPath, undefined, sha256))
            .then((mod) => createPdfPageOpsWasmRunner(mod));
        const pending = runnerPromise;
        void pending.catch(() => {
            if (cliPageOpsRunners.get(wasmPath) === pending) {
                cliPageOpsRunners.delete(wasmPath);
            }
        });
        cliPageOpsRunners.set(wasmPath, runnerPromise);
    }
    return runnerPromise;
}

/** The CLI's PageOps port: one typed request on an in-process runner for the PageOps WASM at `wasmPath`. */
export const runCliPageOps: TScanCleanupRunPageOps = async (wasmPath, request, options) => {
    options?.signal?.throwIfAborted();
    const runner = await getCliPageOpsRunner(wasmPath);
    options?.signal?.throwIfAborted();
    const result = executeDesktopPageOpsRequest(runner, request);
    options?.signal?.throwIfAborted();
    return result;
};

/** The CLI's qpdf port: the named command becomes argv for the OS qpdf at `qpdfBinary`. */
export const runCliQpdf: TScanCleanupRunQpdf = (qpdfBinary, command, options) =>
    runCliNativeToolCommand(
        qpdfBinary,
        buildQpdfCommandArgs(command, {input: (path) => path, output: 'outputPath' in command ? command.outputPath : ''}),
        options,
    );

export async function runCliNativeToolCommand(
    command: string,
    args: string[],
    options: IScanCleanupRunCommandOptions = {},
): Promise<IScanCleanupProcessResult> {
    if (options.signal?.aborted) {
        throw options.signal.reason;
    }
    return new Promise<IScanCleanupProcessResult>((resolve, reject) => {
        const child = spawn(command, args, {
            cwd: options.cwd,
            detached: process.platform !== 'win32',
            env: options.env ?? process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        let stdout = '';
        let stderr = '';
        let settled = false;
        let timedOut = false;
        const stdoutLimit = options.maxStdoutBytes ?? Number.POSITIVE_INFINITY;
        const stderrLimit = options.maxStderrBytes ?? 64 * 1024;
        const append = (current: string, chunk: string, limit: number) => {
            const next = `${current}${chunk}`;
            return next.length > limit ? next.slice(-limit) : next;
        };
        const cleanup = () => {
            if (timer !== undefined) {
                clearTimeout(timer);
            }
            options.signal?.removeEventListener('abort', onAbort);
        };
        const finish = (error: Error | null, result?: IScanCleanupProcessResult) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            if (error === null && result !== undefined) {
                resolve(result);
            } else {
                reject(error ?? new Error('Native command failed without a result'));
            }
        };
        const onAbort = () => {
            terminateCliChild(child);
        };
        child.stdout.setEncoding('utf8');
        child.stderr.setEncoding('utf8');
        child.stdout.on('data', (chunk: string) => {
            stdout = append(stdout, chunk, stdoutLimit);
            options.onStdout?.(chunk);
        });
        child.stderr.on('data', (chunk: string) => {
            stderr = append(stderr, chunk, stderrLimit);
        });
        child.once('error', (error) => finish(error));
        child.once('close', (code, signal) => {
            if (options.signal?.aborted) {
                finish(options.signal.reason instanceof Error ? options.signal.reason : new Error('Native command aborted'));
                return;
            }
            if (timedOut) {
                finish(new Error(`${options.commandLabel ?? command} timed out`));
                return;
            }
            const exitCode = code ?? -1;
            const allowedExitCodes = options.allowedExitCodes ?? [0];
            if (!allowedExitCodes.includes(exitCode)) {
                finish(
                    new Error(
                        `${options.commandLabel ?? command} exited with code ${String(exitCode)}${
                            signal === null ? '' : ` (${signal})`
                        }: ${stderr.trim()}`,
                    ),
                );
                return;
            }
            if (options.rejectOnStdoutTruncation && stdout.length >= stdoutLimit) {
                finish(new Error(`${options.commandLabel ?? command} stdout exceeded its limit`));
                return;
            }
            finish(null, {
                exitCode,
                stdout,
                stderr,
            });
        });
        const timer =
            options.timeoutMs === undefined
                ? undefined
                : setTimeout(() => {
                      timedOut = true;
                      terminateCliChild(child);
                  }, options.timeoutMs);
        options.signal?.addEventListener('abort', onAbort, {once: true});
    });
}

export const CLI_PDFJS_RASTER_IDENTITY = 'cli-pdfjs-node-v2' as const;

export function resolveCliScanCleanupEngine() {
    const singleWasm = resolveScanCleanupSingleWasmPath();
    const engineIdentity = getScanCleanupEngineIdentitySync();
    if (singleWasm === null || engineIdentity === null) {
        throw new Error(
            'Scan cleanup Wasm engine is unavailable (expected public/wasm/evb-scan-cleanup.wasm). ' +
                'Run node scripts/ensure-wasm-artifacts.mjs.',
        );
    }
    const threadsWasm = resolveScanCleanupThreadsWasmPath();
    return {
        binaryPath: singleWasm,
        ...(threadsWasm === null ? {} : {threadsBinaryPath: threadsWasm}),
        engineIdentity,
    };
}

export async function requireCliPublishedRaster(path: string | undefined, pageNumber: number, role: string) {
    if (path === undefined) {
        throw new Error(`Page ${pageNumber} declared a ${role} without an output destination`);
    }
    const stats = await stat(path).catch((error: NodeJS.ErrnoException) => {
        throw new Error(`Page ${pageNumber} ${role} is unavailable: ${error.message}`);
    });
    if (!stats.isFile()) {
        throw new Error(`Page ${pageNumber} ${role} is not a file: ${path}`);
    }
    await access(path, fsConstants.R_OK).catch((error: NodeJS.ErrnoException) => {
        throw new Error(`Page ${pageNumber} ${role} is unreadable: ${error.message}`);
    });
    return path;
}

function platformArchTag() {
    const architecture = process.arch === 'arm64' ? 'arm64' : 'x64';
    return `${process.platform}-${architecture}`;
}

function rustTargetTag() {
    const targets: Partial<Record<NodeJS.Platform, Partial<Record<'arm64' | 'x64', string>>>> = {
        darwin: {
            arm64: 'aarch64-apple-darwin',
            x64: 'x86_64-apple-darwin',
        },
        linux: {
            arm64: 'aarch64-unknown-linux-gnu',
            x64: 'x86_64-unknown-linux-gnu',
        },
        win32: {
            arm64: 'aarch64-pc-windows-msvc',
            x64: 'x86_64-pc-windows-msvc',
        },
    };
    const architecture = process.arch === 'arm64' ? 'arm64' : 'x64';
    return targets[process.platform]?.[architecture];
}

export function resolveCliNativeToolPath(binaryName: string, crateName: string, currentDir: string, envOverride?: string) {
    if (crateName === 'pdf-page-ops' || binaryName === 'evb-pdf-page-ops') {
        return resolvePdfPageOpsWasmPath({
            currentDir,
            ...(envOverride === undefined ? {} : {envOverridePath: envOverride}),
            isPackaged: false,
        });
    }
    if (isExternalPdfOracleTool(binaryName)) {
        return resolveExternalPdfOracle(binaryName, {
            ...(envOverride === undefined ? {} : {override: envOverride}),
            required: false,
        });
    }
    if (crateName === 'poppler') {
        const rawOverride = envOverride?.trim();
        if (rawOverride) {
            if (isBundledPopplerResourcePath(rawOverride)) {
                throw new Error(`External PDF oracle '${binaryName}' must not point into app-bundled resources: ${rawOverride}`);
            }
            return existsSync(rawOverride) ? rawOverride : null;
        }
        return findExternalExecutableOnPath(binaryName);
    }

    const executableName = process.platform === 'win32' && !binaryName.toLowerCase().endsWith('.exe') ? `${binaryName}.exe` : binaryName;
    const candidates = [
        envOverride,
        join(currentDir, '.tmp', crateName, platformArchTag(), 'bin', executableName),
        ...(crateName === 'scan-cleanup' ? [] : [join(currentDir, 'resources', crateName, platformArchTag(), 'bin', executableName)]),
        ...(rustTargetTag() === undefined ? [] : [join(currentDir, 'native', 'target', rustTargetTag()!, 'release', executableName)]),
        join(currentDir, 'native', 'target', 'release', executableName),
    ];
    const direct = candidates.find(
        (candidate) => candidate !== undefined && !isBundledPopplerResourcePath(candidate) && existsSync(candidate),
    );
    return direct ?? findExternalExecutableOnPath(binaryName);
}

export function createCliRenderers(runCommand: TScanCleanupRunCommand) {
    return {
        ...createScanCleanupRenderers(runCommand),
        dispose: async () => undefined,
    };
}

function encodeRgbPpmFromRgba(rgba: Uint8ClampedArray, width: number, height: number): Uint8Array {
    const header = Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii');
    const pixelCount = width * height;
    const output = new Uint8Array(header.byteLength + pixelCount * 3);
    output.set(header, 0);
    let src = 0;
    let dst = header.byteLength;
    for (let i = 0; i < pixelCount; i += 1) {
        output[dst] = rgba[src]!;
        output[dst + 1] = rgba[src + 1]!;
        output[dst + 2] = rgba[src + 2]!;
        src += 4;
        dst += 3;
    }
    return output;
}

export interface ICreateCliPdfjsRenderersOptions {
    runPageOps?: TScanCleanupRunPageOps;
    pdfPageOpsBinary?: string;
    tempDir?: string;
}

/**
 * Default Poppler-free PDF.js + `@napi-rs/canvas` renderer for standalone CLI
 * Scan Cleanup runs. Honors DPI (with `/UserUnit` normalization matching
 * Poppler-scaled detection DPI), `renderBox === 'mediabox'` via `pdf-page-ops`
 * `remove-crop`, `scaleToFitPx`, crop rectangles, dimension/pixel ceilings,
 * and annotation visibility without spawning `pdftoppm`.
 */
export function createCliPdfjsRenderers(
    repoRoot: string,
    options: ICreateCliPdfjsRenderersOptions = {},
): {
    renderPage: TScanCleanupRenderPage;
    renderPagePpm: TScanCleanupRenderPage;
    dispose: () => Promise<void>;
} {
    const pdfjsRoot = join(repoRoot, 'node_modules', 'pdfjs-dist');
    // PDF.js's Node asset loaders pass these paths directly to fs.readFile and
    // require a literal trailing '/' on all platforms (including Windows).
    const cMapUrl = `${join(pdfjsRoot, 'cmaps')}/`;
    const standardFontDataUrl = `${join(pdfjsRoot, 'standard_fonts')}/`;
    const wasmUrl = `${join(pdfjsRoot, 'wasm')}/`;
    const runPageOps = options.runPageOps ?? runCliPageOps;
    const documents = new Map<string, Promise<{doc: PDFDocumentProxy; loadingTask: PDFDocumentLoadingTask}>>();
    const mediaBoxDerivedPdfs = new Map<string, Promise<string>>();
    let ownedScratchDir: Promise<string> | null = null;
    let derivedCounter = 0;

    const getScratchDir = () => {
        if (ownedScratchDir === null) {
            ownedScratchDir = mkdtemp(join(options.tempDir ?? tmpdir(), 'cli-pdfjs-mediabox-'));
        }
        return ownedScratchDir;
    };

    const openDocument = (pdfPath: string): Promise<{doc: PDFDocumentProxy; loadingTask: PDFDocumentLoadingTask}> => {
        let pending = documents.get(pdfPath);
        if (!pending) {
            pending = (async () => {
                const bytes = await readFile(pdfPath);
                const loadingTask = getDocument({
                    data: new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength),
                    cMapUrl,
                    cMapPacked: true,
                    standardFontDataUrl,
                    wasmUrl,
                    useSystemFonts: false,
                    verbosity: 0,
                });
                const doc = await loadingTask.promise;
                return {doc, loadingTask};
            })();
            documents.set(pdfPath, pending);
        }
        return pending;
    };

    const resolveMediaBoxPdfPath = (sourcePdfPath: string, pageCount: number, signal: AbortSignal | undefined): Promise<string> => {
        let pending = mediaBoxDerivedPdfs.get(sourcePdfPath);
        if (!pending) {
            pending = (async () => {
                const pdfPageOpsBinary =
                    options.pdfPageOpsBinary ??
                    resolvePdfPageOpsWasmPath({
                        currentDir: repoRoot,
                        isPackaged: false,
                    });
                if (!pdfPageOpsBinary) {
                    throw new Error('CLI PDF.js MediaBox render requires evb-pdf-page-ops.wasm for remove-crop');
                }
                const scratchDir = await getScratchDir();
                derivedCounter += 1;
                const uncroppedPath = join(scratchDir, `mediabox-${String(derivedCounter)}.pdf`);
                await runPageOps(
                    pdfPageOpsBinary,
                    {
                        kind: 'removeCrop',
                        inputPath: sourcePdfPath,
                        outputPath: uncroppedPath,
                        pages: Array.from({length: pageCount}, (_, index) => index + 1),
                    },
                    {
                        commandLabel: 'evb-pdf-page-ops(cli-remove-crop)',
                        ...(signal === undefined ? {} : {signal}),
                    },
                );
                return uncroppedPath;
            })();
            mediaBoxDerivedPdfs.set(sourcePdfPath, pending);
            pending.catch(() => {
                if (mediaBoxDerivedPdfs.get(sourcePdfPath) === pending) {
                    mediaBoxDerivedPdfs.delete(sourcePdfPath);
                }
            });
        }
        return pending;
    };

    const render =
        (format: 'png' | 'ppm'): TScanCleanupRenderPage =>
        async (_paths, log, pageNumber, sourcePdfPath, outputPath, dpi, _popplerEnv, signal, crop, limits, renderBox, annotations) => {
            signal?.throwIfAborted();
            const maxDimensionPx = limits?.maxDimensionPx ?? SCAN_CLEANUP_MAX_DIMENSION_PX;
            const maxPixels = limits?.maxPixels ?? SCAN_CLEANUP_MAX_BILEVEL_PIXELS;
            if (
                limits !== undefined &&
                (limits.expectedWidthPx > limits.maxDimensionPx ||
                    limits.expectedHeightPx > limits.maxDimensionPx ||
                    limits.expectedWidthPx * limits.expectedHeightPx > limits.maxPixels)
            ) {
                throw new RangeError(
                    `CLI PDF.js raster ${String(limits.expectedWidthPx)}x${String(limits.expectedHeightPx)} exceeds limits`,
                );
            }
            let effectivePdfPath = sourcePdfPath;
            if (renderBox === 'mediabox') {
                const {doc: sourceDoc} = await openDocument(sourcePdfPath);
                signal?.throwIfAborted();
                effectivePdfPath = await resolveMediaBoxPdfPath(sourcePdfPath, sourceDoc.numPages, signal);
                signal?.throwIfAborted();
            }
            const {doc} = await openDocument(effectivePdfPath);
            signal?.throwIfAborted();
            const page = await doc.getPage(pageNumber);
            try {
                // Detection/conversion pass a Poppler-scaled DPI (already multiplied
                // by /UserUnit), while PDF.js applies page.userUnit inside getViewport.
                const userUnit = Number.isFinite(page.userUnit) && page.userUnit > 0 ? page.userUnit : 1;
                let scale = dpi / (72 * userUnit);
                let viewport = page.getViewport({scale});
                if (limits?.scaleToFitPx !== undefined) {
                    const maxSide = Math.max(viewport.width, viewport.height);
                    if (maxSide > limits.scaleToFitPx && maxSide > 0) {
                        scale *= limits.scaleToFitPx / maxSide;
                        viewport = page.getViewport({scale});
                    }
                }
                const fullWidth = Math.max(1, Math.round(viewport.width));
                const fullHeight = Math.max(1, Math.round(viewport.height));
                const targetWidth = crop === undefined ? fullWidth : crop.width;
                const targetHeight = crop === undefined ? fullHeight : crop.height;
                if (targetWidth > maxDimensionPx || targetHeight > maxDimensionPx || targetWidth * targetHeight > maxPixels) {
                    throw new RangeError(`${format.toUpperCase()} raster ${String(targetWidth)}x${String(targetHeight)} exceeds limits`);
                }
                const canvas = createCanvas(targetWidth, targetHeight);
                const context = canvas.getContext('2d');
                context.fillStyle = '#ffffff';
                context.fillRect(0, 0, targetWidth, targetHeight);
                if (crop !== undefined) {
                    context.translate(-crop.x, -crop.y);
                }
                const renderTask = page.render({
                    canvas: canvas as unknown as HTMLCanvasElement,
                    canvasContext: context as unknown as CanvasRenderingContext2D,
                    viewport,
                    annotationMode: annotations === 'exclude' ? 0 : 1,
                });
                await renderTask.promise;
                signal?.throwIfAborted();
                if (format === 'png') {
                    await writeFile(outputPath, canvas.toBuffer('image/png'));
                } else {
                    const rgba = context.getImageData(0, 0, targetWidth, targetHeight).data;
                    await writeFile(outputPath, encodeRgbPpmFromRgba(rgba, targetWidth, targetHeight));
                }
            } catch (error) {
                await rm(outputPath, {force: true}).catch(() => undefined);
                throw error;
            } finally {
                page.cleanup();
            }
        };

    return {
        renderPage: render('png'),
        renderPagePpm: render('ppm'),
        dispose: async () => {
            const entries = [...documents.values()];
            documents.clear();
            mediaBoxDerivedPdfs.clear();
            await Promise.all(
                entries.map(async (pending) => {
                    const entry = await pending.catch(() => null);
                    await entry?.loadingTask.destroy().catch(() => undefined);
                }),
            );
            if (ownedScratchDir !== null) {
                const scratchDir = await ownedScratchDir.catch(() => null);
                ownedScratchDir = null;
                if (scratchDir !== null) {
                    await rm(scratchDir, {recursive: true, force: true}).catch(() => undefined);
                }
            }
        },
    };
}
