import { encode as encodePng } from 'fast-png';
import { runBrowserScanCleanupWorkerRequest, warmBrowserRasterIoPngWasm } from '@app/platform/browser-api/browserScanCleanupWorkerClient';
import { openBrowserTiffStageClient } from '@app/platform/browser-api/browserTiffExportWorkerClient';
import { BROWSER_TIFF_STAGE_LOCK_FILE, BROWSER_TIFF_STAGE_ROOT_DIR } from '@app/platform/browser-api/browserTiffStage';
import { compileBrowserRasterIoWasmOnce } from '@app/platform/browser-api/browserRasterIoWasm';

async function sha256Hex(bytes: Uint8Array): Promise<string> {
    const owned = new Uint8Array(bytes.byteLength);
    owned.set(bytes);
    const digest = await crypto.subtle.digest('SHA-256', owned);
    return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, '0')).join('');
}

async function inflateZlib(bytes: Uint8Array): Promise<Uint8Array> {
    const owned = new Uint8Array(bytes.byteLength);
    owned.set(bytes);
    const stream = new Blob([owned]).stream().pipeThrough(new DecompressionStream('deflate'));
    return new Uint8Array(await new Response(stream).arrayBuffer());
}

async function extractPngFirstFilterByte(png: Uint8Array): Promise<number> {
    const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
    const chunks: Uint8Array[] = [];
    for (let offset = 8; offset < png.byteLength;) {
        const length = view.getUint32(offset, false);
        const type = String.fromCharCode(png[offset + 4]!, png[offset + 5]!, png[offset + 6]!, png[offset + 7]!);
        if (type === 'IDAT') {
            chunks.push(png.subarray(offset + 8, offset + 8 + length));
        }
        offset += 12 + length;
    }
    const total = chunks.reduce((sum, chunk) => sum + chunk.byteLength, 0);
    const idat = new Uint8Array(total);
    let pos = 0;
    for (const chunk of chunks) {
        idat.set(chunk, pos);
        pos += chunk.byteLength;
    }
    const inflated = await inflateZlib(idat);
    return inflated[0]!;
}

async function decodePngToRgbaHash(png: Uint8Array): Promise<{ width: number; height: number; rgbaHash: string }> {
    const owned = new Uint8Array(png.byteLength);
    owned.set(png);
    const bitmap = await createImageBitmap(new Blob([owned], { type: 'image/png' }));
    try {
        const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
        const ctx = canvas.getContext('2d')!;
        ctx.drawImage(bitmap, 0, 0);
        const imageData = ctx.getImageData(0, 0, bitmap.width, bitmap.height);
        return {
            width: bitmap.width,
            height: bitmap.height,
            rgbaHash: await sha256Hex(new Uint8Array(imageData.data.buffer, imageData.data.byteOffset, imageData.data.byteLength)),
        };
    } finally {
        bitmap.close();
    }
}

function makeRgbPpm(width: number, height: number, seed: number): { ppm: Uint8Array<ArrayBuffer>; rgb: Uint8Array<ArrayBuffer> } {
    const rgb = new Uint8Array(width * height * 3);
    for (let y = 0; y < height; y += 1) {
        for (let x = 0; x < width; x += 1) {
            const idx = (y * width + x) * 3;
            rgb[idx] = (x * 7 + y * 3 + seed) & 0xff;
            rgb[idx + 1] = (x * 5 + y * 11 + seed * 3) & 0xff;
            rgb[idx + 2] = ((x ^ y) * 13 + seed * 7) & 0xff;
        }
    }
    const header = new TextEncoder().encode(`P6\n${width} ${height}\n255\n`);
    const ppm = new Uint8Array(header.byteLength + rgb.byteLength);
    ppm.set(header, 0);
    ppm.set(rgb, header.byteLength);
    return { ppm, rgb };
}

function makeRgbaPattern(width: number, height: number, seed: number): Uint8Array<ArrayBuffer> {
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

async function decodeClassicDeflateTiffInBrowser(bytes: Uint8Array) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    if (bytes[0] !== 0x4d || bytes[1] !== 0x4d || view.getUint16(2, false) !== 42) {
        throw new Error('Invalid Big-Endian Classic TIFF header');
    }
    const pages: Array<{
        width: number;
        height: number;
        compression: number;
        predictor: number;
        extraSamples: number;
        resolutionUnit: number;
        dpiX: number;
        dpiY: number;
        stripCount: number;
        rgbaHash: string;
    }> = [];
    let ifdOffset = view.getUint32(4, false);
    while (ifdOffset !== 0) {
        const count = view.getUint16(ifdOffset, false);
        const tags = new Map<number, { count: number; valueOffset: number; entryOffset: number }>();
        for (let i = 0; i < count; i += 1) {
            const entryOffset = ifdOffset + 2 + i * 12;
            tags.set(view.getUint16(entryOffset, false), {
                count: view.getUint32(entryOffset + 4, false),
                valueOffset: view.getUint32(entryOffset + 8, false),
                entryOffset,
            });
        }
        const readShort = (tag: number) => view.getUint16(tags.get(tag)!.entryOffset + 8, false);
        const readLong = (tag: number) => tags.get(tag)!.valueOffset;
        const readLongArray = (tag: number) => {
            const entry = tags.get(tag)!;
            return entry.count === 1
                ? [entry.valueOffset]
                : Array.from({ length: entry.count }, (_, i) => view.getUint32(entry.valueOffset + i * 4, false));
        };
        const readRational = (tag: number) => {
            const offset = tags.get(tag)!.valueOffset;
            return view.getUint32(offset, false) / view.getUint32(offset + 4, false);
        };
        const width = readLong(256);
        const height = readLong(257);
        const compression = readShort(259);
        const stripOffsets = readLongArray(273);
        const rowsPerStrip = readLong(278);
        const stripByteCounts = readLongArray(279);
        const dpiX = readRational(282);
        const dpiY = readRational(283);
        const resolutionUnit = readShort(296);
        const predictor = readShort(317);
        const extraSamples = readShort(338);

        const rowBytes = width * 4;
        const rgba = new Uint8Array(rowBytes * height);
        let rowCursor = 0;
        for (let s = 0; s < stripOffsets.length; s += 1) {
            const inflated = await inflateZlib(bytes.subarray(stripOffsets[s]!, stripOffsets[s]! + stripByteCounts[s]!));
            const stripRows = Math.min(rowsPerStrip, height - rowCursor);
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
        pages.push({
            width,
            height,
            compression,
            predictor,
            extraSamples,
            resolutionUnit,
            dpiX,
            dpiY,
            stripCount: stripOffsets.length,
            rgbaHash: await sha256Hex(rgba),
        });
        ifdOffset = view.getUint32(ifdOffset + 2 + count * 12, false);
    }
    return pages;
}

async function listStageSessionEntries(): Promise<string[]> {
    const root = await navigator.storage.getDirectory();
    let stageRoot: FileSystemDirectoryHandle;
    try {
        stageRoot = await root.getDirectoryHandle(BROWSER_TIFF_STAGE_ROOT_DIR, { create: false });
    } catch {
        return [];
    }
    const entries: string[] = [];
    for await (const [name] of (stageRoot as unknown as { entries(): AsyncIterable<[string, FileSystemHandle]> }).entries()) {
        entries.push(name);
    }
    return entries;
}

let pendingPreviewPpm: Uint8Array<ArrayBuffer> | null = null;
let pendingPreviewController: AbortController | null = null;

const scenarios = {
    async startColdPreviewPngWhileWasmHeld() {
        const { ppm, rgb } = makeRgbPpm(320, 240, 11);
        const expectedJsPng = encodePng({ width: 320, height: 240, data: rgb, channels: 3, depth: 8 }, { zlib: { level: 1 } });
        const expectedDecoded = await decodePngToRgbaHash(expectedJsPng);

        pendingPreviewPpm = ppm;
        pendingPreviewController = new AbortController();

        // Server holds /wasm/evb-raster-io.wasm until after this cold encode returns.
        // Kick off warmup, then immediately dispatch encode-png without waiting.
        warmBrowserRasterIoPngWasm();
        const coldResult = await runBrowserScanCleanupWorkerRequest('encode-png', { ppm: ppm.slice() }, pendingPreviewController.signal);
        const coldDecoded = await decodePngToRgbaHash(coldResult.png);

        return {
            // IHDR color type: the Wasm encoder writes RGB (2), the browser's RGBA (6).
            coldColorType: coldResult.png[25]!,
            expectedHash: expectedDecoded.rgbaHash,
            coldHash: coldDecoded.rgbaHash,
            coldPngBytes: coldResult.png.byteLength,
        };
    },

    async finishWarmPreviewPngAfterWasmReleased() {
        if (!pendingPreviewPpm || !pendingPreviewController) {
            throw new Error('Cold preview PNG scenario was not started');
        }
        // Wait for the released warmup response to compile and broadcast to active workers.
        // Flushing one microtask ensures warmBrowserRasterIoPngWasm()'s `.then()` callback has
        // posted the precompiled module to the worker queue ahead of the next encode-png message.
        await compileBrowserRasterIoWasmOnce();
        await Promise.resolve();

        const warmResult = await runBrowserScanCleanupWorkerRequest(
            'encode-png',
            { ppm: pendingPreviewPpm.slice() },
            pendingPreviewController.signal,
        );
        const warmFilter = await extractPngFirstFilterByte(warmResult.png);
        const warmDecoded = await decodePngToRgbaHash(warmResult.png);

        return {
            warmFilter,
            warmHash: warmDecoded.rgbaHash,
            warmPngBytes: warmResult.png.byteLength,
        };
    },

    async reclaimAbandonedOpfsSessionWhilePreservingActiveSibling() {
        const pageRgba = makeRgbaPattern(64, 48, 9);
        const expectedHash = await sha256Hex(pageRgba);

        // 1. Open an active session that holds its exclusive `.lock` handle.
        const activeClient = await openBrowserTiffStageClient();
        if (!activeClient) {
            throw new Error('Expected active TIFF stage client in Chromium OPFS');
        }
        let secondClient: Awaited<ReturnType<typeof openBrowserTiffStageClient>> = null;
        let thirdClient: Awaited<ReturnType<typeof openBrowserTiffStageClient>> = null;
        try {
            await activeClient.appendPage({ width: 64, height: 48, dpiX: 150, dpiY: 150, rgba: pageRgba.slice() });

            // 2. Plant an unlocked abandoned sibling directory (simulating a crashed tab).
            const root = await navigator.storage.getDirectory();
            const stageRoot = await root.getDirectoryHandle(BROWSER_TIFF_STAGE_ROOT_DIR, { create: true });
            const abandonedDir = await stageRoot.getDirectoryHandle('session-abandoned-crash', { create: true });
            await abandonedDir.getFileHandle(BROWSER_TIFF_STAGE_LOCK_FILE, { create: true });
            await abandonedDir.getFileHandle('part-001.tif', { create: true });

            // 3. Opening a second session must reclaim the abandoned dir while preserving the locked active sibling.
            secondClient = await openBrowserTiffStageClient();
            if (!secondClient) {
                throw new Error('Expected second TIFF stage client in Chromium OPFS');
            }
            const entriesAfterSecondOpen = await listStageSessionEntries();

            // 4. Finalize activeClient's part (closing part-001.tif while keeping `.lock` open for host streaming)
            //    and open a third session to confirm `.lock` still protects activeClient during copy.
            const finished = await activeClient.finish();
            if (!finished.completedPart) {
                throw new Error('Expected finalized part from activeClient');
            }
            thirdClient = await openBrowserTiffStageClient();
            if (!thirdClient) {
                throw new Error('Expected third TIFF stage client in Chromium OPFS');
            }
            const entriesAfterThirdOpen = await listStageSessionEntries();

            const chunks: Uint8Array[] = [];
            await activeClient.copyStagedPartToSink(finished.completedPart.fileName, {
                write: async (chunk) => {
                    chunks.push(chunk.slice());
                },
                close: async () => undefined,
                abort: async () => true,
            });
            const bytes = new Uint8Array(chunks.reduce((sum, c) => sum + c.byteLength, 0));
            let pos = 0;
            for (const c of chunks) {
                bytes.set(c, pos);
                pos += c.byteLength;
            }
            const decodedActive = await decodeClassicDeflateTiffInBrowser(bytes);

            return {
                activeSessionId: activeClient.sessionId,
                secondSessionId: secondClient.sessionId,
                thirdSessionId: thirdClient.sessionId,
                entriesAfterSecondOpen,
                entriesAfterThirdOpen,
                expectedHash,
                decodedActiveHash: decodedActive[0]?.rgbaHash ?? '',
            };
        } finally {
            await thirdClient?.dispose();
            await secondClient?.dispose();
            await activeClient.dispose();
        }
    },

    async stagedMultiPageDeflateTiffAndSplit() {
        // 1. Single-part multi-page with unequal 240x360 DPI + all 256 alpha values + multi-strip & single-strip pages.
        const page1 = makeRgbaPattern(500, 300, 1);
        const page2 = makeRgbaPattern(41, 29, 2);
        const expected1 = await sha256Hex(page1);
        const expected2 = await sha256Hex(page2);

        const client1 = await openBrowserTiffStageClient();
        if (!client1) {
            throw new Error('Expected seekable OPFS TIFF stage client to be available in Chromium');
        }
        let part1Bytes = new Uint8Array(0);
        try {
            const a1 = await client1.appendPage({ width: 500, height: 300, dpiX: 240, dpiY: 360, rgba: page1.slice() });
            const a2 = await client1.appendPage({ width: 41, height: 29, dpiX: 150, dpiY: 300, rgba: page2.slice() });
            const fin = await client1.finish();
            if (a1.completedPart !== null || a2.completedPart !== null || fin.completedPart === null) {
                throw new Error('Expected one finalized TIFF part');
            }
            const chunks: Uint8Array[] = [];
            await client1.copyStagedPartToSink(fin.completedPart.fileName, {
                write: async (chunk) => {
                    chunks.push(chunk.slice());
                },
                close: async () => undefined,
                abort: async () => true,
            });
            const totalLen = chunks.reduce((sum, c) => sum + c.byteLength, 0);
            part1Bytes = new Uint8Array(totalLen);
            let pos = 0;
            for (const c of chunks) {
                part1Bytes.set(c, pos);
                pos += c.byteLength;
            }
            await client1.removePart(fin.completedPart.fileName);
        } finally {
            await client1.dispose();
        }
        const decodedSinglePart = await decodeClassicDeflateTiffInBrowser(part1Bytes);
        const remainingAfterSingle = await listStageSessionEntries();

        // 2. Dynamic part split at a low test limit in real Chromium OPFS.
        const splitPages = [1, 2, 3, 4].map((n) => makeRgbaPattern(200, 140, n * 17));
        const splitExpectedHashes = await Promise.all(splitPages.map((p) => sha256Hex(p)));
        // Probe single-page compressed size with a quick session.
        const probeClient = await openBrowserTiffStageClient();
        let probeLimit = 0;
        try {
            await probeClient!.appendPage({ width: 200, height: 140, dpiX: 300, dpiY: 300, rgba: splitPages[0]!.slice() });
            const pFin = await probeClient!.finish();
            probeLimit = pFin.completedPart!.byteLength + 1024;
        } finally {
            await probeClient!.dispose();
        }

        const splitParts: Uint8Array[] = [];
        const splitClient = await openBrowserTiffStageClient({ maxPartByteLength: probeLimit });
        try {
            const readAndDrop = async (fileName: string) => {
                const chunks: Uint8Array[] = [];
                await splitClient!.copyStagedPartToSink(fileName, {
                    write: async (chunk) => {
                        chunks.push(chunk.slice());
                    },
                    close: async () => undefined,
                    abort: async () => true,
                });
                const buf = new Uint8Array(chunks.reduce((sum, c) => sum + c.byteLength, 0));
                let pos = 0;
                for (const c of chunks) {
                    buf.set(c, pos);
                    pos += c.byteLength;
                }
                splitParts.push(buf);
                await splitClient!.removePart(fileName);
            };
            for (const rgba of splitPages) {
                const { completedPart } = await splitClient!.appendPage({
                    width: 200,
                    height: 140,
                    dpiX: 300,
                    dpiY: 300,
                    rgba: rgba.slice(),
                });
                if (completedPart !== null) {
                    await readAndDrop(completedPart.fileName);
                }
            }
            const { completedPart: finalPart } = await splitClient!.finish();
            if (finalPart !== null) {
                await readAndDrop(finalPart.fileName);
            }
        } finally {
            await splitClient!.dispose();
        }
        const decodedSplitPages = (await Promise.all(splitParts.map((part) => decodeClassicDeflateTiffInBrowser(part)))).flat();
        const remainingAfterSplit = await listStageSessionEntries();

        // 3. Real Chromium K1 cancellation while holding an active FileSystemSyncAccessHandle.
        const abortController = new AbortController();
        const cancelClient = await openBrowserTiffStageClient({ signal: abortController.signal });
        let cancelErrorName = '';
        try {
            await cancelClient!.appendPage({ width: 200, height: 140, dpiX: 300, dpiY: 300, rgba: splitPages[0]!.slice() });
            // Handle is actively open in the dedicated worker right now; abort triggers terminate() + K1 OPFS cleanup!
            abortController.abort(new DOMException('Canceled mid-export', 'AbortError'));
            try {
                await cancelClient!.appendPage({ width: 200, height: 140, dpiX: 300, dpiY: 300, rgba: splitPages[1]!.slice() });
            } catch (error) {
                cancelErrorName = error instanceof Error || error instanceof DOMException ? error.name : String(error);
            }
        } finally {
            await cancelClient!.dispose();
        }
        const remainingAfterCancel = await listStageSessionEntries();

        return {
            uncompressedBytes: page1.byteLength + page2.byteLength,
            compressedBytes: part1Bytes.byteLength,
            expected1,
            expected2,
            decodedSinglePart,
            remainingAfterSingle,
            splitLimit: probeLimit,
            splitPartSizes: splitParts.map((p) => p.byteLength),
            splitExpectedHashes,
            splitDecodedHashes: decodedSplitPages.map((p) => p.rgbaHash),
            remainingAfterSplit,
            cancelErrorName,
            remainingAfterCancel,
        };
    },
};

Reflect.set(globalThis, '__evbRasterIoAcceptance', scenarios);
