import { copyFile, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { requirePageNumber } from '@contracts/pageNumbers';
import { encodePbmP4Header, encodePgmP5Header, encodePpmP6Header } from '@djvu-core/djvuPnm';
import { shutdownDesktopEngine } from '@electron/engine';
import { convertDjvuPageToImage } from '@electron/features/djvu/main/ddjvuConversion';
import { readDjvuDocInfo, readDjvuPageTextRaw } from '@electron/features/djvu/main/djvuRead';
import {
    getDjvuHasText,
    getDjvuIndirectComponents,
    getDjvuMetadata,
    getDjvuOutlineBookmarks,
    getDjvuPageCount,
    getDjvuResolution,
} from '@electron/features/djvu/main/metadata';
import {
    clearDjvuPageSizeCacheForTests,
    getDjvuPageSizesForViewing,
    getDjvuPageSourceInfoForViewing,
    renderDjvuPagePreview,
} from '@electron/features/djvu/main/pagePreview';
import { addDjvuMatchGeometry, detectDjvuHasText, djvuSearchDocument, readDjvuPageText } from '@electron/features/djvu/main/textSearch';

function readPngHeader(bytes: Uint8Array) {
    const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
    if (bytes.byteLength < 33 || !Buffer.from(bytes.subarray(0, 8)).equals(signature)) {
        throw new Error('Invalid PNG signature');
    }
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const ihdrTag = Buffer.from(bytes.subarray(12, 16)).toString('ascii');
    if (ihdrTag !== 'IHDR') {
        throw new Error(`Expected IHDR chunk, got ${ihdrTag}`);
    }
    return {
        width: view.getUint32(16),
        height: view.getUint32(20),
        bitDepth: bytes[24],
        colorType: bytes[25],
    };
}

const DJVU_TEST_TIMEOUT_MS = 60_000;
const FIXTURE_ROOT = resolve('tests/fixtures/djvu/sources');

// Real 64x48 grayscale IW44 chunk generated via `c44 -slice 74` (major=0x81, minor=0x02).
const GRAY_IW44_64X48_HEX =
    '004a81020040003000d73ea400d8ff0c512531a83b716987311217cde7bbdd0d1d22540ec56bdce8261ba885812ee8c379798541264c4894d005cd78594dd356584241bef2813bd279a856b6528b2ff36cb53e9447b8ad3bd840c6c9ca16cea85a9066444424228f8c5dd0e1cbb0e9c720804df67c634be978';

function hexToBytes(hex: string): Uint8Array {
    const out = new Uint8Array(hex.length / 2);
    for (let i = 0; i < out.length; i += 1) {
        out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
    }
    return out;
}

function asciiBytes(text: string): Uint8Array {
    return new TextEncoder().encode(text);
}

function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
    const total = parts.reduce((sum, part) => sum + part.byteLength, 0);
    const out = new Uint8Array(total);
    let offset = 0;
    for (const part of parts) {
        out.set(part, offset);
        offset += part.byteLength;
    }
    return out;
}

function makeChunk(id: string, payload: Uint8Array): Uint8Array {
    const padded = payload.byteLength + (payload.byteLength & 1);
    const out = new Uint8Array(8 + padded);
    out.set(asciiBytes(id), 0);
    new DataView(out.buffer).setUint32(4, payload.byteLength);
    out.set(payload, 8);
    return out;
}

function makeForm(formType: string, chunks: readonly Uint8Array[], includeMagic = true): Uint8Array {
    const body = concatBytes(chunks);
    const prefix = includeMagic ? asciiBytes('AT&T') : new Uint8Array(0);
    const header = new Uint8Array(12);
    header.set(asciiBytes('FORM'), 0);
    new DataView(header.buffer).setUint32(4, 4 + body.byteLength);
    header.set(asciiBytes(formType), 8);
    return concatBytes([prefix, header, body]);
}

function makeInfoChunk(width: number, height: number, dpi = 300): Uint8Array {
    const payload = new Uint8Array(10);
    const view = new DataView(payload.buffer);
    view.setUint16(0, width);
    view.setUint16(2, height);
    payload[4] = 24;
    payload[5] = 0;
    view.setUint16(6, dpi, true);
    payload[8] = 22;
    payload[9] = 1;
    return makeChunk('INFO', payload);
}

function extractFirstChunkPayload(djvuBytes: Uint8Array, chunkId: string): Uint8Array {
    const view = new DataView(djvuBytes.buffer, djvuBytes.byteOffset, djvuBytes.byteLength);
    let pos = 16;
    while (pos + 8 <= djvuBytes.byteLength) {
        const id = new TextDecoder('ascii').decode(djvuBytes.subarray(pos, pos + 4));
        const len = view.getUint32(pos + 4);
        if (id === chunkId) {
            return djvuBytes.slice(pos + 8, pos + 8 + len);
        }
        pos += 8 + len + (len & 1);
    }
    throw new Error(`Chunk ${chunkId} not found`);
}

function buildMalformedTextZoneTxta(zoneTypes: readonly number[]): Uint8Array {
    const text = asciiBytes('hello');
    const totalBytes = 3 + text.byteLength + 1 + zoneTypes.length * 17;
    const buf = new Uint8Array(totalBytes);
    const view = new DataView(buf.buffer);
    buf[0] = (text.byteLength >>> 16) & 0xff;
    buf[1] = (text.byteLength >>> 8) & 0xff;
    buf[2] = text.byteLength & 0xff;
    buf.set(text, 3);
    let pos = 3 + text.byteLength;
    buf[pos++] = 1;
    for (let i = 0; i < zoneTypes.length; i += 1) {
        const isLast = i === zoneTypes.length - 1;
        buf[pos++] = zoneTypes[i]!;
        view.setUint16(pos, 0x8000);
        pos += 2;
        view.setUint16(pos, 0x8000);
        pos += 2;
        view.setUint16(pos, 0x8000 + 100);
        pos += 2;
        view.setUint16(pos, 0x8000 + 100);
        pos += 2;
        view.setUint16(pos, 0x8000);
        pos += 2;
        buf[pos++] = 0;
        buf[pos++] = 0;
        buf[pos++] = text.byteLength;
        buf[pos++] = 0;
        buf[pos++] = 0;
        buf[pos++] = isLast ? 0 : 1;
    }
    return makeChunk('TXTa', buf);
}

function buildDir0BundledDjvu(
    pages: ReadonlyArray<{
        name: string;
        formBytes: Uint8Array;
    }>,
): Uint8Array {
    const dir0BodySize = 2 + pages.reduce((sum, entry) => sum + asciiBytes(entry.name).byteLength + 10, 0);
    const dir0ChunkLen = 8 + dir0BodySize + (dir0BodySize & 1);
    let currentOffset = 16 + dir0ChunkLen;
    const offsets: number[] = [];
    const paddedPages: Uint8Array[] = [];
    for (const page of pages) {
        offsets.push(currentOffset);
        const paddedLen = page.formBytes.byteLength + (page.formBytes.byteLength & 1);
        const padded = new Uint8Array(paddedLen);
        padded.set(page.formBytes, 0);
        paddedPages.push(padded);
        currentOffset += paddedLen;
    }

    const dir0Payload = new Uint8Array(dir0BodySize);
    const dir0View = new DataView(dir0Payload.buffer);
    dir0View.setUint16(0, pages.length);
    let pos = 2;
    for (let i = 0; i < pages.length; i += 1) {
        const nameBytes = asciiBytes(pages[i]!.name);
        dir0Payload.set(nameBytes, pos);
        pos += nameBytes.byteLength;
        dir0Payload[pos++] = 0;
        dir0Payload[pos++] = 1;
        dir0View.setUint32(pos, offsets[i]!);
        pos += 4;
        dir0View.setUint32(pos, pages[i]!.formBytes.byteLength);
        pos += 4;
    }
    const dir0Chunk = makeChunk('DIR0', dir0Payload);
    return makeForm('DJVM', [dir0Chunk, ...paddedPages], true);
}

describe('Desktop DjVu interactive reads via evb-engine djvu-read', () => {
    let tempDir = '';
    let photoArtBg44: Uint8Array;

    beforeAll(async () => {
        tempDir = await mkdtemp(join(tmpdir(), 'evb-desktop-djvu-read-'));
        const photoArtBytes = new Uint8Array(await readFile(join(FIXTURE_ROOT, 'photo-art.djvu')));
        photoArtBg44 = extractFirstChunkPayload(photoArtBytes, 'BG44');
    }, DJVU_TEST_TIMEOUT_MS);

    afterAll(async () => {
        clearDjvuPageSizeCacheForTests();
        await shutdownDesktopEngine();
        if (tempDir) {
            await rm(tempDir, { recursive: true, force: true });
        }
    });

    it(
        'reads metadata, outline bookmarks, page sizes, and searchable text with match geometry from bundled DjVu fixtures',
        async () => {
            const searchablePath = join(FIXTURE_ROOT, 'searchable-mixed-dpi.djvu');
            const bookmarkedPath = join(FIXTURE_ROOT, 'bookmark-component-ids.djvu');
            const boundary501Path = join(FIXTURE_ROOT, 'browser-boundary-501-pages.djvu');

            expect(await getDjvuPageCount(searchablePath)).toBe(2);
            expect(await getDjvuResolution(searchablePath)).toBe(72);
            expect(await getDjvuHasText(searchablePath)).toBe(true);
            expect(await readDjvuPageText(searchablePath, 1)).toBe('djvuwin');
            expect(await readDjvuPageText(searchablePath, 2)).toBe('');
            expect(await readDjvuPageText(searchablePath, 3)).toBe('');

            const searchDoc = await djvuSearchDocument(searchablePath);
            const streamedPages = new Map<number, string>();
            for await (const page of searchDoc.readPages(new AbortController().signal, undefined, () => {})) {
                streamedPages.set(page.pageNumber, page.text);
            }
            expect(streamedPages.get(1)).toBe('djvuwin');
            expect(streamedPages.get(2)).toBe('');

            const withGeometry = await addDjvuMatchGeometry(searchablePath, [
                {
                    pageNumber: requirePageNumber(1),
                    pageMatchIndex: 0,
                    matchIndex: 0,
                    startOffset: 0,
                    endOffset: 7,
                    excerpt: {
                        prefix: false,
                        suffix: false,
                        before: '',
                        match: 'djvuwin',
                        after: '',
                    },
                },
            ]);
            expect(withGeometry[0]?.words?.length).toBeGreaterThan(0);
            expect(withGeometry[0]?.pageWidth).toBeGreaterThan(0);
            expect(withGeometry[0]?.pageHeight).toBeGreaterThan(0);

            const bookmarks = await getDjvuOutlineBookmarks(bookmarkedPath);
            expect(bookmarks.length).toBeGreaterThan(0);
            expect(bookmarks.some((entry) => entry.pageIndex !== null)).toBe(true);

            expect(await getDjvuPageCount(boundary501Path)).toBe(501);
            const all501Sizes = await getDjvuPageSizesForViewing(boundary501Path, 501);
            expect(all501Sizes).toHaveLength(501);
        },
        DJVU_TEST_TIMEOUT_MS,
    );

    it(
        'reads indirect DjVu documents safely and rejects sibling symlinks escaping the folder',
        async () => {
            const indirectIndex = join(FIXTURE_ROOT, 'indirect', 'index.djvu');
            const components = await getDjvuIndirectComponents(indirectIndex);
            expect(components.map((c) => c.id).sort()).toEqual(['high-dpi.djvu', 'low-dpi.djvu']);

            expect(await getDjvuPageCount(indirectIndex)).toBe(2);
            expect(await getDjvuResolution(indirectIndex)).toBe(72);
            const sizes = await getDjvuPageSizesForViewing(indirectIndex, 2);
            expect(sizes).toEqual([
                { width: 640, height: 480, dpi: 72 },
                { width: 512, height: 512, dpi: 300 },
            ]);
            const preview = await renderDjvuPagePreview(indirectIndex, 2, { targetWidthPx: 64, targetHeightPx: 64 });
            expect(preview.width).toBe(64);
            expect(preview.height).toBe(64);
            expect(readPngHeader(preview.bytes)).toEqual({
                width: 64,
                height: 64,
                bitDepth: 8,
                colorType: 2,
            });

            // Symlink escaping the DjVu parent folder must be rejected before reading.
            const escapedDir = await mkdtemp(join(tempDir, 'indirect-escape-'));
            const outsidePath = join(tempDir, 'outside-page.djvu');
            await copyFile(join(FIXTURE_ROOT, 'indirect', 'high-dpi.djvu'), outsidePath);
            await copyFile(indirectIndex, join(escapedDir, 'index.djvu'));
            await copyFile(join(FIXTURE_ROOT, 'indirect', 'low-dpi.djvu'), join(escapedDir, 'low-dpi.djvu'));
            await symlink(outsidePath, join(escapedDir, 'high-dpi.djvu'));

            await expect(getDjvuIndirectComponents(join(escapedDir, 'index.djvu'))).rejects.toThrow(
                'Indirect DjVu component resolves outside its folder',
            );
            await expect(getDjvuPageSizesForViewing(join(escapedDir, 'index.djvu'), 2)).rejects.toThrow(
                'Indirect DjVu component resolves outside its folder',
            );
        },
        DJVU_TEST_TIMEOUT_MS,
    );

    it(
        'opens, queries metadata/page sizes, and renders FORM:BM44, FORM:PM44, and FORM:DJVM+DIR0 files',
        async () => {
            const bm44Path = join(tempDir, 'legacy-gray.djvu');
            const bm44Bytes = makeForm(
                'BM44',
                [makeChunk('ANTa', asciiBytes('(metadata (Title "Legacy BM44"))')), makeChunk('BM44', hexToBytes(GRAY_IW44_64X48_HEX))],
                true,
            );
            await writeFile(bm44Path, bm44Bytes);

            const pm44Path = join(tempDir, 'legacy-color.djvu');
            const pm44Bytes = makeForm('PM44', [makeChunk('PM44', photoArtBg44)], true);
            await writeFile(pm44Path, pm44Bytes);

            const dir0Path = join(tempDir, 'legacy-dir0.djvu');
            const dir0Bytes = buildDir0BundledDjvu([
                {
                    name: 'p1.djvu',
                    formBytes: makeForm(
                        'DJVU',
                        [
                            makeInfoChunk(64, 48, 200),
                            makeChunk('NDIR', asciiBytes('p1.djvu\np2.pm44\n')),
                            makeChunk('BG44', hexToBytes(GRAY_IW44_64X48_HEX)),
                        ],
                        false,
                    ),
                },
                {
                    name: 'p2.pm44',
                    formBytes: makeForm('PM44', [makeChunk('PM44', photoArtBg44)], false),
                },
            ]);
            await writeFile(dir0Path, dir0Bytes);

            const bm44Doc = await readDjvuDocInfo(bm44Path);
            expect(bm44Doc.pageCount).toBe(1);
            expect(bm44Doc.sourceDpi).toBe(100);
            expect(await getDjvuMetadata(bm44Path)).toMatchObject({ Title: 'Legacy BM44' });
            expect(await getDjvuPageSizesForViewing(bm44Path, 1)).toEqual([{ width: 64, height: 48, dpi: 100 }]);
            const bm44Preview = await renderDjvuPagePreview(bm44Path, 1, undefined);
            expect(bm44Preview.width).toBe(64);
            expect(bm44Preview.height).toBe(48);

            const pm44Doc = await readDjvuDocInfo(pm44Path);
            expect(pm44Doc.pageCount).toBe(1);
            expect(pm44Doc.sourceDpi).toBe(100);
            expect(await getDjvuPageSizesForViewing(pm44Path, 1)).toEqual([{ width: 640, height: 480, dpi: 100 }]);

            const dir0Doc = await readDjvuDocInfo(dir0Path);
            expect(dir0Doc.docType).toBe('old-bundled');
            expect(dir0Doc.pageCount).toBe(2);
            expect(dir0Doc.sourceDpi).toBe(200);
            expect(await getDjvuPageSizesForViewing(dir0Path, 2)).toEqual([
                { width: 64, height: 48, dpi: 200 },
                { width: 640, height: 480, dpi: 100 },
            ]);
            const dir0Out2 = join(tempDir, 'dir0-p2.ppm');
            const dir0Render = await convertDjvuPageToImage(dir0Path, dir0Out2, 2, 'dir0-test', { format: 'ppm' });
            expect(dir0Render).toMatchObject({ success: true, width: 640, height: 480, present: true });
        },
        DJVU_TEST_TIMEOUT_MS,
    );

    it(
        'writes valid P4, P5, P6 Netpbm and PNG staged outputs for odd widths and missing-layer white fills',
        async () => {
            const oddWidth = 13;
            const oddHeight = 7;
            const photoPath = join(FIXTURE_ROOT, 'photo-art.djvu');
            const layeredPath = join(FIXTURE_ROOT, 'layered.djvu');

            const ppmOut = join(tempDir, 'odd-present.ppm');
            const pbmOut = join(tempDir, 'odd-present.pbm');
            const pgmOut = join(tempDir, 'odd-present.pgm');

            const ppmResult = await convertDjvuPageToImage(layeredPath, ppmOut, 1, 'odd-ppm', {
                format: 'ppm',
                mode: 'color',
                targetWidthPx: oddWidth,
                targetHeightPx: oddHeight,
            });
            expect(ppmResult).toMatchObject({ success: true, width: oddWidth, height: oddHeight, present: true });
            const ppmBytes = await readFile(ppmOut);
            const ppmHeader = encodePpmP6Header(oddWidth, oddHeight);
            expect(ppmBytes.subarray(0, ppmHeader.byteLength).equals(Buffer.from(ppmHeader))).toBe(true);
            expect(ppmBytes.byteLength).toBe(ppmHeader.byteLength + oddWidth * oddHeight * 3);

            const pbmResult = await convertDjvuPageToImage(layeredPath, pbmOut, 1, 'odd-pbm', {
                format: 'pbm',
                mode: 'mask',
                targetWidthPx: oddWidth,
                targetHeightPx: oddHeight,
            });
            expect(pbmResult).toMatchObject({ success: true, width: oddWidth, height: oddHeight, present: true });
            const pbmBytes = await readFile(pbmOut);
            const pbmHeader = encodePbmP4Header(oddWidth, oddHeight);
            expect(pbmBytes.subarray(0, pbmHeader.byteLength).equals(Buffer.from(pbmHeader))).toBe(true);
            expect(pbmBytes.byteLength).toBe(pbmHeader.byteLength + Math.ceil(oddWidth / 8) * oddHeight);

            const pgmResult = await convertDjvuPageToImage(layeredPath, pgmOut, 1, 'odd-pgm', {
                format: 'pgm',
                mode: 'color',
                targetWidthPx: oddWidth,
                targetHeightPx: oddHeight,
            });
            expect(pgmResult).toMatchObject({ success: true, width: oddWidth, height: oddHeight, present: true });
            const pgmBytes = await readFile(pgmOut);
            const pgmHeader = encodePgmP5Header(oddWidth, oddHeight);
            expect(pgmBytes.subarray(0, pgmHeader.byteLength).equals(Buffer.from(pgmHeader))).toBe(true);
            expect(pgmBytes.byteLength).toBe(pgmHeader.byteLength + oddWidth * oddHeight);

            // Missing mask layer fills P4 with zeros and P5/P6 with 0xff white.
            const missingPbmOut = join(tempDir, 'odd-missing.pbm');
            const missingPgmOut = join(tempDir, 'odd-missing.pgm');
            const missingPpmOut = join(tempDir, 'odd-missing.ppm');

            expect(
                await convertDjvuPageToImage(photoPath, missingPbmOut, 1, 'miss-pbm', {
                    format: 'pbm',
                    mode: 'mask',
                    targetWidthPx: oddWidth,
                    targetHeightPx: oddHeight,
                }),
            ).toMatchObject({ success: true, width: oddWidth, height: oddHeight, present: false });
            expect(
                (await readFile(missingPbmOut)).equals(
                    Buffer.from(concatBytes([encodePbmP4Header(oddWidth, oddHeight), new Uint8Array(Math.ceil(oddWidth / 8) * oddHeight)])),
                ),
            ).toBe(true);

            expect(
                await convertDjvuPageToImage(photoPath, missingPgmOut, 1, 'miss-pgm', {
                    format: 'pgm',
                    mode: 'mask',
                    targetWidthPx: oddWidth,
                    targetHeightPx: oddHeight,
                }),
            ).toMatchObject({ success: true, width: oddWidth, height: oddHeight, present: false });
            expect(
                (await readFile(missingPgmOut)).equals(
                    Buffer.from(concatBytes([encodePgmP5Header(oddWidth, oddHeight), new Uint8Array(oddWidth * oddHeight).fill(255)])),
                ),
            ).toBe(true);

            expect(
                await convertDjvuPageToImage(photoPath, missingPpmOut, 1, 'miss-ppm', {
                    format: 'ppm',
                    mode: 'mask',
                    targetWidthPx: oddWidth,
                    targetHeightPx: oddHeight,
                }),
            ).toMatchObject({ success: true, width: oddWidth, height: oddHeight, present: false });
            expect(
                (await readFile(missingPpmOut)).equals(
                    Buffer.from(concatBytes([encodePpmP6Header(oddWidth, oddHeight), new Uint8Array(oddWidth * oddHeight * 3).fill(255)])),
                ),
            ).toBe(true);
        },
        DJVU_TEST_TIMEOUT_MS,
    );

    it(
        'rejects truncated documents and malformed text zones cleanly without impairing subsequent reads',
        async () => {
            const truncatedPath = join(FIXTURE_ROOT, 'corrupt-truncated.djvu');
            await expect(renderDjvuPagePreview(truncatedPath, 1, undefined)).rejects.toThrow();

            const malformedPath = join(tempDir, 'malformed-zones.djvu');
            await writeFile(
                malformedPath,
                makeForm('DJVU', [makeInfoChunk(100, 100, 300), buildMalformedTextZoneTxta([1, 6, 5])], true),
            );
            await expect(detectDjvuHasText(malformedPath)).rejects.toThrow(/corrupt_text/iu);
            await expect(readDjvuPageTextRaw(malformedPath, 1, true)).rejects.toThrow(/corrupt_text/iu);
            await expect(readDjvuPageTextRaw(malformedPath, 1, false)).rejects.toThrow(/corrupt_text/iu);

            const healthyInfo = await getDjvuPageSourceInfoForViewing(join(FIXTURE_ROOT, 'photo-art.djvu'), 1);
            expect(healthyInfo.pageSize).toMatchObject({ width: 640, height: 480 });
        },
        DJVU_TEST_TIMEOUT_MS,
    );
});
