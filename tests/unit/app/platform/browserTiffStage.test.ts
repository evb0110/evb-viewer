import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { createHash } from 'node:crypto';
import { inflateSync } from 'node:zlib';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import * as UTIF from 'utif';
import {
    BROWSER_RASTER_IO_WASM_PATH,
    encodeTiffRgbaStripDeflateWithWasm,
    loadBrowserRasterIoWasmTool,
    registerReadyBrowserRasterIoWasmModule,
    resetBrowserRasterIoWasmForTests,
} from '@app/platform/browser-api/browserRasterIoWasm';
import {
    BROWSER_TIFF_STAGE_LOCK_FILE,
    BROWSER_TIFF_STAGE_ROOT_DIR,
    BrowserTiffPageBudgetError,
    BrowserTiffSinglePageLimitError,
    BrowserTiffStageCloseError,
    BrowserTiffStageSession,
    removeOpfsTiffStageSession,
    type ISeekableOpfsDirectoryEntry,
    type ISeekableOpfsDirectoryHandle,
    type ISeekableOpfsFileHandle,
    type ISeekableOpfsSyncAccessHandle,
} from '@app/platform/browser-api/browserTiffStage';
import {
    copyOpfsStagedTiffPartToSink,
    openBrowserTiffStageClient,
    type IBrowserTiffStageClient,
} from '@app/platform/browser-api/browserTiffExportWorkerClient';
import * as browserTiffExportWorkerClient from '@app/platform/browser-api/browserTiffExportWorkerClient';
import {
    createBrowserImageExportCapability,
    exportRenderedPagesAsTiff,
} from '@app/platform/browser-api/createBrowserImageExportCapability';
import * as loadBrowserPdfDocumentModule from '@app/platform/browser-api/loadBrowserPdfDocument';
import * as createDjvuWorkerFromPathModule from '@app/platform/browser-api/createDjvuWorkerFromPath';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import * as browserFilePickerAdapter from '@app/platform/browser-api/browserFilePickerAdapter';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageNumber } from '@contracts/pageNumbers';

const rasterIoWasmBytes = new Uint8Array(readFileSync(resolve(process.cwd(), 'public/wasm/evb-raster-io.wasm')));
const rasterIoWasmModule = new WebAssembly.Module(rasterIoWasmBytes);

interface IInMemoryOpfsOptions {
    quotaBytes?: number;
    failClose?: boolean;
    shortWriteAfterBytes?: number;
    releaseLockedAfterRemoveAttempts?: number;
}

interface IInMemoryFileEntry {
    bytes: Uint8Array;
    locked: boolean;
    pendingLockReleaseAttempts: number;
}

class InMemoryOpfsDirectory implements ISeekableOpfsDirectoryHandle {
    public readonly directories = new Map<string, InMemoryOpfsDirectory>();
    public readonly files = new Map<string, IInMemoryFileEntry>();
    private readonly options: IInMemoryOpfsOptions;
    private readonly state: { totalWrittenBytes: number; openHandles: number };

    public constructor(options: IInMemoryOpfsOptions = {}, state = { totalWrittenBytes: 0, openHandles: 0 }) {
        this.options = options;
        this.state = state;
    }

    public get openHandleCount() {
        return this.state.openHandles;
    }

    public hasAnyFiles(): boolean {
        if (this.files.size > 0) {
            return true;
        }
        for (const child of this.directories.values()) {
            if (child.hasAnyFiles()) {
                return true;
            }
        }
        return false;
    }

    public hasAnyLockedEntries(): boolean {
        for (const file of this.files.values()) {
            if (file.locked) {
                return true;
            }
        }
        for (const child of this.directories.values()) {
            if (child.hasAnyLockedEntries()) {
                return true;
            }
        }
        return false;
    }

    public async *entries(): AsyncIterable<[string, ISeekableOpfsDirectoryEntry]> {
        for (const name of this.directories.keys()) {
            yield [name, { kind: 'directory', name }];
        }
        for (const name of this.files.keys()) {
            yield [name, { kind: 'file', name }];
        }
    }

    public async getDirectoryHandle(name: string, options?: { create?: boolean }): Promise<InMemoryOpfsDirectory> {
        let dir = this.directories.get(name);
        if (!dir) {
            if (!options?.create) {
                throw new DOMException(`Directory ${name} not found`, 'NotFoundError');
            }
            dir = new InMemoryOpfsDirectory(this.options, this.state);
            this.directories.set(name, dir);
        }
        return dir;
    }

    public async getFileHandle(name: string, options?: { create?: boolean }): Promise<ISeekableOpfsFileHandle> {
        let entry = this.files.get(name);
        if (!entry) {
            if (!options?.create) {
                throw new DOMException(`File ${name} not found`, 'NotFoundError');
            }
            entry = { bytes: new Uint8Array(0), locked: false, pendingLockReleaseAttempts: 0 };
            this.files.set(name, entry);
        }
        const dirOptions = this.options;
        const dirState = this.state;
        const fileEntry = entry;
        return {
            name,
            async getFile() {
                if (fileEntry.locked) {
                    throw new DOMException('Cannot read while sync access handle is open', 'NoModificationAllowedError');
                }
                const copy = new Uint8Array(fileEntry.bytes.byteLength);
                copy.set(fileEntry.bytes);
                return new File([copy], name, { type: 'image/tiff' });
            },
            async createSyncAccessHandle(): Promise<ISeekableOpfsSyncAccessHandle> {
                if (fileEntry.locked) {
                    throw new DOMException('Exclusive lock already held', 'NoModificationAllowedError');
                }
                fileEntry.locked = true;
                dirState.openHandles += 1;
                let closed = false;
                return {
                    write(buffer: BufferSource, writeOptions?: { at?: number }) {
                        if (closed) {
                            throw new DOMException('Sync access handle is closed', 'InvalidStateError');
                        }
                        const view =
                            buffer instanceof ArrayBuffer
                                ? new Uint8Array(buffer)
                                : new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
                        const at = writeOptions?.at ?? 0;
                        const end = at + view.byteLength;
                        if (dirOptions.quotaBytes !== undefined && dirState.totalWrittenBytes + view.byteLength > dirOptions.quotaBytes) {
                            throw new DOMException('OPFS storage quota exceeded', 'QuotaExceededError');
                        }
                        if (
                            dirOptions.shortWriteAfterBytes !== undefined &&
                            dirState.totalWrittenBytes >= dirOptions.shortWriteAfterBytes
                        ) {
                            return Math.max(0, view.byteLength - 1);
                        }
                        if (end > fileEntry.bytes.byteLength) {
                            const grown = new Uint8Array(end);
                            grown.set(fileEntry.bytes);
                            fileEntry.bytes = grown;
                        }
                        fileEntry.bytes.set(view, at);
                        dirState.totalWrittenBytes += view.byteLength;
                        return view.byteLength;
                    },
                    flush() {
                        if (closed) {
                            throw new DOMException('Sync access handle is closed', 'InvalidStateError');
                        }
                    },
                    truncate(newSize: number) {
                        if (closed) {
                            throw new DOMException('Sync access handle is closed', 'InvalidStateError');
                        }
                        fileEntry.bytes = fileEntry.bytes.slice(0, newSize);
                    },
                    close() {
                        if (closed) {
                            return;
                        }
                        if (dirOptions.failClose) {
                            fileEntry.pendingLockReleaseAttempts = dirOptions.releaseLockedAfterRemoveAttempts ?? 2;
                            throw new DOMException('Simulated sync access handle close failure', 'InvalidStateError');
                        }
                        closed = true;
                        fileEntry.locked = false;
                        dirState.openHandles -= 1;
                    },
                };
            },
        };
    }

    public async removeEntry(name: string, options?: { recursive?: boolean }): Promise<void> {
        const file = this.files.get(name);
        if (file) {
            if (file.locked) {
                if (file.pendingLockReleaseAttempts > 0) {
                    file.pendingLockReleaseAttempts -= 1;
                    if (file.pendingLockReleaseAttempts === 0) {
                        file.locked = false;
                        this.state.openHandles = Math.max(0, this.state.openHandles - 1);
                    }
                }
                if (file.locked) {
                    throw new DOMException('File is locked by an active sync access handle', 'NoModificationAllowedError');
                }
            }
            this.files.delete(name);
            return;
        }
        const dir = this.directories.get(name);
        if (dir) {
            if (!options?.recursive && (dir.files.size > 0 || dir.directories.size > 0)) {
                throw new DOMException('Directory is not empty', 'InvalidModificationError');
            }
            for (const childFile of dir.files.values()) {
                if (childFile.locked) {
                    if (childFile.pendingLockReleaseAttempts > 0) {
                        childFile.pendingLockReleaseAttempts -= 1;
                        if (childFile.pendingLockReleaseAttempts === 0) {
                            childFile.locked = false;
                            this.state.openHandles = Math.max(0, this.state.openHandles - 1);
                        }
                    }
                    if (childFile.locked) {
                        throw new DOMException('Directory contains a locked file', 'NoModificationAllowedError');
                    }
                }
            }
            this.directories.delete(name);
            return;
        }
        throw new DOMException(`Entry ${name} not found`, 'NotFoundError');
    }
}

interface IDecodedClassicTiffPage {
    width: number;
    height: number;
    compression: number;
    predictor: number;
    samplesPerPixel: number;
    bitsPerSample: number[];
    extraSamples: number;
    resolutionUnit: number;
    dpiX: number;
    dpiY: number;
    rowsPerStrip: number;
    stripCount: number;
    rgba: Uint8Array;
}

/**
 * Independent Classic TIFF reader that walks IFDs, inflates Adobe Deflate
 * strips with Node zlib, reverses horizontal differencing, and verifies tags.
 */
function decodeClassicDeflateTiffIndependently(bytes: Uint8Array): IDecodedClassicTiffPage[] {
    expect(bytes[0]).toBe(0x4d);
    expect(bytes[1]).toBe(0x4d);
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    expect(view.getUint16(2, false)).toBe(42);

    const pages: IDecodedClassicTiffPage[] = [];
    const seen = new Set<number>();
    let ifdOffset = view.getUint32(4, false);
    expect(ifdOffset).toBeGreaterThanOrEqual(8);

    while (ifdOffset !== 0) {
        expect(seen.has(ifdOffset)).toBe(false);
        seen.add(ifdOffset);
        expect(ifdOffset % 2).toBe(0);

        const count = view.getUint16(ifdOffset, false);
        const tags = new Map<number, { type: number; count: number; valueOffset: number; entryOffset: number }>();
        let prevTag = -1;
        for (let i = 0; i < count; i += 1) {
            const entryOffset = ifdOffset + 2 + i * 12;
            const tag = view.getUint16(entryOffset, false);
            expect(tag).toBeGreaterThan(prevTag);
            prevTag = tag;
            tags.set(tag, {
                type: view.getUint16(entryOffset + 2, false),
                count: view.getUint32(entryOffset + 4, false),
                valueOffset: view.getUint32(entryOffset + 8, false),
                entryOffset,
            });
        }

        const readShort = (tag: number) => view.getUint16(tags.get(tag)!.entryOffset + 8, false);
        const readLong = (tag: number) => tags.get(tag)!.valueOffset;
        const readLongArray = (tag: number) => {
            const entry = tags.get(tag)!;
            if (entry.count === 1) {
                return [entry.valueOffset];
            }
            return Array.from({ length: entry.count }, (_, i) => view.getUint32(entry.valueOffset + i * 4, false));
        };
        const readRational = (tag: number) => {
            const offset = tags.get(tag)!.valueOffset;
            return view.getUint32(offset, false) / view.getUint32(offset + 4, false);
        };

        const width = readLong(256);
        const height = readLong(257);
        const bpsOffset = tags.get(258)!.valueOffset;
        const bitsPerSample = Array.from({ length: 4 }, (_, i) => view.getUint16(bpsOffset + i * 2, false));
        const compression = readShort(259);
        const stripOffsets = readLongArray(273);
        const samplesPerPixel = readShort(277);
        const rowsPerStrip = readLong(278);
        const stripByteCounts = readLongArray(279);
        const dpiX = readRational(282);
        const dpiY = readRational(283);
        const resolutionUnit = readShort(296);
        const predictor = readShort(317);
        const extraSamples = readShort(338);

        expect(stripOffsets.length).toBe(stripByteCounts.length);
        const rowBytes = width * 4;
        const rgba = new Uint8Array(rowBytes * height);
        let rowCursor = 0;
        for (let s = 0; s < stripOffsets.length; s += 1) {
            const compressed = bytes.subarray(stripOffsets[s]!, stripOffsets[s]! + stripByteCounts[s]!);
            const inflated = new Uint8Array(inflateSync(compressed));
            const stripRows = Math.min(rowsPerStrip, height - rowCursor);
            expect(inflated.byteLength).toBe(stripRows * rowBytes);
            for (let r = 0; r < stripRows; r += 1) {
                const srcOff = r * rowBytes;
                const dstOff = (rowCursor + r) * rowBytes;
                for (let c = 0; c < 4; c += 1) {
                    rgba[dstOff + c] = inflated[srcOff + c]!;
                }
                for (let x = 4; x < rowBytes; x += 1) {
                    rgba[dstOff + x] = (inflated[srcOff + x]! + rgba[dstOff + x - 4]!) & 0xff;
                }
            }
            rowCursor += stripRows;
        }
        expect(rowCursor).toBe(height);

        pages.push({
            width,
            height,
            compression,
            predictor,
            samplesPerPixel,
            bitsPerSample,
            extraSamples,
            resolutionUnit,
            dpiX,
            dpiY,
            rowsPerStrip,
            stripCount: stripOffsets.length,
            rgba,
        });

        ifdOffset = view.getUint32(ifdOffset + 2 + count * 12, false);
    }

    return pages;
}

function makePatternRgba(width: number, height: number, seed: number): Uint8Array {
    const rgba = new Uint8Array(width * height * 4);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const idx = (y * width + x) * 4;
            const alpha = (x + y + seed) & 0xff;
            rgba[idx] = Math.round((((x * 3 + seed * 17) & 0xff) * alpha) / 255);
            rgba[idx + 1] = Math.round((((y * 5 + seed * 31) & 0xff) * alpha) / 255);
            rgba[idx + 2] = Math.round(((((x ^ y) + seed * 13) & 0xff) * alpha) / 255);
            rgba[idx + 3] = alpha;
        }
    }
    return rgba;
}

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

function createStageClientBackedByOpfs(
    root: InMemoryOpfsDirectory,
    compressStrip: (width: number, height: number, rgba: Uint8Array) => Uint8Array<ArrayBuffer>,
    options: {
        sessionId: string;
        maxPartByteLength?: number;
        maxPageWorkspaceBytes?: number;
        signal?: AbortSignal;
    },
): IBrowserTiffStageClient {
    const session = new BrowserTiffStageSession({
        rootDirectory: root,
        sessionId: options.sessionId,
        compressStrip,
        ...(options.maxPartByteLength === undefined ? {} : { maxPartByteLength: options.maxPartByteLength }),
        ...(options.maxPageWorkspaceBytes === undefined ? {} : { maxPageWorkspaceBytes: options.maxPageWorkspaceBytes }),
    });
    let opened = false;
    const ensureOpen = async () => {
        if (!opened) {
            await session.open();
            opened = true;
        }
    };
    return {
        sessionId: options.sessionId,
        async appendPage(page) {
            options.signal?.throwIfAborted();
            await ensureOpen();
            return session.appendPage(page);
        },
        async finish() {
            options.signal?.throwIfAborted();
            await ensureOpen();
            return session.finish();
        },
        async copyStagedPartToSink(fileName, sink, signal) {
            return copyOpfsStagedTiffPartToSink(root, options.sessionId, fileName, sink, signal ?? options.signal);
        },
        async removePart(fileName) {
            await session.removePart(fileName);
        },
        async dispose() {
            await session.cleanup();
        },
    };
}

function createInProcessLockManager() {
    const tails = new Map<string, Promise<void>>();
    return {
        request<T>(name: string, _options: unknown, callback: () => Promise<T> | T): Promise<T> {
            const prior = tails.get(name) ?? Promise.resolve();
            let release!: () => void;
            const next = new Promise<void>((resolve) => {
                release = resolve;
            });
            tails.set(
                name,
                prior.then(() => next),
            );
            return prior.then(async () => {
                try {
                    return await callback();
                } finally {
                    release();
                }
            });
        },
    };
}

describe('browser multi-page Deflate TIFF OPFS staging (W06-3)', () => {
    beforeEach(() => {
        resetBrowserRasterIoWasmForTests();
        registerReadyBrowserRasterIoWasmModule(BROWSER_RASTER_IO_WASM_PATH, rasterIoWasmModule);
        vi.stubGlobal('navigator', { locks: createInProcessLockManager() });
    });

    afterEach(() => {
        vi.unstubAllGlobals();
    });

    it('preserves exact RGBA pixels, all 256 alpha values, multi-strip + single-strip pages, and unequal DPI axes', async () => {
        const tool = await loadBrowserRasterIoWasmTool();
        const root = new InMemoryOpfsDirectory();
        const session = new BrowserTiffStageSession({
            rootDirectory: root,
            sessionId: 'session-exact',
            compressStrip: (w, h, rgba) => encodeTiffRgbaStripDeflateWithWasm(tool, w, h, rgba),
        });
        await session.open();

        // Page 1: 500x300 (multi-strip: ceil(300/64)=5 strips) with all 256 alpha values and unequal 240x360 DPI.
        const page1Rgba = makePatternRgba(500, 300, 1);
        // Page 2: 37x23 (single-strip: inline StripOffsets/StripByteCounts) with fractional DPI 150.5x300.25.
        const page2Rgba = makePatternRgba(37, 23, 2);

        const r1 = await session.appendPage({ width: 500, height: 300, dpiX: 240, dpiY: 360, rgba: page1Rgba });
        expect(r1.completedPart).toBeNull();
        const r2 = await session.appendPage({ width: 37, height: 23, dpiX: 150.5, dpiY: 300.25, rgba: page2Rgba });
        expect(r2.completedPart).toBeNull();

        const finished = await session.finish();
        expect(finished.completedPart).not.toBeNull();
        // Part file handle is closed so the host can stream it; session `.lock` stays held until cleanup().
        expect(root.openHandleCount).toBe(1);

        const stageDir = await (await root.getDirectoryHandle(BROWSER_TIFF_STAGE_ROOT_DIR)).getDirectoryHandle('session-exact');
        const tiffBytes = new Uint8Array(
            await (await (await stageDir.getFileHandle(finished.completedPart!.fileName)).getFile()).arrayBuffer(),
        );

        // Significantly smaller than uncompressed RGBA (500*300*4 + 37*23*4 = 603,404 bytes).
        expect(tiffBytes.byteLength).toBeLessThan(page1Rgba.byteLength + page2Rgba.byteLength);

        const decoded = decodeClassicDeflateTiffIndependently(tiffBytes);
        expect(decoded).toHaveLength(2);
        expect(decoded[0]!.width).toBe(500);
        expect(decoded[0]!.height).toBe(300);
        expect(decoded[0]!.compression).toBe(8);
        expect(decoded[0]!.predictor).toBe(2);
        expect(decoded[0]!.samplesPerPixel).toBe(4);
        expect(decoded[0]!.bitsPerSample).toEqual([8, 8, 8, 8]);
        expect(decoded[0]!.extraSamples).toBe(2);
        expect(decoded[0]!.resolutionUnit).toBe(2);
        expect(decoded[0]!.dpiX).toBe(240);
        expect(decoded[0]!.dpiY).toBe(360);
        expect(decoded[0]!.rowsPerStrip).toBe(64);
        expect(decoded[0]!.stripCount).toBe(5);
        expect(sha256(decoded[0]!.rgba)).toBe(sha256(page1Rgba));

        expect(decoded[1]!.width).toBe(37);
        expect(decoded[1]!.height).toBe(23);
        expect(decoded[1]!.stripCount).toBe(1);
        expect(decoded[1]!.dpiX).toBeCloseTo(150.5, 4);
        expect(decoded[1]!.dpiY).toBeCloseTo(300.25, 4);
        expect(sha256(decoded[1]!.rgba)).toBe(sha256(page2Rgba));

        // Verify UTIF also parses our IFDs cleanly.
        const utifFrames = UTIF.decode(tiffBytes);
        expect(utifFrames).toHaveLength(2);
        expect(utifFrames[0]!.t256).toEqual([500]);
        expect(utifFrames[0]!.t257).toEqual([300]);
        expect(utifFrames[0]!.t259).toEqual([8]);
        expect(utifFrames[0]!.t317).toEqual([2]);
        // Unassociated (straight) alpha, as Canvas getImageData returns it.
        expect(utifFrames.map((frame) => frame.t338)).toEqual([[2], [2]]);

        await session.cleanup();
        expect(root.openHandleCount).toBe(0);
        expect(root.hasAnyFiles()).toBe(false);
    });

    it('dynamically splits parts at a low test limit, keeps ordinary name for 1-part, and uses -part-001 naming for split results on both handle and document-store destinations', async () => {
        const tool = await loadBrowserRasterIoWasmTool();
        const compress = (w: number, h: number, rgba: Uint8Array) => encodeTiffRgbaStripDeflateWithWasm(tool, w, h, rgba);
        const pages = [1, 2, 3, 4].map((pageNumber) => ({
            pageNumber,
            width: 120,
            height: 90,
            dataLength: 120 * 90 * 4,
            dpiX: 300,
            dpiY: 300,
            rgba: makePatternRgba(120, 90, pageNumber * 19),
        }));

        // Measure each single-page compressed part size so splitLimit fits any 1 page cleanly
        // while guaranteeing 2 pages exceed the limit and trigger dynamic part splitting.
        let maxSinglePageBytes = 0;
        for (const page of pages) {
            const probeRoot = new InMemoryOpfsDirectory();
            const probeSession = new BrowserTiffStageSession({
                rootDirectory: probeRoot,
                sessionId: `probe-${page.pageNumber}`,
                compressStrip: compress,
            });
            await probeSession.open();
            await probeSession.appendPage({ width: page.width, height: page.height, rgba: page.rgba });
            const probePart = (await probeSession.finish()).completedPart!;
            await probeSession.cleanup();
            maxSinglePageBytes = Math.max(maxSinglePageBytes, probePart.byteLength);
        }
        const splitLimit = maxSinglePageBytes + 64;

        const capturedFiles: Array<{ fileName: string; bytes: Uint8Array; isHandle: boolean }> = [];
        let refSeq = 0;
        const createSpy = vi.spyOn(browserDocumentStore, 'createStoredDocument').mockImplementation(async (name) => {
            refSeq += 1;
            return requireDocumentRef(`browser://documents/tiff-out-${refSeq}-${name}`);
        });
        const replaceSpy = vi.spyOn(browserDocumentStore, 'replaceWithHandleBackedDocument').mockResolvedValue(undefined);
        const touchSpy = vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        const removeSpy = vi.spyOn(browserDocumentStore, 'remove').mockResolvedValue(undefined);
        const sinkSpy = vi.spyOn(browserFilePickerAdapter, 'openBrowserOutputSink').mockImplementation(async (target) => {
            const chunks: Uint8Array[] = [];
            return {
                write: async (chunk) => {
                    chunks.push(chunk.slice());
                },
                close: async () => {
                    capturedFiles.push({
                        fileName: target.fileName,
                        bytes: new Uint8Array(Buffer.concat(chunks)),
                        isHandle: 'handle' in target,
                    });
                },
                abort: async () => true,
            };
        });

        try {
            // 1. One-part download (document-store) destination keeps ordinary name.
            const onePartRoot = new InMemoryOpfsDirectory();
            const onePartResult = await exportRenderedPagesAsTiff(
                pages.slice(0, 2),
                async (pageNumber) => {
                    const p = pages.find((x) => x.pageNumber === pageNumber)!;
                    return { width: p.width, height: p.height, rgba: p.rgba };
                },
                { kind: 'download' },
                'book.tif',
                undefined,
                {
                    openStageClient: async () => createStageClientBackedByOpfs(onePartRoot, compress, { sessionId: 'one-part' }),
                },
            );
            expect(onePartResult.success).toBe(true);
            expect(onePartResult.outputPaths).toHaveLength(1);
            expect(capturedFiles.map((f) => f.fileName)).toEqual(['book.tif']);
            expect(capturedFiles[0]!.isHandle).toBe(false);
            expect(decodeClassicDeflateTiffIndependently(capturedFiles[0]!.bytes)).toHaveLength(2);
            expect(onePartRoot.hasAnyFiles()).toBe(false);
            expect(onePartRoot.openHandleCount).toBe(0);

            // 2. Multi-part split on directory (handle) destination gets -part-001..-part-004 naming.
            capturedFiles.length = 0;
            const splitRoot = new InMemoryOpfsDirectory();
            const directoryEntries = new Map<string, FileSystemFileHandle>();
            const mockDirectory = {
                getFileHandle: vi.fn(async (name: string, opts?: { create?: boolean }) => {
                    let existing = directoryEntries.get(name);
                    if (!existing) {
                        if (!opts?.create) {
                            throw new DOMException('Not found', 'NotFoundError');
                        }
                        existing = {
                            name,
                            getFile: async () => new File([], name),
                            isSameEntry: async (other: FileSystemHandle) => other === existing,
                        } as unknown as FileSystemFileHandle;
                        directoryEntries.set(name, existing);
                    }
                    return existing;
                }),
                removeEntry: vi.fn(async (name: string) => {
                    directoryEntries.delete(name);
                }),
            } as unknown as FileSystemDirectoryHandle;

            const splitResult = await exportRenderedPagesAsTiff(
                pages,
                async (pageNumber) => {
                    const p = pages.find((x) => x.pageNumber === pageNumber)!;
                    return { width: p.width, height: p.height, rgba: p.rgba };
                },
                { kind: 'directory', directory: mockDirectory },
                'book.tif',
                undefined,
                {
                    openStageClient: async () =>
                        createStageClientBackedByOpfs(splitRoot, compress, {
                            sessionId: 'split-parts',
                            maxPartByteLength: splitLimit,
                        }),
                },
            );
            expect(splitResult.success).toBe(true);
            expect(splitResult.outputPaths).toHaveLength(4);
            expect(capturedFiles.map((f) => f.fileName)).toEqual([
                'book-part-001.tif',
                'book-part-002.tif',
                'book-part-003.tif',
                'book-part-004.tif',
            ]);
            expect(capturedFiles.every((f) => f.isHandle)).toBe(true);
            const allDecoded = capturedFiles.flatMap((file) => {
                expect(file.bytes.byteLength).toBeLessThanOrEqual(splitLimit);
                return decodeClassicDeflateTiffIndependently(file.bytes);
            });
            expect(allDecoded).toHaveLength(4);
            for (let i = 0; i < pages.length; i += 1) {
                expect(sha256(allDecoded[i]!.rgba)).toBe(sha256(pages[i]!.rgba));
            }
            expect(splitRoot.hasAnyFiles()).toBe(false);
            expect(splitRoot.openHandleCount).toBe(0);

            // 3. Multi-part split on download (document-store) destination also gets -part-001..-part-004 naming.
            capturedFiles.length = 0;
            const splitStoreRoot = new InMemoryOpfsDirectory();
            const splitStoreResult = await exportRenderedPagesAsTiff(
                pages,
                async (pageNumber) => {
                    const p = pages.find((x) => x.pageNumber === pageNumber)!;
                    return { width: p.width, height: p.height, rgba: p.rgba };
                },
                { kind: 'download' },
                'book.tif',
                undefined,
                {
                    openStageClient: async () =>
                        createStageClientBackedByOpfs(splitStoreRoot, compress, {
                            sessionId: 'split-store-parts',
                            maxPartByteLength: splitLimit,
                        }),
                },
            );
            expect(splitStoreResult.success).toBe(true);
            expect(splitStoreResult.outputPaths).toHaveLength(4);
            expect(capturedFiles.map((f) => f.fileName)).toEqual([
                'book-part-001.tif',
                'book-part-002.tif',
                'book-part-003.tif',
                'book-part-004.tif',
            ]);
            expect(capturedFiles.every((f) => !f.isHandle)).toBe(true);
            expect(splitStoreRoot.hasAnyFiles()).toBe(false);
            expect(splitStoreRoot.openHandleCount).toBe(0);
        } finally {
            createSpy.mockRestore();
            replaceSpy.mockRestore();
            touchSpy.mockRestore();
            removeSpy.mockRestore();
            sinkSpy.mockRestore();
        }
    });

    it('rejects oversized single page and workspace-budget violations and cleans up OPFS handles and files', async () => {
        const tool = await loadBrowserRasterIoWasmTool();
        const compress = (w: number, h: number, rgba: Uint8Array) => encodeTiffRgbaStripDeflateWithWasm(tool, w, h, rgba);
        const rgba = makePatternRgba(64, 64, 7);

        // Single page cannot fit empty part.
        const limitRoot = new InMemoryOpfsDirectory();
        const limitSession = new BrowserTiffStageSession({
            rootDirectory: limitRoot,
            sessionId: 'oversized',
            compressStrip: compress,
            maxPartByteLength: 64,
        });
        await limitSession.open();
        await expect(limitSession.appendPage({ width: 64, height: 64, rgba })).rejects.toBeInstanceOf(BrowserTiffSinglePageLimitError);
        await limitSession.cleanup();
        expect(limitRoot.openHandleCount).toBe(0);
        expect(limitRoot.hasAnyFiles()).toBe(false);

        // Page exceeds workspace byte budget.
        const budgetRoot = new InMemoryOpfsDirectory();
        const budgetSession = new BrowserTiffStageSession({
            rootDirectory: budgetRoot,
            sessionId: 'over-budget',
            compressStrip: compress,
            maxPageWorkspaceBytes: 1024,
        });
        await budgetSession.open();
        await expect(budgetSession.appendPage({ width: 64, height: 64, rgba })).rejects.toBeInstanceOf(BrowserTiffPageBudgetError);
        await budgetSession.cleanup();
        expect(budgetRoot.openHandleCount).toBe(0);
        expect(budgetRoot.hasAnyFiles()).toBe(false);
    });

    it('releases exclusive OPFS handle and deletes stage on QuotaExceededError, failed close(), cancellation, and failed destination sink.close()', async () => {
        const tool = await loadBrowserRasterIoWasmTool();
        const compress = (w: number, h: number, rgba: Uint8Array) => encodeTiffRgbaStripDeflateWithWasm(tool, w, h, rgba);
        const rgba = makePatternRgba(128, 128, 3);

        // 1. QuotaExceededError during write.
        const quotaRoot = new InMemoryOpfsDirectory({ quotaBytes: 256 });
        const quotaSession = new BrowserTiffStageSession({
            rootDirectory: quotaRoot,
            sessionId: 'quota-hit',
            compressStrip: compress,
        });
        await quotaSession.open();
        await expect(quotaSession.appendPage({ width: 128, height: 128, rgba })).rejects.toMatchObject({ name: 'QuotaExceededError' });
        await quotaSession.cleanup();
        expect(quotaRoot.openHandleCount).toBe(0);
        expect(quotaRoot.hasAnyFiles()).toBe(false);

        // 2. Failed syncHandle.close() -> surfaces BrowserTiffStageCloseError, then K1 retry confirms lock release & deletion.
        const closeFailRoot = new InMemoryOpfsDirectory({ failClose: true, releaseLockedAfterRemoveAttempts: 3 });
        const closeFailSession = new BrowserTiffStageSession({
            rootDirectory: closeFailRoot,
            sessionId: 'close-fail',
            compressStrip: compress,
        });
        await closeFailSession.open();
        await closeFailSession.appendPage({ width: 128, height: 128, rgba });
        await expect(closeFailSession.finish()).rejects.toBeInstanceOf(BrowserTiffStageCloseError);
        await expect(closeFailSession.cleanup()).rejects.toBeInstanceOf(BrowserTiffStageCloseError);
        // Simulate K1 host retry after worker termination releases the exclusive locks.
        await removeOpfsTiffStageSession(closeFailRoot, 'close-fail', { maxAttempts: 5, baseDelayMs: 1 });
        expect(closeFailRoot.hasAnyLockedEntries()).toBe(false);
        expect(closeFailRoot.hasAnyFiles()).toBe(false);

        // 3. Cancellation mid-export cleans up OPFS stage and releases prior store entries.
        const cancelRoot = new InMemoryOpfsDirectory();
        const controller = new AbortController();
        const descriptors = [1, 2].map((pageNumber) => ({
            pageNumber,
            width: 32,
            height: 32,
            dataLength: 32 * 32 * 4,
            dpiX: 150,
            dpiY: 150,
        }));
        await expect(
            exportRenderedPagesAsTiff(
                descriptors,
                async (pageNumber) => {
                    if (pageNumber === 2) {
                        controller.abort(new DOMException('User canceled', 'AbortError'));
                    }
                    return { width: 32, height: 32, rgba: makePatternRgba(32, 32, pageNumber) };
                },
                { kind: 'download' },
                'cancel.tif',
                undefined,
                {
                    signal: controller.signal,
                    openStageClient: async () =>
                        createStageClientBackedByOpfs(cancelRoot, compress, {
                            sessionId: 'canceled-export',
                            signal: controller.signal,
                        }),
                },
            ),
        ).rejects.toMatchObject({ name: 'AbortError' });
        expect(cancelRoot.openHandleCount).toBe(0);
        expect(cancelRoot.hasAnyFiles()).toBe(false);

        // 4. Failed destination sink.close() cleans up OPFS stage AND removes transient stagingRef / empty directory handle.
        const sinkCloseRoot = new InMemoryOpfsDirectory();
        const transientRef = requireDocumentRef('browser://documents/failed-close-stage');
        const createSpy = vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(transientRef);
        const removeSpy = vi.spyOn(browserDocumentStore, 'remove').mockResolvedValue(undefined);
        const sinkSpy = vi.spyOn(browserFilePickerAdapter, 'openBrowserOutputSink').mockResolvedValue({
            write: async () => undefined,
            close: async () => {
                throw new Error('Simulated destination close failure');
            },
            abort: async () => true,
        });
        try {
            await expect(
                exportRenderedPagesAsTiff(
                    descriptors.slice(0, 1),
                    async () => ({ width: 32, height: 32, rgba: makePatternRgba(32, 32, 5) }),
                    { kind: 'download' },
                    'fail-close.tif',
                    undefined,
                    {
                        openStageClient: async () =>
                            createStageClientBackedByOpfs(sinkCloseRoot, compress, { sessionId: 'sink-close-fail' }),
                    },
                ),
            ).rejects.toThrow('Simulated destination close failure');
            expect(removeSpy).toHaveBeenCalledWith(transientRef);
            expect(sinkCloseRoot.openHandleCount).toBe(0);
            expect(sinkCloseRoot.hasAnyFiles()).toBe(false);

            // Handle destination failed close also removes empty directory entry and OPFS stage.
            const handleCloseRoot = new InMemoryOpfsDirectory();
            const entries = new Map<string, FileSystemFileHandle>();
            const emptyFile = new File([], 'fail-handle.tif', { lastModified: 12345 });
            const mockDir = {
                getFileHandle: vi.fn(async (name: string, opts?: { create?: boolean }) => {
                    let existing = entries.get(name);
                    if (!existing) {
                        if (!opts?.create) {
                            throw new DOMException('Not found', 'NotFoundError');
                        }
                        existing = {
                            name,
                            getFile: async () => emptyFile,
                            isSameEntry: async (other: FileSystemHandle) => other === existing,
                        } as unknown as FileSystemFileHandle;
                        entries.set(name, existing);
                    }
                    return existing;
                }),
                removeEntry: vi.fn(async (name: string) => {
                    entries.delete(name);
                }),
            } as unknown as FileSystemDirectoryHandle;

            await expect(
                exportRenderedPagesAsTiff(
                    descriptors.slice(0, 1),
                    async () => ({ width: 32, height: 32, rgba: makePatternRgba(32, 32, 6) }),
                    { kind: 'directory', directory: mockDir },
                    'fail-handle.tif',
                    undefined,
                    {
                        openStageClient: async () =>
                            createStageClientBackedByOpfs(handleCloseRoot, compress, { sessionId: 'handle-close-fail' }),
                    },
                ),
            ).rejects.toThrow('Simulated destination close failure');
            expect(entries.size).toBe(0);
            expect(handleCloseRoot.openHandleCount).toBe(0);
            expect(handleCloseRoot.hasAnyFiles()).toBe(false);
        } finally {
            createSpy.mockRestore();
            removeSpy.mockRestore();
            sinkSpy.mockRestore();
        }
    });

    it('falls back cleanly to the forward uncompressed writer when seekable OPFS staging is unavailable', async () => {
        const descriptors = [1, 2].map((pageNumber) => ({
            pageNumber,
            width: 16,
            height: 12,
            dataLength: 16 * 12 * 4,
            dpiX: 200,
            dpiY: 200,
        }));
        const pages = new Map<number, Uint8Array>([
            [1, makePatternRgba(16, 12, 10)],
            [2, makePatternRgba(16, 12, 20)],
        ]);
        let outputBytes = new Uint8Array();
        const ref = requireDocumentRef('browser://documents/fallback-tiff');
        const createSpy = vi.spyOn(browserDocumentStore, 'createStoredDocument').mockResolvedValue(ref);
        const touchSpy = vi.spyOn(browserDocumentStore, 'touchRecentFile').mockResolvedValue(undefined);
        const sinkSpy = vi.spyOn(browserFilePickerAdapter, 'openBrowserOutputSink').mockImplementation(async () => {
            const chunks: Uint8Array[] = [];
            return {
                write: async (chunk) => {
                    chunks.push(chunk.slice());
                },
                close: async () => {
                    outputBytes = new Uint8Array(Buffer.concat(chunks));
                },
                abort: async () => true,
            };
        });
        try {
            const result = await exportRenderedPagesAsTiff(
                descriptors,
                async (pageNumber) => ({ width: 16, height: 12, rgba: pages.get(pageNumber)! }),
                { kind: 'download' },
                'fallback.tif',
                undefined,
                { openStageClient: async () => null },
            );
            expect(result.success).toBe(true);
            const frames = UTIF.decode(outputBytes);
            expect(frames).toHaveLength(2);
            // Forward writer uses uncompressed TIFF (Compression = 1).
            expect(frames[0]!.t259).toEqual([1]);
            expect(frames[1]!.t259).toEqual([1]);
            UTIF.decodeImage(outputBytes, frames[0]!);
            UTIF.decodeImage(outputBytes, frames[1]!);
            expect(new Uint8Array(UTIF.toRGBA8(frames[0]!))).toEqual(pages.get(1));
            expect(new Uint8Array(UTIF.toRGBA8(frames[1]!))).toEqual(pages.get(2));
        } finally {
            createSpy.mockRestore();
            touchSpy.mockRestore();
            sinkSpy.mockRestore();
        }
    });

    it('reclaims unlocked abandoned OPFS sessions on stage open while preserving active locked siblings (S4)', async () => {
        const tool = await loadBrowserRasterIoWasmTool();
        const compress = (w: number, h: number, rgba: Uint8Array) => encodeTiffRgbaStripDeflateWithWasm(tool, w, h, rgba);
        const root = new InMemoryOpfsDirectory();

        // 1. Open an active concurrent session holding its exclusive `.lock`.
        const activeSession = new BrowserTiffStageSession({
            rootDirectory: root,
            sessionId: 'session-active',
            compressStrip: compress,
        });
        await activeSession.open();
        await activeSession.appendPage({ width: 32, height: 24, rgba: makePatternRgba(32, 24, 1) });

        // 2. Plant an unlocked abandoned session directory (simulating a crashed tab).
        const stageRoot = await root.getDirectoryHandle(BROWSER_TIFF_STAGE_ROOT_DIR, { create: true });
        const abandonedDir = await stageRoot.getDirectoryHandle('session-abandoned', { create: true });
        await abandonedDir.getFileHandle(BROWSER_TIFF_STAGE_LOCK_FILE, { create: true });
        await abandonedDir.getFileHandle('part-001.tif', { create: true });

        // 3. Opening a second session reclaims the abandoned directory without touching the active sibling.
        const nextSession = new BrowserTiffStageSession({
            rootDirectory: root,
            sessionId: 'session-next',
            compressStrip: compress,
        });
        await nextSession.open();
        expect(stageRoot.directories.has('session-abandoned')).toBe(false);
        expect(stageRoot.directories.has('session-active')).toBe(true);
        expect(stageRoot.directories.has('session-next')).toBe(true);

        // 4. Even after activeSession.finish() closes part-001.tif for host streaming, `.lock` keeps it protected.
        const finished = await activeSession.finish();
        expect(finished.completedPart).not.toBeNull();
        const thirdSession = new BrowserTiffStageSession({
            rootDirectory: root,
            sessionId: 'session-third',
            compressStrip: compress,
        });
        await thirdSession.open();
        expect(stageRoot.directories.has('session-active')).toBe(true);

        await thirdSession.cleanup();
        await nextSession.cleanup();
        await activeSession.cleanup();
        expect(root.openHandleCount).toBe(0);
        expect(root.hasAnyFiles()).toBe(false);
    });

    it('falls back only on positive unavailability (available: false) and propagates quota/staging and post-scratch cleanup failures (S5)', async () => {
        type TStartReply =
            | { ok: true; available: boolean; createdScratch?: boolean }
            | { ok: false; error: string; errorName?: string; errorCode?: string };

        const runWithMockWorker = async (
            startReply: TStartReply,
            storageOptions: { failRemove?: boolean; failGetDirectory?: boolean } = {},
        ) => {
            let terminateCalls = 0;
            let removeEntryCalls = 0;
            class MockTiffWorker extends EventTarget implements Worker {
                public onerror: ((this: AbstractWorker, event: ErrorEvent) => unknown) | null = null;
                public onmessage: ((this: Worker, event: MessageEvent) => unknown) | null = null;
                public onmessageerror: ((this: Worker, event: MessageEvent) => unknown) | null = null;

                public postMessage(message: unknown) {
                    const req = message as { id?: number; type?: string };
                    if (typeof req?.id !== 'number') {
                        return;
                    }
                    queueMicrotask(() => {
                        if (req.type === 'start') {
                            this.dispatchEvent(new MessageEvent('message', { data: { id: req.id, ...startReply } }));
                        } else if (req.type === 'cleanup') {
                            this.dispatchEvent(new MessageEvent('message', { data: { id: req.id, ok: true } }));
                        }
                    });
                }

                public terminate() {
                    terminateCalls += 1;
                }
            }

            const mockStageRoot: ISeekableOpfsDirectoryHandle = {
                getDirectoryHandle: async () => mockStageRoot,
                getFileHandle: async () => {
                    throw new DOMException('Not found', 'NotFoundError');
                },
                removeEntry: async () => {
                    removeEntryCalls += 1;
                    if (storageOptions.failRemove) {
                        throw new Error('Host OPFS cleanup failed');
                    }
                },
            };
            const mockRoot: ISeekableOpfsDirectoryHandle = {
                getDirectoryHandle: async () => mockStageRoot,
                getFileHandle: async () => {
                    throw new DOMException('Not found', 'NotFoundError');
                },
                removeEntry: async () => undefined,
            };

            vi.stubGlobal('window', {});
            vi.stubGlobal('Worker', MockTiffWorker);
            vi.stubGlobal('navigator', {
                storage: {
                    getDirectory: async () => {
                        if (storageOptions.failGetDirectory) {
                            throw new DOMException('OPFS blocked', 'SecurityError');
                        }
                        return mockRoot;
                    },
                },
            });
            try {
                const client = await openBrowserTiffStageClient();
                return { client, terminateCalls, removeEntryCalls };
            } finally {
                vi.unstubAllGlobals();
            }
        };

        // 1. Positive unavailability with no scratch created -> returns null cleanly even if OPFS getDirectory is blocked.
        const unavailableNoScratch = await runWithMockWorker(
            { ok: true, available: false, createdScratch: false },
            { failGetDirectory: true },
        );
        expect(unavailableNoScratch.client).toBeNull();
        expect(unavailableNoScratch.terminateCalls).toBe(1);
        expect(unavailableNoScratch.removeEntryCalls).toBe(0);

        // 2. Positive unavailability after creating scratch -> verifies host cleanup, returns null if clean.
        const unavailableWithScratchClean = await runWithMockWorker({ ok: true, available: false, createdScratch: true });
        expect(unavailableWithScratchClean.client).toBeNull();
        expect(unavailableWithScratchClean.removeEntryCalls).toBe(1);

        // 3. Positive unavailability after creating scratch when host cleanup fails -> preserves cleanup error!
        await expect(runWithMockWorker({ ok: true, available: false, createdScratch: true }, { failRemove: true })).rejects.toThrow(
            'Host OPFS cleanup failed',
        );

        // 4. QuotaExceededError on start -> propagates QuotaExceededError instead of falling back to null!
        await expect(runWithMockWorker({ ok: false, error: 'OPFS quota exceeded', errorName: 'QuotaExceededError' })).rejects.toMatchObject(
            {
                name: 'QuotaExceededError',
                message: 'OPFS quota exceeded',
            },
        );

        // 5. Unexpected staging error on start -> propagates instead of falling back to null!
        await expect(runWithMockWorker({ ok: false, error: 'Short OPFS write at offset 0' })).rejects.toThrow(
            'Short OPFS write at offset 0',
        );
    });

    it('propagates AbortSignal cancellation through production PDF and DjVu exportPdfToMultiPageTiff entry points without publishing (S3)', async () => {
        const docRef = requireDocumentRef('browser://documents/cancel-prod-tiff');
        const pickSaveSpy = vi.spyOn(browserFilePickerAdapter, 'pickSaveTarget').mockResolvedValue({
            canceled: false,
            fileName: 'export.tif',
            handle: null,
        });
        const sinkSpy = vi.spyOn(browserFilePickerAdapter, 'openBrowserOutputSink');
        const createSpy = vi.spyOn(browserDocumentStore, 'createStoredDocument');

        const observedSignals: Array<AbortSignal | undefined> = [];
        let disposeCalls = 0;
        const openStageSpy = vi.spyOn(browserTiffExportWorkerClient, 'openBrowserTiffStageClient').mockImplementation(async (opts) => {
            observedSignals.push(opts?.signal);
            return {
                sessionId: 'prod-cancel-session',
                appendPage: async () => {
                    opts?.signal?.throwIfAborted();
                    return { completedPart: null };
                },
                finish: async () => {
                    opts?.signal?.throwIfAborted();
                    return { completedPart: null };
                },
                copyStagedPartToSink: async () => 0,
                removePart: async () => undefined,
                dispose: async () => {
                    disposeCalls += 1;
                },
            };
        });

        const pdfController = new AbortController();
        const djvuController = new AbortController();
        const djvuTerminate = vi.fn();

        const loadPdfSpy = vi.spyOn(loadBrowserPdfDocumentModule, 'loadBrowserPdfDocument').mockResolvedValue({
            numPages: 2,
            getPage: vi.fn(async (pageNumber: number) => ({
                getViewport: ({ scale }: { scale: number }) => ({ width: 16 * scale, height: 16 * scale }),
                getSourceDpi: async () => null,
                render: () => {
                    if (pageNumber === 2) {
                        pdfController.abort(new DOMException('Workspace disposed', 'AbortError'));
                    }
                    return { promise: Promise.resolve() };
                },
                cleanup: () => undefined,
            })),
            loadingTask: { destroy: vi.fn(async () => undefined) },
        } as unknown as Awaited<ReturnType<typeof loadBrowserPdfDocumentModule.loadBrowserPdfDocument>>);

        const createDjvuSpy = vi.spyOn(createDjvuWorkerFromPathModule, 'createDjvuWorkerFromPath').mockResolvedValue({
            renderPage: vi.fn(async (pageNumber: number) => {
                if (pageNumber === 2) {
                    djvuController.abort(new DOMException('Workspace disposed', 'AbortError'));
                }
                return { width: 16, height: 16, bytes: new Uint8Array(16 * 16 * 4) };
            }),
            terminate: djvuTerminate,
        } as unknown as Awaited<ReturnType<typeof createDjvuWorkerFromPathModule.createDjvuWorkerFromPath>>);
        const djvuSizesSpy = vi.spyOn(createDjvuWorkerFromPathModule, 'getDjvuWorkerPageSizes').mockResolvedValue([
            { width: 16, height: 16, dpi: 150 },
            { width: 16, height: 16, dpi: 150 },
        ]);

        const fakeContext = {
            getImageData: (_x: number, _y: number, w: number, h: number) => ({ data: new Uint8ClampedArray(w * h * 4) }),
        };
        vi.stubGlobal('document', {
            createElement: () => ({
                width: 0,
                height: 0,
                getContext: () => fakeContext,
            }),
        });

        try {
            const capability = createBrowserImageExportCapability();

            // 1. Production PDF entry point receives and honors workspace/export AbortSignal.
            await expect(
                capability.exportPdfToMultiPageTiff(docRef, [requirePageNumber(1), requirePageNumber(2)], undefined, 'pdf', {
                    signal: pdfController.signal,
                }),
            ).rejects.toMatchObject({ name: 'AbortError' });
            expect(observedSignals[0]).toBe(pdfController.signal);
            expect(disposeCalls).toBe(1);
            expect(sinkSpy).not.toHaveBeenCalled();
            expect(createSpy).not.toHaveBeenCalled();

            // 2. Production DjVu entry point receives and honors workspace/export AbortSignal.
            await expect(
                capability.exportPdfToMultiPageTiff(docRef, [requirePageNumber(1), requirePageNumber(2)], undefined, 'djvu', {
                    signal: djvuController.signal,
                }),
            ).rejects.toMatchObject({ name: 'AbortError' });
            expect(observedSignals[1]).toBe(djvuController.signal);
            expect(disposeCalls).toBe(2);
            expect(djvuTerminate).toHaveBeenCalled();
            expect(sinkSpy).not.toHaveBeenCalled();
            expect(createSpy).not.toHaveBeenCalled();
        } finally {
            vi.unstubAllGlobals();
            pickSaveSpy.mockRestore();
            sinkSpy.mockRestore();
            createSpy.mockRestore();
            openStageSpy.mockRestore();
            loadPdfSpy.mockRestore();
            createDjvuSpy.mockRestore();
            djvuSizesSpy.mockRestore();
        }
    });

    it('rejects with NotSupportedError before creating scratch when Web Locks API is unavailable (S4)', async () => {
        vi.stubGlobal('navigator', {});
        const root = new InMemoryOpfsDirectory();
        const session = new BrowserTiffStageSession({
            rootDirectory: root,
            sessionId: 'session-no-locks',
            compressStrip: () => new Uint8Array(1),
        });
        await expect(session.open()).rejects.toMatchObject({ name: 'NotSupportedError' });
        expect(session.hasCreatedScratch).toBe(false);
        expect(root.hasAnyFiles()).toBe(false);
    });

    it('forwards AbortSignal into browser image file writes so canceling mid-write aborts without replacing the file', async () => {
        const pickerAdapter = await import('@app/platform/browser-api/browserFilePickerAdapter');
        const docRef = requireDocumentRef('browser://documents/cancel-write-test.pdf');
        const controller = new AbortController();
        const writeStarted = Promise.withResolvers<void>();
        const allowWrite = Promise.withResolvers<void>();
        const writableAbort = vi.fn(async () => undefined);
        const writableClose = vi.fn(async () => undefined);
        const handle = {
            kind: 'file' as const,
            name: 'page-1.png',
            queryPermission: vi.fn(async () => 'granted'),
            createWritable: vi.fn(async () => ({
                write: vi.fn(async () => {
                    writeStarted.resolve();
                    await allowWrite.promise;
                }),
                close: writableClose,
                abort: writableAbort,
            })),
        } as unknown as FileSystemFileHandle;

        const pickSaveSpy = vi.spyOn(pickerAdapter, 'pickSaveTarget').mockResolvedValue({
            canceled: false,
            fileName: 'page-1.png',
            handle,
        });
        const loadPdfSpy = vi.spyOn(loadBrowserPdfDocumentModule, 'loadBrowserPdfDocument').mockResolvedValue({
            numPages: 1,
            getPage: vi.fn(async () => ({
                getViewport: ({ scale }: { scale: number }) => ({ width: 2 * scale, height: 2 * scale }),
                getSourceDpi: async () => null,
                render: () => ({ promise: Promise.resolve() }),
                cleanup: vi.fn(),
            })),
            loadingTask: { destroy: vi.fn(async () => undefined) },
        } as unknown as Awaited<ReturnType<typeof loadBrowserPdfDocumentModule.loadBrowserPdfDocument>>);
        const fakeContext = {
            fillStyle: '#ffffff',
            fillRect: vi.fn(),
            getImageData: () => ({ data: new Uint8ClampedArray(2 * 2 * 4) }),
        };
        vi.stubGlobal('document', {
            createElement: () => ({
                width: 2,
                height: 2,
                getContext: () => fakeContext,
                toBlob: (cb: (blob: Blob | null) => void) => cb(new Blob([Uint8Array.of(137, 80, 78, 71)], { type: 'image/png' })),
            }),
        });
        const onCommitStarted = vi.fn();

        try {
            const capability = createBrowserImageExportCapability();
            const exporting = capability.exportPdfToImages(docRef, [requirePageNumber(1)], undefined, 'pdf', {
                signal: controller.signal,
                onCommitStarted,
            });
            await writeStarted.promise;
            controller.abort(new DOMException('Canceled during write', 'AbortError'));
            allowWrite.resolve();

            await expect(exporting).rejects.toMatchObject({ name: 'AbortError' });
            expect(writableAbort).toHaveBeenCalled();
            expect(writableClose).not.toHaveBeenCalled();
            expect(onCommitStarted).not.toHaveBeenCalled();
        } finally {
            vi.unstubAllGlobals();
            pickSaveSpy.mockRestore();
            loadPdfSpy.mockRestore();
        }
    });

    it('opens the browser destination picker BEFORE pinning on All Pages image export using local.totalPages', async () => {
        const docRef = requireDocumentRef('browser://documents/all-pages-picker-first.pdf');
        const callOrder: string[] = [];
        const showDirectoryPicker = vi.fn(async () => {
            callOrder.push('picker');
            throw new DOMException('User dismissed picker', 'AbortError');
        });
        const pinSource = vi.fn(async () => {
            callOrder.push('pin');
            return docRef;
        });
        const loadPdfSpy = vi.spyOn(loadBrowserPdfDocumentModule, 'loadBrowserPdfDocument').mockImplementation(async () => {
            callOrder.push('loadPdf');
            throw new Error('should not load PDF when picker was dismissed');
        });
        vi.stubGlobal('window', { showDirectoryPicker });

        try {
            const capability = createBrowserImageExportCapability();
            const result = await capability.exportPdfToImages(docRef, undefined, undefined, 'pdf', {
                totalPages: 500,
                pinSource,
            });
            expect(result).toEqual({ success: false, canceled: true });
            expect(callOrder).toEqual(['picker']);
            expect(pinSource).not.toHaveBeenCalled();
            expect(loadPdfSpy).not.toHaveBeenCalled();
        } finally {
            vi.unstubAllGlobals();
            loadPdfSpy.mockRestore();
        }
    });
});
