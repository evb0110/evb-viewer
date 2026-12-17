import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { encodePng } from '@scripts/lib/raster-io-codec.mjs';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { OcrRasterFormatError, readOcrEngineImage } from '@electron/features/ocr/main/ocrEngineImage';

describe('readOcrEngineImage', () => {
    let root: string;

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-ocr-engine-image-'));
    });

    afterEach(async () => {
        await rm(root, { recursive: true, force: true });
    });

    it.each([
        ['P4', Buffer.concat([Buffer.from('P4\n8 1\n'), Buffer.from([0b10101010])])],
        ['P5', Buffer.concat([Buffer.from('P5\n2 1\n255\n'), Buffer.from([0, 255])])],
        ['P6', Buffer.concat([Buffer.from('P6\n1 1\n255\n'), Buffer.from([10, 20, 30])])],
    ])('passes a %s page file to the engine unchanged', async (_format, bytes) => {
        const path = join(root, 'page.pnm');
        await writeFile(path, bytes);
        const image = await readOcrEngineImage({ kind: 'file', path, width: 1, height: 1 });
        expect(Buffer.from(image)).toEqual(bytes);
    });

    it('rejects a PNG page file with a typed error', async () => {
        const path = join(root, 'page.png');
        await writeFile(path, encodePng({ width: 2, height: 1, data: new Uint8Array([0, 255]), channels: 1, depth: 8 }));
        const failure = await readOcrEngineImage({ kind: 'file', path, width: 2, height: 1 }).catch((error: unknown) => error);
        expect(failure).toBeInstanceOf(OcrRasterFormatError);
        expect(failure).toMatchObject({ code: 'OCR_RASTER_NOT_PNM', path });
    });
});
