import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import { encodePngFromPpm, readPpmDimensions, readPpmRaster, writePngFromPpm } from '@evb/scan-cleanup/core/rasterLayerDimensions';

const temporaryDirectories: string[] = [];

async function createPpm(contents: Buffer) {
    const directory = await mkdtemp(join(tmpdir(), 'evb-ppm-raster-'));
    temporaryDirectories.push(directory);
    const path = join(directory, 'page.ppm');
    await writeFile(path, contents);
    return path;
}

describe('rasterLayerDimensions PPM reads', () => {
    afterEach(async () => {
        await Promise.all(
            temporaryDirectories.splice(0).map((directory) =>
                rm(directory, {
                    force: true,
                    recursive: true,
                }),
            ),
        );
    });

    it('rejects a small declared raster with a surplus tail before materialization', async () => {
        const path = await createPpm(
            Buffer.concat([Buffer.from('P6\n1 1\n255\n', 'ascii'), Buffer.from([0x01, 0x02, 0x03]), Buffer.alloc(1024 * 1024, 0xff)]),
        );

        await expect(
            readPpmRaster(path, {
                maxDimensionPx: 100,
                maxPixels: 100,
            }),
        ).rejects.toThrow(`Surplus PPM payload for ${path}`);
        await expect(readPpmDimensions(path)).rejects.toThrow(`Surplus PPM payload for ${path}`);
    });

    it('rejects a truncated declared payload', async () => {
        const path = await createPpm(Buffer.concat([Buffer.from('P6\n2 1\n255\n', 'ascii'), Buffer.from([0x01, 0x02, 0x03])]));

        await expect(
            readPpmRaster(path, {
                maxDimensionPx: 100,
                maxPixels: 100,
            }),
        ).rejects.toThrow(`Truncated PPM payload for ${path}`);
    });

    // Poppler's PNG writer is fixed at maximum compression; scan cleanup and
    // OCR encode Poppler's PPM instead. A page larger than one encoder block
    // becomes several IDAT chunks, and every pixel must survive.
    it('encodes a PPM larger than one block as a PNG with the same pixels', async () => {
        const width = 700;
        const height = 600;
        const pixels = Buffer.alloc(width * height * 3);
        for (let index = 0; index < pixels.length; index += 1) {
            pixels[index] = (index * 7 + (index >> 9)) & 0xff;
        }
        const path = await createPpm(Buffer.concat([Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii'), pixels]));
        const pngPath = path.replace(/\.ppm$/u, '.png');

        await expect(
            writePngFromPpm(path, pngPath, {
                maxDimensionPx: 1_000,
                maxPixels: 1_000_000,
            }),
        ).resolves.toEqual({
            width,
            height,
        });
        const image = decode(await readFile(pngPath));
        expect([image.width, image.height, image.channels, image.depth]).toEqual([width, height, 3, 8]);
        expect(Buffer.from(image.data).equals(pixels)).toBe(true);
    });

    it('supports a caller-selected deflateLevel in encodePngFromPpm without altering pixels', async () => {
        const width = 400;
        const height = 300;
        const pixels = Buffer.alloc(width * height * 3);
        for (let y = 0; y < height; y += 1) {
            const fill = y % 12 < 3 ? 32 : 244;
            pixels.fill(fill, y * width * 3, (y + 1) * width * 3);
        }
        const path = await createPpm(Buffer.concat([Buffer.from(`P6\n${String(width)} ${String(height)}\n255\n`, 'ascii'), pixels]));

        const fast = await encodePngFromPpm(path, {
            maxDimensionPx: 1_000,
            maxPixels: 1_000_000,
        });
        const balanced = await encodePngFromPpm(path, {
            maxDimensionPx: 1_000,
            maxPixels: 1_000_000,
            deflateLevel: 6,
        });

        expect([balanced.width, balanced.height]).toEqual([width, height]);
        expect(balanced.bytes.byteLength).toBeLessThanOrEqual(fast.bytes.byteLength);
        const decodedFast = decode(fast.bytes);
        const decodedBalanced = decode(balanced.bytes);
        expect([decodedBalanced.width, decodedBalanced.height, decodedBalanced.channels, decodedBalanced.depth]).toEqual([
            width,
            height,
            3,
            8,
        ]);
        expect(Buffer.from(decodedBalanced.data).equals(pixels)).toBe(true);
        expect(Buffer.from(decodedBalanced.data).equals(Buffer.from(decodedFast.data))).toBe(true);
    });
});
