import {
    CLASSIC_TIFF_HEADER_BYTES,
    CLASSIC_TIFF_MAX_BYTE_LENGTH,
    CLASSIC_TIFF_MAX_BYTE_LENGTH_BIGINT,
    TIFF_DEFLATE_ROWS_PER_STRIP,
    createClassicTiffHeader,
    encodeBigEndianUint32,
    encodeClassicDeflateTiffIfdBlock,
    planClassicDeflateTiffPageLayout,
} from '@pdf-core/tiffEncoding';

export const BROWSER_TIFF_STAGE_ROOT_DIR = 'evb-tiff-export-stage';
export const BROWSER_TIFF_STAGE_LOCK_FILE = '.lock';
export const BROWSER_TIFF_STAGE_COPY_CHUNK_BYTES = 1024 * 1024;
/** Fixed flate2/zlib-rs encoder working-set overhead per strip encode. */
export const BROWSER_TIFF_FLATE_OVERHEAD_BYTES = 512 * 1024;
/** Default ceiling on one page's retained compressed strips + strip workspace. */
export const DEFAULT_BROWSER_TIFF_PAGE_WORKSPACE_BUDGET_BYTES = 256 * 1024 * 1024;

export interface ISeekableOpfsSyncAccessHandle {
    write(buffer: BufferSource, options?: { at?: number }): number;
    flush(): void;
    close(): void;
    getSize?(): number;
    truncate?(newSize: number): void;
}

export interface ISeekableOpfsFileHandle {
    readonly name: string;
    createSyncAccessHandle?: () => Promise<ISeekableOpfsSyncAccessHandle>;
    getFile(): Promise<File>;
}

export interface ISeekableOpfsDirectoryEntry {
    readonly kind: 'file' | 'directory';
    readonly name: string;
}

export interface ISeekableOpfsDirectoryHandle {
    getDirectoryHandle(name: string, options?: { create?: boolean }): Promise<ISeekableOpfsDirectoryHandle>;
    getFileHandle(name: string, options?: { create?: boolean }): Promise<ISeekableOpfsFileHandle>;
    removeEntry(name: string, options?: { recursive?: boolean }): Promise<void>;
    entries?: () => AsyncIterable<[string, ISeekableOpfsDirectoryEntry]>;
}

export interface IStagedTiffPart {
    partIndex: number;
    fileName: string;
    byteLength: number;
    pageCount: number;
}

export interface IStagedTiffPageInput {
    width: number;
    height: number;
    rgba: Uint8Array;
    dpiX?: number;
    dpiY?: number;
}

export type TCompressTiffRgbaStrip = (width: number, height: number, rgba: Uint8Array) => Uint8Array<ArrayBuffer>;

export interface IBrowserTiffStageSessionOptions {
    rootDirectory: ISeekableOpfsDirectoryHandle;
    sessionId: string;
    compressStrip: TCompressTiffRgbaStrip;
    getEncoderMemoryBytes?: () => number;
    maxPartByteLength?: number;
    maxPageWorkspaceBytes?: number;
}

export class BrowserTiffPageBudgetError extends RangeError {
    public readonly code = 'tiff-page-workspace-budget-exceeded';

    public constructor(requiredBytes: number, budgetBytes: number) {
        super(
            `TIFF page compressed strips and workspace (${requiredBytes.toLocaleString('en-US')} bytes) ` +
                `exceed the browser export budget (${budgetBytes.toLocaleString('en-US')} bytes)`,
        );
        this.name = 'BrowserTiffPageBudgetError';
    }
}

export class BrowserTiffSinglePageLimitError extends RangeError {
    public readonly code = 'tiff-single-page-classic-limit';

    public constructor() {
        super('A single TIFF page exceeds the Classic TIFF 4GB limit');
        this.name = 'BrowserTiffSinglePageLimitError';
    }
}

export class BrowserTiffStageCloseError extends Error {
    public readonly code = 'tiff-stage-close-failed';
    public override readonly cause: unknown;

    public constructor(cause: unknown) {
        super(`Failed to close staged TIFF OPFS handle: ${cause instanceof Error ? cause.message : String(cause)}`);
        this.name = 'BrowserTiffStageCloseError';
        this.cause = cause;
    }
}

const ONE_ZERO_BYTE = new Uint8Array(1);

function writeAllAt(handle: ISeekableOpfsSyncAccessHandle, bytes: Uint8Array<ArrayBuffer>, offset: bigint) {
    if (offset < 0n || offset > CLASSIC_TIFF_MAX_BYTE_LENGTH_BIGINT) {
        throw new RangeError('Staged TIFF write offset exceeds Classic TIFF 32-bit bounds');
    }
    const written = handle.write(bytes, { at: Number(offset) });
    if (written !== bytes.byteLength) {
        throw new Error(`Short OPFS write at offset ${offset.toString()}: wrote ${written} of ${bytes.byteLength} bytes`);
    }
}

function buildStagePartFileName(partIndex: number) {
    return `part-${String(partIndex).padStart(3, '0')}.tif`;
}

function isOpfsLockConflictError(error: unknown) {
    return (
        error instanceof DOMException &&
        (error.name === 'NoModificationAllowedError' || error.name === 'InvalidModificationError' || error.name === 'InvalidStateError')
    );
}

function isOpfsNotFoundError(error: unknown) {
    return error instanceof DOMException && error.name === 'NotFoundError';
}

/**
 * Deletes an OPFS staging session directory, retrying briefly on exclusive-lock
 * conflicts (such as right after terminating a worker holding a
 * `FileSystemSyncAccessHandle`) so K1 handle release is confirmed before
 * declaring scratch removed.
 */
export async function removeOpfsTiffStageSession(
    rootDirectory: ISeekableOpfsDirectoryHandle,
    sessionId: string,
    options: {
        maxAttempts?: number;
        baseDelayMs?: number;
    } = {},
): Promise<void> {
    const maxAttempts = options.maxAttempts ?? 12;
    const baseDelayMs = options.baseDelayMs ?? 15;
    let stageRoot: ISeekableOpfsDirectoryHandle;
    try {
        stageRoot = await rootDirectory.getDirectoryHandle(BROWSER_TIFF_STAGE_ROOT_DIR, { create: false });
    } catch (error) {
        if (isOpfsNotFoundError(error)) {
            return;
        }
        throw error;
    }
    for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
        try {
            await stageRoot.removeEntry(sessionId, { recursive: true });
            return;
        } catch (error) {
            if (isOpfsNotFoundError(error)) {
                return;
            }
            if (!isOpfsLockConflictError(error) || attempt === maxAttempts) {
                throw error;
            }
            await new Promise((resolve) => setTimeout(resolve, Math.min(250, baseDelayMs * attempt)));
        }
    }
}

/**
 * Reclaims abandoned sibling OPFS TIFF session directories while preserving
 * any active concurrent export holding an exclusive sync-handle lock on its
 * `.lock` file (or on a staged part file).
 */
async function reclaimAbandonedOpfsTiffStageSessions(stageRoot: ISeekableOpfsDirectoryHandle, activeSessionId: string): Promise<void> {
    if (typeof stageRoot.entries !== 'function') {
        return;
    }
    const siblingNames: string[] = [];
    try {
        for await (const [name, entry] of stageRoot.entries()) {
            if (entry.kind === 'directory' && name !== activeSessionId) {
                siblingNames.push(name);
            }
        }
    } catch {
        return;
    }
    for (const siblingName of siblingNames) {
        let lockHandle: ISeekableOpfsSyncAccessHandle | null = null;
        try {
            const siblingDir = await stageRoot.getDirectoryHandle(siblingName, { create: false });
            const lockFile = await siblingDir.getFileHandle(BROWSER_TIFF_STAGE_LOCK_FILE, { create: true });
            if (typeof lockFile.createSyncAccessHandle !== 'function') {
                return;
            }
            lockHandle = await lockFile.createSyncAccessHandle();
        } catch (error) {
            if (isOpfsLockConflictError(error) || isOpfsNotFoundError(error)) {
                continue;
            }
            continue;
        }
        try {
            lockHandle.close();
        } catch {
            continue;
        }
        try {
            await stageRoot.removeEntry(siblingName, { recursive: true });
        } catch {
            // Active sibling holding another handle or already removed; leave untouched.
        }
    }
}

const BROWSER_TIFF_STAGE_REGISTRY_LOCK = 'evb-opfs-tiff-stage-registry';

async function withTiffStageRegistryLock<T>(operation: () => Promise<T>): Promise<T> {
    const locks = typeof navigator !== 'undefined' ? navigator.locks : undefined;
    if (!locks || typeof locks.request !== 'function') {
        throw new DOMException('Web Locks API is unavailable for OPFS TIFF staging', 'NotSupportedError');
    }
    return await locks.request(BROWSER_TIFF_STAGE_REGISTRY_LOCK, { mode: 'exclusive' }, operation);
}

/**
 * Seekable OPFS Classic TIFF Deflate writer. Compresses 64-row RGBA8 strips
 * via Wasm horizontal differencing + fast Deflate, accounts for compressed page
 * + strip workspace within a byte budget, dynamically splits parts before
 * crossing `maxPartByteLength` (default `0xffffffff`), and keeps exclusive
 * `FileSystemSyncAccessHandle` ownership scoped to the session `.lock` plus
 * one active part at a time.
 */
export class BrowserTiffStageSession {
    private readonly rootDirectory: ISeekableOpfsDirectoryHandle;
    private readonly sessionId: string;
    private readonly compressStrip: TCompressTiffRgbaStrip;
    private readonly getEncoderMemoryBytes: (() => number) | undefined;
    private readonly maxPartBytes: bigint;
    private readonly maxPageWorkspaceBytes: number;

    private sessionDir: ISeekableOpfsDirectoryHandle | null = null;
    private lockHandle: ISeekableOpfsSyncAccessHandle | null = null;
    private activeHandle: ISeekableOpfsSyncAccessHandle | null = null;
    private activeFileName: string | null = null;
    private currentPartIndex = 0;
    private currentPartBytes = 0n;
    private currentPartPageCount = 0;
    private previousNextIfdPointerOffset: bigint | null = null;
    private scratchCreated = false;
    private disposed = false;

    public constructor(options: IBrowserTiffStageSessionOptions) {
        this.rootDirectory = options.rootDirectory;
        this.sessionId = options.sessionId;
        this.compressStrip = options.compressStrip;
        this.getEncoderMemoryBytes = options.getEncoderMemoryBytes;
        const limit = options.maxPartByteLength ?? CLASSIC_TIFF_MAX_BYTE_LENGTH;
        if (!Number.isSafeInteger(limit) || limit < Number(CLASSIC_TIFF_HEADER_BYTES) || limit > CLASSIC_TIFF_MAX_BYTE_LENGTH) {
            throw new RangeError(`Invalid Classic TIFF maxPartByteLength: ${limit}`);
        }
        this.maxPartBytes = BigInt(limit);
        const workspaceBudget = options.maxPageWorkspaceBytes ?? DEFAULT_BROWSER_TIFF_PAGE_WORKSPACE_BUDGET_BYTES;
        if (!Number.isSafeInteger(workspaceBudget) || workspaceBudget <= 0) {
            throw new RangeError(`Invalid TIFF page workspace budget: ${workspaceBudget}`);
        }
        this.maxPageWorkspaceBytes = workspaceBudget;
    }

    /** Whether this session created an OPFS staging directory that must be cleaned up. */
    public get hasCreatedScratch(): boolean {
        return this.scratchCreated;
    }

    private readEncoderMemoryBytes(): number {
        if (typeof this.getEncoderMemoryBytes !== 'function') {
            return 0;
        }
        const bytes = this.getEncoderMemoryBytes();
        return Number.isFinite(bytes) && bytes > 0 ? Math.trunc(bytes) : 0;
    }

    /**
     * Creates the OPFS session directory, locks `.lock` exclusively for the
     * session lifetime, reclaims unlocked abandoned sibling sessions, and opens
     * part 1 to confirm seekable sync-handle support.
     */
    public async open(): Promise<void> {
        if (this.disposed) {
            throw new Error('TIFF stage session is already disposed');
        }
        const { sessionDir, lockHandle } = await withTiffStageRegistryLock(async () => {
            const stageRoot = await this.rootDirectory.getDirectoryHandle(BROWSER_TIFF_STAGE_ROOT_DIR, { create: true });
            const dir = await stageRoot.getDirectoryHandle(this.sessionId, { create: true });
            this.scratchCreated = true;
            const lockFile = await dir.getFileHandle(BROWSER_TIFF_STAGE_LOCK_FILE, { create: true });
            if (typeof lockFile.createSyncAccessHandle !== 'function') {
                throw new DOMException('Seekable OPFS FileSystemSyncAccessHandle is unavailable', 'NotSupportedError');
            }
            const handle = await lockFile.createSyncAccessHandle();
            try {
                await reclaimAbandonedOpfsTiffStageSessions(stageRoot, this.sessionId);
            } catch (error) {
                try {
                    handle.close();
                } catch {
                    // Preserve the original open failure.
                }
                throw error;
            }
            return { sessionDir: dir, lockHandle: handle };
        });
        this.sessionDir = sessionDir;
        this.lockHandle = lockHandle;
        try {
            await this.openNextPart();
        } catch (error) {
            this.sessionDir = null;
            this.lockHandle = null;
            try {
                lockHandle.close();
            } catch {
                // Preserve the original open failure.
            }
            throw error;
        }
    }

    private async openNextPart(): Promise<void> {
        if (!this.sessionDir) {
            throw new Error('TIFF stage session has not been opened');
        }
        const nextPartIndex = this.currentPartIndex + 1;
        const fileName = buildStagePartFileName(nextPartIndex);
        const fileHandle = await this.sessionDir.getFileHandle(fileName, { create: true });
        if (typeof fileHandle.createSyncAccessHandle !== 'function') {
            throw new DOMException('Seekable OPFS FileSystemSyncAccessHandle is unavailable', 'NotSupportedError');
        }
        const syncHandle = await fileHandle.createSyncAccessHandle();
        try {
            if (typeof syncHandle.truncate === 'function') {
                syncHandle.truncate(0);
            }
            writeAllAt(syncHandle, createClassicTiffHeader(), 0n);
        } catch (error) {
            try {
                syncHandle.close();
            } catch {
                // Preserve the original write/truncate failure.
            }
            throw error;
        }
        this.activeHandle = syncHandle;
        this.activeFileName = fileName;
        this.currentPartIndex = nextPartIndex;
        this.currentPartBytes = CLASSIC_TIFF_HEADER_BYTES;
        this.currentPartPageCount = 0;
        this.previousNextIfdPointerOffset = null;
    }

    private finalizeActivePart(): IStagedTiffPart | null {
        const handle = this.activeHandle;
        const fileName = this.activeFileName;
        const partIndex = this.currentPartIndex;
        const pageCount = this.currentPartPageCount;
        const byteLength = Number(this.currentPartBytes);
        this.activeHandle = null;
        this.activeFileName = null;
        this.currentPartBytes = 0n;
        this.currentPartPageCount = 0;
        this.previousNextIfdPointerOffset = null;
        if (!handle || !fileName) {
            return null;
        }
        let flushError: unknown = null;
        try {
            handle.flush();
        } catch (error) {
            flushError = error;
        }
        try {
            handle.close();
        } catch (closeError) {
            throw new BrowserTiffStageCloseError(flushError ?? closeError);
        }
        if (flushError !== null) {
            throw flushError;
        }
        if (pageCount === 0) {
            return null;
        }
        return {
            partIndex,
            fileName,
            byteLength,
            pageCount,
        };
    }

    /**
     * Compresses one RGBA8 page into 64-row Deflate strips, verifies budget
     * and Classic TIFF 32-bit bounds, splits onto a new part if required, and
     * writes payloads + IFD + prior IFD link by position.
     */
    public async appendPage(page: IStagedTiffPageInput): Promise<{ completedPart: IStagedTiffPart | null }> {
        if (this.disposed || !this.activeHandle) {
            throw new Error('TIFF stage session is not open');
        }
        const { width, height, rgba } = page;
        if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width <= 0 || height <= 0) {
            throw new RangeError(`Invalid TIFF page dimensions: ${width}x${height}`);
        }
        const expectedBytes = width * height * 4;
        if (rgba.byteLength !== expectedBytes) {
            throw new RangeError(`Rendered TIFF page RGBA length ${rgba.byteLength} does not match ${width}x${height} (${expectedBytes})`);
        }

        const rowsPerStrip = Math.min(TIFF_DEFLATE_ROWS_PER_STRIP, height);
        const rowBytes = width * 4;
        const stripRawBytes = rowsPerStrip * rowBytes;
        // Account for the Wasm request buffer (1x), worst-case incompressible
        // encoder output Vec growth (1x old + 2x grown allocation), predictor
        // row buffer, and flate2/zlib-rs state, or the live Wasm linear-memory
        // high-water (whichever is greater).
        const stripWorkspaceReserveBytes = stripRawBytes * 4 + rowBytes + BROWSER_TIFF_FLATE_OVERHEAD_BYTES;
        let encoderMemoryHighWaterBytes = this.readEncoderMemoryBytes();
        let retainedCompressedBytes = 0;
        const initialChargedBytes = Math.max(stripWorkspaceReserveBytes, encoderMemoryHighWaterBytes);
        if (initialChargedBytes > this.maxPageWorkspaceBytes) {
            throw new BrowserTiffPageBudgetError(initialChargedBytes, this.maxPageWorkspaceBytes);
        }

        const compressedStrips: Uint8Array<ArrayBuffer>[] = [];
        const stripByteLengths: number[] = [];
        for (let row = 0; row < height; row += rowsPerStrip) {
            const stripRows = Math.min(rowsPerStrip, height - row);
            const stripStart = row * rowBytes;
            const stripEnd = stripStart + stripRows * rowBytes;
            const stripInputBytes = stripEnd - stripStart;
            const nextStripWorstOutputBytes = stripInputBytes + BROWSER_TIFF_FLATE_OVERHEAD_BYTES;
            const preEncodeChargedBytes =
                retainedCompressedBytes + nextStripWorstOutputBytes + Math.max(stripWorkspaceReserveBytes, encoderMemoryHighWaterBytes);
            if (preEncodeChargedBytes > this.maxPageWorkspaceBytes) {
                compressedStrips.length = 0;
                throw new BrowserTiffPageBudgetError(preEncodeChargedBytes, this.maxPageWorkspaceBytes);
            }
            const compressed = this.compressStrip(width, stripRows, rgba.subarray(stripStart, stripEnd));
            retainedCompressedBytes += compressed.byteLength;
            encoderMemoryHighWaterBytes = Math.max(encoderMemoryHighWaterBytes, this.readEncoderMemoryBytes());
            const chargedBytes = retainedCompressedBytes + Math.max(stripWorkspaceReserveBytes, encoderMemoryHighWaterBytes);
            if (chargedBytes > this.maxPageWorkspaceBytes) {
                compressedStrips.length = 0;
                throw new BrowserTiffPageBudgetError(chargedBytes, this.maxPageWorkspaceBytes);
            }
            compressedStrips.push(compressed);
            stripByteLengths.push(compressed.byteLength);
        }

        let completedPart: IStagedTiffPart | null = null;
        let layout = planClassicDeflateTiffPageLayout(this.currentPartBytes, {
            width,
            height,
            rowsPerStrip,
            stripByteLengths,
        });

        if (this.currentPartPageCount > 0 && layout.nextPartBytes > this.maxPartBytes) {
            completedPart = this.finalizeActivePart();
            await this.openNextPart();
            layout = planClassicDeflateTiffPageLayout(this.currentPartBytes, {
                width,
                height,
                rowsPerStrip,
                stripByteLengths,
            });
        }

        if (layout.nextPartBytes > this.maxPartBytes || layout.nextPartBytes > CLASSIC_TIFF_MAX_BYTE_LENGTH_BIGINT) {
            throw new BrowserTiffSinglePageLimitError();
        }

        const handle = this.activeHandle!;
        if (layout.payloadStart > this.currentPartBytes) {
            writeAllAt(handle, ONE_ZERO_BYTE, this.currentPartBytes);
        }
        for (let index = 0; index < compressedStrips.length; index += 1) {
            writeAllAt(handle, compressedStrips[index]!, layout.stripOffsets[index]!);
        }

        const ifdBlock = encodeClassicDeflateTiffIfdBlock({
            width,
            height,
            rowsPerStrip,
            ...(page.dpiX === undefined ? {} : { dpiX: page.dpiX }),
            ...(page.dpiY === undefined ? {} : { dpiY: page.dpiY }),
            stripOffsets: layout.stripOffsets,
            stripByteLengths,
            ifdOffset: layout.ifdOffset,
        });
        writeAllAt(handle, ifdBlock, layout.ifdOffset);

        const ifdOffsetBytes = encodeBigEndianUint32(layout.ifdOffset, 'TIFF IFD offset');
        if (this.previousNextIfdPointerOffset === null) {
            writeAllAt(handle, ifdOffsetBytes, 4n);
        } else {
            writeAllAt(handle, ifdOffsetBytes, this.previousNextIfdPointerOffset);
        }

        this.previousNextIfdPointerOffset = layout.nextIfdPointerOffset;
        this.currentPartBytes = layout.nextPartBytes;
        this.currentPartPageCount += 1;

        return { completedPart };
    }

    /** Flushes and closes the final active part so the host can stream-copy it to its destination. */
    public async finish(): Promise<{ completedPart: IStagedTiffPart | null }> {
        if (this.disposed) {
            return { completedPart: null };
        }
        const emptyFileName = this.currentPartPageCount === 0 ? this.activeFileName : null;
        const completedPart = this.finalizeActivePart();
        if (completedPart === null && emptyFileName !== null && this.sessionDir !== null) {
            await this.sessionDir.removeEntry(emptyFileName).catch(() => undefined);
        }
        return { completedPart };
    }

    /** Deletes an already-closed staged part file after it has been copied to its destination. */
    public async removePart(fileName: string): Promise<void> {
        if (!this.sessionDir) {
            return;
        }
        if (this.activeFileName === fileName && this.activeHandle !== null) {
            throw new Error(`Cannot remove staged TIFF part ${fileName} while its sync access handle is open`);
        }
        try {
            await this.sessionDir.removeEntry(fileName);
        } catch (error) {
            if (!isOpfsNotFoundError(error)) {
                throw error;
            }
        }
    }

    /**
     * Releases any live `FileSystemSyncAccessHandle` and removes the session's
     * OPFS staging directory. If `close()` throws, records the failure and
     * rethrows after cleanup attempts so the caller can terminate the worker
     * and confirm K1 lock release.
     */
    public async cleanup(): Promise<void> {
        this.disposed = true;
        let closeError: unknown = null;
        const handle = this.activeHandle;
        const lockHandle = this.lockHandle;
        this.activeHandle = null;
        this.lockHandle = null;
        this.activeFileName = null;
        this.sessionDir = null;
        this.currentPartBytes = 0n;
        this.currentPartPageCount = 0;
        this.previousNextIfdPointerOffset = null;

        for (const openHandle of [handle, lockHandle]) {
            if (openHandle !== null) {
                try {
                    openHandle.close();
                } catch (error) {
                    if (closeError === null) {
                        closeError = new BrowserTiffStageCloseError(error);
                    }
                }
            }
        }

        if (closeError === null) {
            await removeOpfsTiffStageSession(this.rootDirectory, this.sessionId);
            return;
        }
        // Still attempt best-effort removal, then surface the close failure so the host
        // terminates the worker and verifies K1 exclusive-handle release.
        await removeOpfsTiffStageSession(this.rootDirectory, this.sessionId, { maxAttempts: 1 }).catch(() => undefined);
        throw closeError;
    }
}
