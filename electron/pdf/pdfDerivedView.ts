import {randomUUID} from 'node:crypto';
import {chmod, lstat, mkdir, mkdtemp, realpath, rm, stat, statfs} from 'node:fs/promises';
import {basename, dirname, join, resolve} from 'node:path';
import * as v from 'valibot';
import {hasNativeErrorCode} from '@contracts/nativeErrors';
import {
    PDF_DECRYPT_OUTCOME_FORMAT,
    PDF_DECRYPT_OUTCOME_SCHEMA_VERSION,
    type TPdfDecryptOutcomeWire,
} from '@contracts/pdfPageOpsWire.generated';
import {isErrnoException} from '@contracts/runtimeGuards';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import type {TDesktopPageOpsKind, TDesktopPageOpsRequest} from '@contracts/desktopPdfPageOps';
import {
    runDesktopPageOpsWasm,
    type IRunDesktopPageOpsWasmOptions,
    type TRunDesktopPageOps,
} from '@electron/native-tools/pdfPageOpsWorkerClient';
import {runNativeToolCommand, type IRunNativeToolCommandOptions} from '@electron/native-tools/runNativeToolCommand';
import {readPdfNativePageGeometry, type IPdfPageSize} from '@electron/pdf/pdfPageSizes';
import {
    chainJobBrokerRunContext,
    getActiveJobBrokerLease,
    mainJobBroker,
    type IJobBrokerLease,
    type IJobBrokerRunContext,
    type JobBroker,
    type TJobBrokerPriority,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {createLogger} from '@electron/utils/createLogger';
import {getErrorMessage} from '@electron/utils/error';
import {isSameFile, isSameFileIdentity, readFileIdentity, type IFileIdentity} from '@electron/utils/fileIdentity';
import {getUnprovenNativeTerminationDetail, markUnprovenNativeTermination} from '@electron/utils/nativeTerminationProof';

const logger = createLogger('pdf-derived-view');

const MIB = 1024 * 1024;
export const PDF_DERIVED_VIEW_DISK_OVERHEAD_BYTES = 16 * MIB;
export const PDF_DERIVED_VIEW_DEFAULT_FREE_HEADROOM_BYTES = 64 * MIB;
export const PDF_DERIVED_VIEW_DECRYPT_MAX_INPUT_BYTES = 128 * MIB;
const PDF_DERIVED_VIEW_DECRYPT_BASE_MEMORY_BYTES = 64 * MIB;
const PDF_DERIVED_VIEW_DECRYPT_MEMORY_MULTIPLIER = 5;
const PDF_DERIVED_VIEW_REMOVE_CROP_MEMORY_BYTES = 128 * MIB;
const DEFAULT_DERIVED_VIEW_TIMEOUT_MS = 2 * 60 * 1_000;
const GEOMETRY_TOLERANCE_PT = 1e-4;

export type TPdfDerivedViewKind = 'remove-crop' | 'decrypt-empty-password';

export type TPdfDerivedViewFailureCode =
    | 'STAGING_DISK_BUDGET'
    | 'MEMORY_BUDGET_EXCEEDED'
    | 'SOURCE_REPLACED'
    | 'DISPOSED'
    | 'OUTPUT_ALIAS_REJECTED'
    | 'GEOMETRY_VERIFICATION_FAILED'
    | 'INVALID_REQUEST'
    | 'TOOL_UNAVAILABLE'
    | 'TERMINATION_UNPROVEN'
    | 'CANCELED'
    | 'too-large'
    | 'needs-password'
    | 'unsupported-filter'
    | 'DECRYPT_RECEIPT_INVALID'
    | 'DERIVED_VIEW_FAILED';

export class PdfDerivedViewError extends Error {
    readonly code: TPdfDerivedViewFailureCode;
    readonly canceled: boolean;

    constructor(code: TPdfDerivedViewFailureCode, message: string, options?: {cause?: unknown}) {
        super(message, options);
        this.name = code === 'CANCELED' ? 'AbortError' : 'PdfDerivedViewError';
        this.code = code;
        this.canceled = code === 'CANCELED';
    }
}

export interface ICreatePdfDerivedViewOptions {
    kind: TPdfDerivedViewKind;
    sourcePath: string;
    sourceWitness?: IFileIdentity;
    /** Optional document-store revision currency check subscribed for source & stage validation. */
    assertRevisionCurrent?: () => Promise<void>;
    /** Required for `kind: 'remove-crop'`: one-based page numbers whose CropBox should be removed. */
    pages?: readonly number[];
    signal?: AbortSignal;
    brokerRun?: IJobBrokerRunContext;
    /** Standalone broker used when `brokerRun` is absent; defaults to `mainJobBroker`. */
    broker?: JobBroker;
    ownerId?: string;
    priority?: TJobBrokerPriority;
    /** Optional root directory under which the private mode-0700 stage directory is created. */
    scratchRoot?: string;
    /** Minimum free disk headroom required after charging `sourceBytes + 16 MiB`; defaults to 64 MiB. */
    minFreeDiskHeadroomBytes?: number;
    timeoutMs?: number;
    /** Optional test hooks for page-ops execution or filesystem free-space probes. */
    runCommand?: typeof runNativeToolCommand;
    runPageOps?: TRunDesktopPageOps;
    pageOpsBinaryPath?: string | null;
    readFreeSpaceBytes?: (dirPath: string) => Promise<number | null>;
}

export interface IPdfDerivedViewDisposeResult {
    removed: boolean;
    terminationProven: boolean;
}

export interface IPdfDerivedView {
    readonly kind: TPdfDerivedViewKind;
    readonly path: string;
    readonly stageDir: string;
    readonly witness: IFileIdentity;
    readonly sourceWitness: IFileIdentity;
    /** Set for `kind: 'decrypt-empty-password'`: true if the source was encrypted and rewritten. */
    readonly wasEncrypted?: boolean;
    /** Set for `kind: 'decrypt-empty-password'`: encryption revision when rewritten, else null. */
    readonly encryptionRevision?: number | null;
    /** Verifies original revision currency, original source witness, and staged view witness. */
    assertCurrent(): Promise<void>;
    /** Registers a consumer/renderer termination proof that `dispose()` must verify before deleting the stage (K1). */
    trackConsumerTerminationProof(proof: Promise<boolean>): void;
    /** Deletes the private stage directory ONLY after page-ops worker exit and all tracked consumer/renderer exits are proven (K1). */
    dispose(): Promise<IPdfDerivedViewDisposeResult>;
}

const decryptOutcomeBaseSchema = v.object({
    format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
    schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
    outcome: v.picklist(['opened', 'rewritten']),
    wasEncrypted: v.boolean(),
    revision: v.nullable(v.pipe(v.number(), v.safeInteger(), v.minValue(1))),
});

const decryptOutcomeSchema = v.variant('outcome', [
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('opened'),
        wasEncrypted: v.literal(false),
        revision: v.null(),
    }),
    v.object({
        format: v.literal(PDF_DECRYPT_OUTCOME_FORMAT),
        schemaVersion: v.literal(PDF_DECRYPT_OUTCOME_SCHEMA_VERSION),
        outcome: v.literal('rewritten'),
        wasEncrypted: v.literal(true),
        revision: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    }),
]);

function parseDecryptOutcomeReceipt(value: unknown): TPdfDecryptOutcomeWire {
    const base = v.safeParse(decryptOutcomeBaseSchema, value, {abortEarly: true});
    if (!base.success) {
        throw new PdfDerivedViewError('DECRYPT_RECEIPT_INVALID', 'Native PDF decrypt returned an invalid outcome receipt');
    }
    const parsed = v.safeParse(decryptOutcomeSchema, value, {abortEarly: true});
    if (!parsed.success) {
        throw new PdfDerivedViewError(
            'DECRYPT_RECEIPT_INVALID',
            base.output.outcome === 'opened'
                ? 'Native PDF decrypt returned an inconsistent plain outcome receipt'
                : 'Native PDF decrypt returned an inconsistent rewritten outcome receipt',
        );
    }
    return parsed.output;
}

/**
 * Computes the D23 memory charge for decrypting an encoded PDF with the empty
 * user password: `5 * size + 64 MiB` (calibrated per ledger-phase2 §7 to bound
 * single-stream `lopdf` `Vec`-doubling peaks up to the 128 MiB ceiling).
 */
export function estimatePdfDecryptDerivedViewMemoryBytes(sourceBytes: number) {
    const normalized = Number.isFinite(sourceBytes) && sourceBytes > 0 ? Math.trunc(sourceBytes) : 0;
    return normalized * PDF_DERIVED_VIEW_DECRYPT_MEMORY_MULTIPLIER + PDF_DERIVED_VIEW_DECRYPT_BASE_MEMORY_BYTES;
}

/**
 * Computes worst-case disk staging admission for a derived PDF view:
 * `sourceBytes + 16 MiB`.
 */
export function estimatePdfDerivedViewDiskBytes(sourceBytes: number) {
    const normalized = Number.isFinite(sourceBytes) && sourceBytes > 0 ? Math.trunc(sourceBytes) : 0;
    return normalized + PDF_DERIVED_VIEW_DISK_OVERHEAD_BYTES;
}

async function readDefaultFreeSpaceBytes(dirPath: string): Promise<number | null> {
    try {
        const fsInfo = await statfs(dirPath);
        const availableBytes = Number(fsInfo.bavail) * Number(fsInfo.bsize);
        return Number.isFinite(availableBytes) ? availableBytes : null;
    } catch {
        return null;
    }
}

function normalizeSelectedPages(pages: readonly number[] | undefined): number[] {
    if (!Array.isArray(pages) || pages.length === 0) {
        throw new PdfDerivedViewError('INVALID_REQUEST', 'remove-crop derived view requires at least one one-based page number');
    }
    const unique = new Set<number>();
    for (const page of pages) {
        if (!Number.isSafeInteger(page) || page < 1) {
            throw new PdfDerivedViewError('INVALID_REQUEST', `Invalid one-based page number for remove-crop: ${String(page)}`);
        }
        unique.add(page);
    }
    return Array.from(unique).sort((left, right) => left - right);
}

function approxEqual(left: number, right: number, tolerance = GEOMETRY_TOLERANCE_PT) {
    return Math.abs(left - right) <= tolerance;
}

function resolveIntendedMediaBox(page: IPdfPageSize) {
    return {
        x: page.mediaXPoints ?? page.xPoints,
        y: page.mediaYPoints ?? page.yPoints,
        width: page.mediaWidthPoints ?? page.widthPoints,
        height: page.mediaHeightPoints ?? page.heightPoints,
    };
}

function verifyRemoveCropGeometry(
    sourcePages: readonly IPdfPageSize[],
    stagedPages: readonly IPdfPageSize[],
    selectedPages: ReadonlySet<number>,
) {
    if (stagedPages.length !== sourcePages.length) {
        throw new PdfDerivedViewError(
            'GEOMETRY_VERIFICATION_FAILED',
            `Staged remove-crop PDF page count (${stagedPages.length}) does not match source page count (${sourcePages.length})`,
        );
    }
    for (let index = 0; index < sourcePages.length; index += 1) {
        const sourcePage = sourcePages[index]!;
        const stagedPage = stagedPages[index]!;
        const pageNumber = index + 1;
        if (sourcePage.pageNumber !== pageNumber || stagedPage.pageNumber !== pageNumber) {
            throw new PdfDerivedViewError(
                'GEOMETRY_VERIFICATION_FAILED',
                `Unexpected page numbering at index ${index}: source=${sourcePage.pageNumber}, staged=${stagedPage.pageNumber}`,
            );
        }
        if (stagedPage.rotation !== sourcePage.rotation) {
            throw new PdfDerivedViewError(
                'GEOMETRY_VERIFICATION_FAILED',
                `Page ${pageNumber} rotation changed after remove-crop (${sourcePage.rotation} -> ${stagedPage.rotation})`,
            );
        }
        const sourceUserUnit = sourcePage.userUnit ?? 1;
        const stagedUserUnit = stagedPage.userUnit ?? 1;
        if (!approxEqual(stagedUserUnit, sourceUserUnit, 1e-6)) {
            throw new PdfDerivedViewError(
                'GEOMETRY_VERIFICATION_FAILED',
                `Page ${pageNumber} UserUnit changed after remove-crop (${sourceUserUnit} -> ${stagedUserUnit})`,
            );
        }
        if (selectedPages.has(pageNumber)) {
            const intendedMediaBox = resolveIntendedMediaBox(sourcePage);
            if (
                !approxEqual(stagedPage.xPoints, intendedMediaBox.x) ||
                !approxEqual(stagedPage.yPoints, intendedMediaBox.y) ||
                !approxEqual(stagedPage.widthPoints, intendedMediaBox.width) ||
                !approxEqual(stagedPage.heightPoints, intendedMediaBox.height)
            ) {
                throw new PdfDerivedViewError(
                    'GEOMETRY_VERIFICATION_FAILED',
                    `Selected page ${pageNumber} view (${stagedPage.xPoints},${stagedPage.yPoints} ${stagedPage.widthPoints}x${stagedPage.heightPoints}) does not match intended MediaBox (${intendedMediaBox.x},${intendedMediaBox.y} ${intendedMediaBox.width}x${intendedMediaBox.height})`,
                );
            }
        } else if (
            !approxEqual(stagedPage.xPoints, sourcePage.xPoints) ||
            !approxEqual(stagedPage.yPoints, sourcePage.yPoints) ||
            !approxEqual(stagedPage.widthPoints, sourcePage.widthPoints) ||
            !approxEqual(stagedPage.heightPoints, sourcePage.heightPoints)
        ) {
            throw new PdfDerivedViewError(
                'GEOMETRY_VERIFICATION_FAILED',
                `Unselected page ${pageNumber} view changed after remove-crop (${sourcePage.xPoints},${sourcePage.yPoints} ${sourcePage.widthPoints}x${sourcePage.heightPoints} -> ${stagedPage.xPoints},${stagedPage.yPoints} ${stagedPage.widthPoints}x${stagedPage.heightPoints})`,
            );
        }
    }
}

async function assertTargetPathSafeBeforeWrite(resolvedSourcePath: string, resolvedTargetPath: string) {
    if (resolvedTargetPath === resolvedSourcePath) {
        throw new PdfDerivedViewError('OUTPUT_ALIAS_REJECTED', 'Derived view output path must not equal source path');
    }
    const [realSourceDir, realTargetDir] = await Promise.all([
        realpath(dirname(resolvedSourcePath)).catch(() => dirname(resolvedSourcePath)),
        realpath(dirname(resolvedTargetPath)).catch(() => dirname(resolvedTargetPath)),
    ]);
    if (realSourceDir === realTargetDir && basename(resolvedSourcePath) === basename(resolvedTargetPath)) {
        throw new PdfDerivedViewError('OUTPUT_ALIAS_REJECTED', 'Derived view output path aliases source path through a symlink');
    }
    try {
        const existingStat = await lstat(resolvedTargetPath);
        if (existingStat.isSymbolicLink()) {
            throw new PdfDerivedViewError('OUTPUT_ALIAS_REJECTED', `Derived view output destination is a symlink: ${resolvedTargetPath}`);
        }
        throw new PdfDerivedViewError(
            'OUTPUT_ALIAS_REJECTED',
            `Derived view output path already exists and cannot be reused: ${resolvedTargetPath}`,
        );
    } catch (error) {
        if (error instanceof PdfDerivedViewError) {
            throw error;
        }
        if (!isErrnoException(error) || error.code !== 'ENOENT') {
            throw error;
        }
    }
}

async function assertDistinctRegularOutput(resolvedSourcePath: string, resolvedTargetPath: string): Promise<IFileIdentity> {
    let targetLstat;
    try {
        targetLstat = await lstat(resolvedTargetPath, {bigint: true});
    } catch (error) {
        throw new PdfDerivedViewError('DERIVED_VIEW_FAILED', `Derived view output is missing: ${getErrorMessage(error)}`, {
            cause: error,
        });
    }
    if (targetLstat.isSymbolicLink()) {
        throw new PdfDerivedViewError('OUTPUT_ALIAS_REJECTED', `Derived view output is a symlink: ${resolvedTargetPath}`);
    }
    if (!targetLstat.isFile()) {
        throw new PdfDerivedViewError('OUTPUT_ALIAS_REJECTED', `Derived view output is not a regular file: ${resolvedTargetPath}`);
    }
    if (targetLstat.size <= 0n) {
        throw new PdfDerivedViewError('DERIVED_VIEW_FAILED', `Derived view output is empty: ${resolvedTargetPath}`);
    }
    if (await isSameFile(resolvedSourcePath, resolvedTargetPath)) {
        throw new PdfDerivedViewError('OUTPUT_ALIAS_REJECTED', 'Derived view output aliases source file (same device/inode)');
    }
    return {
        dev: targetLstat.dev.toString(),
        ino: targetLstat.ino.toString(),
        size: targetLstat.size.toString(),
        mtimeNs: targetLstat.mtimeNs.toString(),
    };
}

function mapNativeDecryptError(error: unknown): PdfDerivedViewError | null {
    if (!hasNativeErrorCode(error)) {
        return null;
    }
    if (error.code === 'too-large') {
        return new PdfDerivedViewError('too-large', getErrorMessage(error), {cause: error});
    }
    if (error.code === 'needs-password') {
        return new PdfDerivedViewError('needs-password', getErrorMessage(error), {cause: error});
    }
    if (error.code === 'unsupported-filter' || error.code === 'encrypted') {
        return new PdfDerivedViewError('unsupported-filter', getErrorMessage(error), {cause: error});
    }
    return null;
}

/**
 * Creates an immutable, private, page-scoped derived PDF view (`remove-crop` or
 * `decrypt-empty-password`) outside any document-store, autosave, undo, or
 * working-copy path.
 *
 * Enforces source witness/revision pinning, disk headroom admission, alias/
 * symlink/reuse rejection, geometry or decrypt-receipt verification, and K1
 * termination-proof-gated cleanup on abort or `dispose()`.
 */
export async function createPdfDerivedView(options: ICreatePdfDerivedViewOptions): Promise<IPdfDerivedView> {
    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }
    const resolvedSourcePath = resolve(options.sourcePath);
    const selectedPages = options.kind === 'remove-crop' ? normalizeSelectedPages(options.pages) : [];
    const selectedPageSet = new Set(selectedPages);

    await options.assertRevisionCurrent?.();
    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }

    const initialIdentity = await readFileIdentity(resolvedSourcePath);
    if (!initialIdentity) {
        throw new PdfDerivedViewError('SOURCE_REPLACED', `PDF source does not exist: ${resolvedSourcePath}`);
    }
    if (options.sourceWitness !== undefined && !isSameFileIdentity(initialIdentity, options.sourceWitness)) {
        throw new PdfDerivedViewError('SOURCE_REPLACED', 'PDF source witness does not match pinned revision');
    }
    const sourceStat = await stat(resolvedSourcePath, {bigint: true});
    if (!sourceStat.isFile()) {
        throw new PdfDerivedViewError('INVALID_REQUEST', `PDF source is not a regular file: ${resolvedSourcePath}`);
    }
    const sourceBytes = Number(sourceStat.size);
    if (!Number.isSafeInteger(sourceBytes) || sourceBytes < 1) {
        throw new PdfDerivedViewError('INVALID_REQUEST', `Invalid PDF source byte length: ${sourceStat.size.toString()}`);
    }

    // D23: decrypt-empty-password admits at most 128 MiB encoded input.
    if (options.kind === 'decrypt-empty-password' && sourceBytes > PDF_DERIVED_VIEW_DECRYPT_MAX_INPUT_BYTES) {
        throw new PdfDerivedViewError(
            'too-large',
            `Encrypted PDF size (${sourceBytes} B) exceeds empty-password derived view limit (${PDF_DERIVED_VIEW_DECRYPT_MAX_INPUT_BYTES} B)`,
        );
    }

    const pageOpsBinary = options.pageOpsBinaryPath !== undefined ? options.pageOpsBinaryPath : resolveNativePageOpsPath();
    if (!pageOpsBinary) {
        throw new PdfDerivedViewError('TOOL_UNAVAILABLE', 'evb-pdf-page-ops Wasm engine is unavailable');
    }

    // Disk admission: sourceBytes + 16 MiB against free scratch minus headroom (D20/P2-05).
    const scratchBase = resolve(options.scratchRoot ?? getAppTempDir());
    await mkdir(scratchBase, {recursive: true});
    if (options.signal?.aborted) {
        throw abortErrorFromSignal(options.signal);
    }
    const requiredDiskBytes = estimatePdfDerivedViewDiskBytes(sourceBytes);
    const minFreeHeadroomBytes = options.minFreeDiskHeadroomBytes ?? PDF_DERIVED_VIEW_DEFAULT_FREE_HEADROOM_BYTES;
    const freeSpaceReader = options.readFreeSpaceBytes ?? readDefaultFreeSpaceBytes;
    const availableDiskBytes = await freeSpaceReader(scratchBase);
    if (availableDiskBytes !== null && availableDiskBytes < requiredDiskBytes + minFreeHeadroomBytes) {
        throw new PdfDerivedViewError(
            'STAGING_DISK_BUDGET',
            `Available scratch space (${availableDiskBytes} B) is below required derived view staging (${requiredDiskBytes} B) + headroom (${minFreeHeadroomBytes} B)`,
        );
    }

    // Compute required resident memory charge unconditionally (D23 / remove-crop)
    // before validating an enclosing lease or acquiring a standalone lease.
    const requiredMemoryBytes =
        options.kind === 'decrypt-empty-password'
            ? estimatePdfDecryptDerivedViewMemoryBytes(sourceBytes)
            : PDF_DERIVED_VIEW_REMOVE_CROP_MEMORY_BYTES;

    // Validate enclosing brokerRun or acquire a standalone creation lease.
    const activeEnclosingLease = getActiveJobBrokerLease(options.brokerRun);
    if (options.brokerRun !== undefined && activeEnclosingLease === undefined) {
        throw new PdfDerivedViewError('INVALID_REQUEST', 'Enclosing JobBroker run context does not hold an active lease');
    }

    const pageOpsProofs: Promise<boolean>[] = [];
    const consumerProofs: Promise<boolean>[] = [];
    const trackPageOpsProof: TTerminationProofSink = (proof) => {
        pageOpsProofs.push(proof.catch(() => false));
    };

    let standaloneLease: IJobBrokerLease | null = null;
    let effectiveBrokerRun: IJobBrokerRunContext | undefined;
    if (options.brokerRun !== undefined) {
        if (activeEnclosingLease!.resources.estimatedResidentBytes < requiredMemoryBytes) {
            throw new PdfDerivedViewError(
                'MEMORY_BUDGET_EXCEEDED',
                `Enclosing JobBroker lease memory budget (${activeEnclosingLease!.resources.estimatedResidentBytes} B) is below required derived view memory (${requiredMemoryBytes} B)`,
            );
        }
        effectiveBrokerRun = chainJobBrokerRunContext(options.brokerRun, trackPageOpsProof);
    } else {
        const standaloneBroker = options.broker ?? mainJobBroker;
        const brokerCapacityBytes = standaloneBroker.getSnapshot().capacity.estimatedResidentBytes;
        if (requiredMemoryBytes > brokerCapacityBytes) {
            throw new PdfDerivedViewError(
                'MEMORY_BUDGET_EXCEEDED',
                `Required derived view memory (${requiredMemoryBytes} B) exceeds JobBroker capacity (${brokerCapacityBytes} B)`,
            );
        }
        standaloneLease = await standaloneBroker.acquire({
            ownerId: options.ownerId ?? `pdf-derived-view:${options.kind}:${randomUUID()}`,
            kind: `pdf-derived-view-${options.kind}`,
            priority: options.priority ?? 'user',
            resources: {
                cpuTokens: 1,
                estimatedResidentBytes: requiredMemoryBytes,
                nativeProcesses: 1,
                ioWeight: 2,
            },
            ...(options.signal === undefined ? {} : {signal: options.signal}),
        });
        effectiveBrokerRun = {
            broker: standaloneBroker,
            lease: standaloneLease,
            onTerminationProof: trackPageOpsProof,
            leaseTerminationProof: trackPageOpsProof,
        };
    }

    const trackedRunOptions = <TOptions extends {onTerminationProof?: TTerminationProofSink}>(cmdOptions: TOptions): TOptions => {
        const outerProof = cmdOptions.onTerminationProof;
        return {
            ...cmdOptions,
            ...(effectiveBrokerRun === undefined ? {} : {brokerRun: effectiveBrokerRun}),
            onTerminationProof: (proof: Promise<boolean>) => {
                trackPageOpsProof(proof);
                outerProof?.(proof);
            },
        };
    };
    // PW-09b: the page-size reader still speaks argv through the Scan Cleanup core.
    const baseRunCommand = options.runCommand ?? runNativeToolCommand;
    const runTrackedPageOps = (command: string, args: string[], cmdOptions: IRunNativeToolCommandOptions = {}) =>
        baseRunCommand(command, args, trackedRunOptions(cmdOptions));
    const runPageOps: TRunDesktopPageOps = options.runPageOps ?? runDesktopPageOpsWasm;
    const runTrackedTypedPageOps = <K extends TDesktopPageOpsKind>(
        request: TDesktopPageOpsRequest<K>,
        cmdOptions: IRunDesktopPageOpsWasmOptions = {},
    ) => runPageOps(pageOpsBinary, request, trackedRunOptions(cmdOptions));

    const assertOriginalSourceCurrent = async () => {
        await options.assertRevisionCurrent?.();
        const currentIdentity = await readFileIdentity(resolvedSourcePath);
        if (!isSameFileIdentity(currentIdentity, initialIdentity)) {
            throw new PdfDerivedViewError('SOURCE_REPLACED', 'Original PDF source was modified or replaced during derived view operation');
        }
    };

    const settleProofs = async (proofs: readonly Promise<boolean>[]): Promise<boolean> => {
        if (proofs.length === 0) {
            return true;
        }
        const results = await Promise.all(proofs.map((proof) => proof.catch(() => false)));
        return results.every((proven) => proven === true);
    };

    let stageDir: string | null = null;
    try {
        if (options.signal?.aborted) {
            throw abortErrorFromSignal(options.signal);
        }
        await assertOriginalSourceCurrent();

        stageDir = await mkdtemp(join(scratchBase, `pdf-derived-${options.kind}-`));
        await chmod(stageDir, 0o700).catch(() => undefined);

        const defaultFileName = options.kind === 'remove-crop' ? 'uncropped.pdf' : 'decrypted.pdf';
        const stagedPdfPath = join(stageDir, defaultFileName);
        await assertTargetPathSafeBeforeWrite(resolvedSourcePath, stagedPdfPath);

        const timeoutMs = options.timeoutMs ?? DEFAULT_DERIVED_VIEW_TIMEOUT_MS;

        let finalPath = stagedPdfPath;
        let finalWitness: IFileIdentity;
        let wasEncrypted: boolean | undefined;
        let encryptionRevision: number | null | undefined;

        if (options.kind === 'remove-crop') {
            const sourcePages = await readPdfNativePageGeometry(resolvedSourcePath, {
                pdfPageOpsBinary: pageOpsBinary,
                tempDir: stageDir,
                ...(options.signal === undefined ? {} : {signal: options.signal}),
                runCommand: runTrackedPageOps,
            });
            for (const page of selectedPages) {
                if (page > sourcePages.length) {
                    throw new PdfDerivedViewError(
                        'INVALID_REQUEST',
                        `Selected remove-crop page ${page} exceeds document page count (${sourcePages.length})`,
                    );
                }
            }
            if (options.signal?.aborted) {
                throw abortErrorFromSignal(options.signal);
            }
            await assertOriginalSourceCurrent();

            await runTrackedTypedPageOps(
                {kind: 'removeCrop', inputPath: resolvedSourcePath, outputPath: stagedPdfPath, pages: selectedPages},
                {
                    timeoutMs,
                    commandLabel: 'evb-pdf-page-ops(remove-crop)',
                    ...(options.signal === undefined ? {} : {signal: options.signal}),
                },
            );
            if (options.signal?.aborted) {
                throw abortErrorFromSignal(options.signal);
            }
            await assertOriginalSourceCurrent();

            finalWitness = await assertDistinctRegularOutput(resolvedSourcePath, stagedPdfPath);

            const stagedPages = await readPdfNativePageGeometry(stagedPdfPath, {
                pdfPageOpsBinary: pageOpsBinary,
                tempDir: stageDir,
                ...(options.signal === undefined ? {} : {signal: options.signal}),
                runCommand: runTrackedPageOps,
            });
            verifyRemoveCropGeometry(sourcePages, stagedPages, selectedPageSet);
            await assertOriginalSourceCurrent();
            const recheckedStageWitness = await readFileIdentity(stagedPdfPath);
            if (!isSameFileIdentity(recheckedStageWitness, finalWitness)) {
                throw new PdfDerivedViewError('SOURCE_REPLACED', 'Staged remove-crop PDF changed during verification');
            }
        } else {
            let outcome: unknown;
            try {
                outcome = await runTrackedTypedPageOps(
                    {kind: 'decrypt', inputPath: resolvedSourcePath, outputPath: stagedPdfPath},
                    {
                        timeoutMs,
                        commandLabel: 'evb-pdf-page-ops(decrypt)',
                        ...(options.signal === undefined ? {} : {signal: options.signal}),
                    },
                );
            } catch (error) {
                const mapped = mapNativeDecryptError(error);
                if (mapped !== null) {
                    throw mapped;
                }
                throw error;
            }
            if (options.signal?.aborted) {
                throw abortErrorFromSignal(options.signal);
            }
            await assertOriginalSourceCurrent();

            // A view of a rewritten document needs the revision it was encrypted with.
            const receipt = parseDecryptOutcomeReceipt(outcome);
            if (receipt.outcome === 'opened') {
                wasEncrypted = false;
                encryptionRevision = null;
                finalPath = resolvedSourcePath;
                finalWitness = initialIdentity;
            } else {
                wasEncrypted = true;
                encryptionRevision = receipt.revision;
                finalWitness = await assertDistinctRegularOutput(resolvedSourcePath, stagedPdfPath);
            }
            await assertOriginalSourceCurrent();
        }

        // All page-ops commands succeeded; release standalone creation lease only if proofs succeeded.
        const pageOpsProven = await settleProofs(pageOpsProofs);
        if (!pageOpsProven) {
            const detail = `Derived view (${options.kind}) page-ops worker termination could not be proven`;
            throw markUnprovenNativeTermination(new PdfDerivedViewError('TERMINATION_UNPROVEN', detail), detail);
        }
        standaloneLease?.release();
        standaloneLease = null;

        const createdStageDir = stageDir;
        let disposed = false;
        let disposing = false;
        let disposeInFlight: Promise<IPdfDerivedViewDisposeResult> | null = null;

        const assertCurrent = async () => {
            await assertOriginalSourceCurrent();
            const currentStageIdentity = await readFileIdentity(finalPath);
            if (!isSameFileIdentity(currentStageIdentity, finalWitness)) {
                throw new PdfDerivedViewError('SOURCE_REPLACED', 'Derived view staged PDF was modified or replaced');
            }
        };

        const dispose = async (): Promise<IPdfDerivedViewDisposeResult> => {
            if (disposed) {
                return {removed: true, terminationProven: true};
            }
            // Close consumer registration synchronously before awaiting in-flight proofs
            // so no late consumer can attach while dispose() waits and then lose its stage.
            disposing = true;
            if (disposeInFlight !== null) {
                return disposeInFlight;
            }
            disposeInFlight = (async (): Promise<IPdfDerivedViewDisposeResult> => {
                const [pageOpsOk, consumersOk] = await Promise.all([settleProofs(pageOpsProofs), settleProofs(consumerProofs)]);
                const allProven = pageOpsOk && consumersOk;
                if (!allProven) {
                    const detail = `Derived view (${options.kind}) cannot delete stage ${createdStageDir} because worker or renderer exit was not proven`;
                    logger.warn(detail);
                    throw markUnprovenNativeTermination(new PdfDerivedViewError('TERMINATION_UNPROVEN', detail), detail);
                }
                await rm(createdStageDir, {recursive: true, force: true});
                disposed = true;
                return {removed: true, terminationProven: true};
            })().finally(() => {
                disposeInFlight = null;
            });
            return disposeInFlight;
        };

        return {
            kind: options.kind,
            path: finalPath,
            stageDir: createdStageDir,
            witness: finalWitness,
            sourceWitness: initialIdentity,
            ...(wasEncrypted === undefined ? {} : {wasEncrypted}),
            ...(encryptionRevision === undefined ? {} : {encryptionRevision}),
            assertCurrent,
            trackConsumerTerminationProof: (proof) => {
                if (disposing || disposed) {
                    throw new PdfDerivedViewError(
                        'DISPOSED',
                        `Derived view (${options.kind}) is disposing or already disposed and cannot accept new consumers`,
                    );
                }
                consumerProofs.push(proof.catch(() => false));
            },
            dispose,
        };
    } catch (error) {
        const pageOpsProven = await settleProofs(pageOpsProofs);
        const alreadyUnproven = getUnprovenNativeTerminationDetail(error);
        if (!pageOpsProven || alreadyUnproven !== undefined) {
            const detail =
                alreadyUnproven ??
                `Derived view (${options.kind}) page-ops worker termination could not be proven; retaining stage and broker lease`;
            logger.warn(detail, {stageDir});
            if (alreadyUnproven !== undefined) {
                throw error;
            }
            throw markUnprovenNativeTermination(new PdfDerivedViewError('TERMINATION_UNPROVEN', detail, {cause: error}), detail);
        }

        standaloneLease?.release();
        standaloneLease = null;
        if (stageDir !== null) {
            await rm(stageDir, {recursive: true, force: true}).catch(() => undefined);
        }
        if (isAbortError(error) || options.signal?.aborted) {
            throw isAbortError(error) ? error : abortErrorFromSignal(options.signal!);
        }
        throw error;
    }
}
