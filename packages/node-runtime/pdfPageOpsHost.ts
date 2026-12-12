// The Electron main process and its workers share file ownership and response checks.
// Keep execution in the worker so importing these helpers never loads a PDF renderer.
import { randomUUID } from 'node:crypto';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import type { TNativeErrorCode } from '@contracts/nativeErrors';
import { isMatchingPdfViewerDataResult, type TPdfViewerData, type TPdfViewerQuery } from '@contracts/pdfViewerData';
import type { IAppendExtentManifest, IExtentSegment } from './pdfAppendExtents';
import { readWasmFileIdentity, resolvePackagedOrDevWasmPath } from './verifiedWasmLoader';

const __dirname = dirname(fileURLToPath(import.meta.url));

export class PdfPageOpsNativeError extends Error {
    readonly code: TNativeErrorCode;

    constructor(code: TNativeErrorCode, message: string) {
        super(message);
        this.name = 'PdfPageOpsNativeError';
        this.code = code;
    }
}

export const PDF_PAGE_OPS_WASM_FILE_NAME = 'evb-pdf-page-ops.wasm';
export const PDF_TILE_WASM_FILE_NAME = 'evb-pdf-tile.wasm';

export function isPdfPageOpsWasmPath(command: string) {
    return basename(command).toLowerCase() === PDF_PAGE_OPS_WASM_FILE_NAME;
}

export function resolvePdfPageOpsWasmPath(
    options: {
        currentDir?: string;
        envOverridePath?: string;
        isPackaged?: boolean;
        resourcesPath?: string;
    } = {},
): string | null {
    return resolvePackagedOrDevWasmPath({
        ...options,
        fileName: PDF_PAGE_OPS_WASM_FILE_NAME,
        currentDir: options.currentDir ?? __dirname,
    });
}

/**
 * Identifies one PageOps artifact by `dev:ino:size:mtimeNs:ctimeNs`. Rejects
 * anything other than a nonempty regular file.
 */
export async function readPdfPageOpsWasmIdentity(wasmPath: string): Promise<string> {
    const identity = await readWasmFileIdentity(wasmPath);
    if (identity === null) {
        throw new PdfPageOpsNativeError('native-failure', `${wasmPath} is not a nonempty regular file`);
    }
    return identity;
}

export function resolvePdfTileWasmPath(
    options: {
        pageOpsWasmPath?: string | undefined;
        currentDir?: string;
        envOverridePath?: string;
        isPackaged?: boolean;
        resourcesPath?: string;
    } = {},
): string | null {
    const siblingBase = options.pageOpsWasmPath?.trim();
    if (siblingBase) {
        return join(dirname(resolve(siblingBase)), PDF_TILE_WASM_FILE_NAME);
    }
    return resolvePackagedOrDevWasmPath({
        ...options,
        fileName: PDF_TILE_WASM_FILE_NAME,
        currentDir: options.currentDir ?? __dirname,
    });
}

export function createTempSiblingPath(targetPath: string) {
    return join(dirname(targetPath), `.${basename(targetPath)}.evb-wasm-${process.pid}-${randomUUID()}.tmp`);
}

/**
 * Deterministic private clone-staging directory paired with `stagedPath` so the
 * main-thread worker owner can remove it if a worker is terminated mid-clone.
 */
export function getCloneStagingDirPath(stagedPath: string) {
    return `${stagedPath}.clone-dir`;
}

/** Checks that a schema-validated `readViewerData` reply answers `query`, or is `'unsupported'`. */
export function assertPdfViewerDataMatchesQuery(query: TPdfViewerQuery, data: TPdfViewerData): TPdfViewerData {
    if (!isMatchingPdfViewerDataResult(query, data)) {
        throw new PdfPageOpsNativeError(
            'invalid-request',
            `evb-pdf-page-ops read-viewer-data returned a mismatched response for ${query.kind}`,
        );
    }
    return data;
}

/** Private worker protocol: where the client stages outputs and how much guest output it accepts. */
export interface IDesktopPageOpsHostOptions {
    stagedOutputPath?: string;
    stagedOutputPaths?: readonly [string, string, string];
    /** Largest guest JSON or trailing report accepted before decoding; defaults to the 256 MiB metadata ceiling. */
    maxResponseBytes?: number;
    /** Desktop Optimize's append-extent pilot; only `replacePageImages` and `recompressImages` read it. */
    appendExtents?: IDesktopPageOpsAppendExtents;
    /** Worker dispatch reports replay readiness to the task owner. */
    deferAppendReplay?: boolean;
    /** Preloaded `evb-pdf-tile.wasm` module supplied by the worker or caller for page tile renders. */
    tileWasmModule?: WebAssembly.Module;
    /** Optional path to `evb-pdf-tile.wasm` when `tileWasmModule` is not preloaded. */
    tileWasmPath?: string;
}

/** The private pilot request of one Optimize append pass. */
export interface IDesktopPageOpsAppendExtents {
    /** The pass input as a witnessed chain; its first path is the request's `inputPath`. */
    input: IAppendExtentManifest;
    /** The job's tail budget is not spent, so this pass may stage one tail. */
    allowTail: boolean;
    /** Benchmark and test knob: the forced clone reports a capability miss on any platform. */
    simulateCloneMiss?: boolean;
}

/** What an append pass left besides its reply: the sealed tail at the staged path, when it staged one. */
export interface IDesktopPageOpsAppendOutcome {
    sealed: IExtentSegment | null;
}

export type TDesktopPageOpsWriteTarget =
    | {
          kind: 'in-place';
          path: string;
      }
    | {
          kind: 'staged';
          outputPath: string;
          /** The client keeps the staged file and renames it only after every check, so a late cancel leaves nothing. */
          deferCommit: boolean;
      }
    | {
          kind: 'staged-tuple';
          /** Background, foreground and selection-mask destinations, in that order. */
          outputPaths: readonly [string, string, string];
      };

/**
 * The file a request writes, so the main-thread worker owner can roll back an
 * in-place append or remove staging files when it terminates a worker.
 */
export function getDesktopPageOpsWriteTarget(request: TDesktopPageOpsRequest): TDesktopPageOpsWriteTarget | null {
    switch (request.kind) {
        case 'saveMutations':
            return request.mode === 'in-place'
                ? { kind: 'in-place', path: request.inputPath }
                : { kind: 'staged', outputPath: request.outputPath, deferCommit: false };
        case 'extractMrcDecodedTuple':
            return {
                kind: 'staged-tuple',
                outputPaths: [request.backgroundOutputPath, request.foregroundOutputPath, request.selectionMaskOutputPath],
            };
        case 'renderScanCleanupRaster':
        case 'extractMrcDecoded':
            return { kind: 'staged', outputPath: request.outputPath, deferCommit: request.keepPartials !== true };
        case 'pageSizes':
        case 'annotationNameIndex':
        case 'embeddedShapeIndex':
        case 'parseAnnotations':
        case 'deletePages':
        case 'extractPages':
        case 'reorderPages':
        case 'insertPages':
        case 'mergePages':
        case 'crop':
        case 'removeCrop':
        case 'repairPageTree':
        case 'decrypt':
        case 'ocrTextLayer':
        case 'replacePageImages':
        case 'recompressImages':
        case 'splitPages':
        case 'overlayText':
        case 'printLayout':
        case 'extractMrcLayer':
            return { kind: 'staged', outputPath: request.outputPath, deferCommit: false };
        default:
            return null;
    }
}
