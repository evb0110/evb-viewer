import type * as TChildProcess from 'node:child_process';
import {EventEmitter, on} from 'node:events';
import {mkdtemp, readFile, rm, writeFile} from 'node:fs/promises';
import {existsSync, readFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {delimiter, isAbsolute, join} from 'node:path';
import {PassThrough} from 'node:stream';
import {decode as decodePng} from 'fast-png';
import {requirePageNumber} from '@contracts/pageNumbers';
import {NATIVE_SCAN_CLEANUP_ENVELOPE_SCHEMA} from '@contracts/scan-cleanup/nativeProtocolV3';
import {parse} from 'valibot';
import {afterEach, beforeEach, describe, expect, it, vi} from 'vitest';

const mocks = vi.hoisted(() => ({
    createInterface: vi.fn(),
    spawn: vi.fn(),
}));

vi.mock('node:child_process', () => ({spawn: mocks.spawn}));
vi.mock('node:readline', () => ({createInterface: mocks.createInterface}));

class MockCliSidecarProcess extends EventEmitter {
    readonly stdout = new PassThrough();

    readonly stderr = new PassThrough();

    readonly pid = 42_424;

    exitCode: number | null = null;

    signalCode: NodeJS.Signals | null = null;

    readonly kill = vi.fn();
}

class MockLineReader extends EventEmitter {
    readonly close = vi.fn(() => this.emit('close'));

    async *[Symbol.asyncIterator]() {
        for await (const [line] of on(this, 'line', {close: ['close']})) {
            yield String(line);
        }
    }
}

describe('CLI scan cleanup sidecar protocol failures', () => {
    beforeEach(() => {
        vi.resetModules();
        vi.clearAllMocks();
    });

    afterEach(() => {
        vi.restoreAllMocks();
    });

    it.each([
        ['malformed NDJSON', '{', undefined],
        [
            'schema-invalid NDJSON',
            JSON.stringify({
                version: 3,
                type: 'progress',
                progress: {},
            }),
            undefined,
        ],
        [
            'progress callback failure',
            JSON.stringify({
                version: 3,
                type: 'progress',
                progress: {
                    stage: 'page-complete',
                    completedPages: 1,
                    totalPages: 1,
                    pageNumber: requirePageNumber(1),
                    classification: 'single-uncut-page',
                    confidence: 0.9,
                },
            }),
            new Error('CLI progress consumer failed'),
        ],
    ] as const)('closes stdout and terminates the process group on %s', async (_label, line, progressError) => {
        const child = new MockCliSidecarProcess();
        const lines = new MockLineReader();
        const processKill = vi.spyOn(process, 'kill').mockReturnValue(true);
        mocks.spawn.mockReturnValue(child);
        mocks.createInterface.mockReturnValue(lines);
        const {runCliScanCleanupSidecar} = await import('@scripts/scanCleanupCliAdapters');
        const run = runCliScanCleanupSidecar(
            '/native/evb-scan-cleanup',
            '/scratch/manifest.json',
            new AbortController().signal,
            vi.fn(),
            () => {
                if (progressError !== undefined) {
                    throw progressError;
                }
            },
        );

        lines.emit('line', line);

        await vi.waitFor(() => expect(lines.close).toHaveBeenCalledOnce());
        // Windows has no POSIX process groups; the adapter terminates the child itself there.
        if (process.platform === 'win32') {
            expect(child.kill).toHaveBeenCalledWith('SIGTERM');
        } else {
            expect(processKill).toHaveBeenCalledWith(-child.pid, 'SIGTERM');
        }
        child.exitCode = 1;
        child.emit('exit', null, 'SIGTERM');
        if (progressError === undefined) {
            await expect(run).rejects.toBeInstanceOf(Error);
        } else {
            await expect(run).rejects.toBe(progressError);
        }
    });
});

describe('CLI scan cleanup sidecar protocol compatibility', () => {
    it.each(['analysis-progress-v3', 'page-complete-progress-v3'])('accepts the Rust golden envelope %s', (fixture) => {
        const json = readFileSync(`native/scan-cleanup/tests/fixtures/protocol/${fixture}.json`, 'utf8');
        const envelope: unknown = JSON.parse(json);
        expect(parse(NATIVE_SCAN_CLEANUP_ENVELOPE_SCHEMA, envelope, {abortEarly: true})).toEqual(envelope);
    });
});

/** Two pixels on a white page; the mask gives the left pixel ink and the right pixel paper. */
const HARD_MASK_INK_THEN_PAPER = Buffer.concat([Buffer.from('P4\n2 1\n', 'ascii'), Buffer.from([0x80])]);
/** Opacity samples: the left pixel is opaque (255) and the right pixel is clear. */
const SOFT_ALPHA_OPAQUE_THEN_CLEAR = Buffer.concat([Buffer.from('P5\n2 1\n255\n', 'ascii'), Buffer.from([255, 0])]);

const layeredMaskMagick = process.env.EVB_SCAN_CLEANUP_MAGICK_PATH ?? 'magick';
const layeredMaskMagickAvailable = isAbsolute(layeredMaskMagick)
    ? existsSync(layeredMaskMagick)
    : (process.env.PATH ?? '').split(delimiter).some((directory) => existsSync(join(directory, layeredMaskMagick)));

describe.skipIf(!layeredMaskMagickAvailable)('CLI layered-mask fallback polarity', () => {
    beforeEach(async () => {
        // The file mocks node:child_process for the sidecar protocol. These cases
        // spawn the real ImageMagick that the fallback runs.
        const actual = await vi.importActual<typeof TChildProcess>('node:child_process');
        mocks.spawn.mockImplementation(actual.spawn);
    });

    /**
     * Flattens a two-pixel page through the fallback and returns the red channel
     * of the left and right pixels. Ink on the left is black (0) when it is
     * composited opaque over the white background, and paper on the right is white (255).
     */
    async function flattenTwoPixelPage(
        mask: Buffer,
        manifestLine: (paths: {background: string; foreground: string; mask: string}) => string[],
    ) {
        const directory = await mkdtemp(join(tmpdir(), 'layered-mask-fallback-'));
        try {
            const background = join(directory, 'background.ppm');
            const foreground = join(directory, 'foreground.ppm');
            const maskPath = join(directory, 'mask.netpbm');
            await Promise.all([
                writeFile(background, Buffer.concat([Buffer.from('P6\n2 1\n255\n', 'ascii'), Buffer.alloc(6, 255)])),
                writeFile(foreground, Buffer.concat([Buffer.from('P6\n2 1\n255\n', 'ascii'), Buffer.alloc(6, 0)])),
                writeFile(maskPath, mask),
            ]);
            const {flattenLayeredManifestPage} = await import('@scripts/flattenLayeredManifestPage');
            const flattenedPath = await flattenLayeredManifestPage(
                manifestLine({
                    background,
                    foreground,
                    mask: maskPath,
                }),
                directory,
                layeredMaskMagick,
                {},
            );
            const decoded = decodePng(await readFile(flattenedPath));
            // ImageMagick writes a two-colour result as a 1-bit palette PNG; the
            // single-colour fallback is a 1-bit gray PNG, and the colored one is 8-bit.
            const sample = (index: number) => {
                if (decoded.depth !== 1) {
                    return decoded.data[index * decoded.channels]!;
                }
                const bit = (decoded.data[index >> 3]! >> (7 - (index & 7))) & 1;
                return decoded.palette ? decoded.palette[bit]![0]! : bit * 255;
            };
            return [sample(0), sample(1)];
        } finally {
            await rm(directory, {
                recursive: true,
                force: true,
            });
        }
    }

    it('keeps hard stencil ink opaque in the layered-jpeg fallback', async () => {
        expect(
            await flattenTwoPixelPage(HARD_MASK_INK_THEN_PAPER, ({background, mask}) => [
                'layered-jpeg',
                '72',
                '144',
                '85',
                background,
                mask,
            ]),
        ).toEqual([0, 255]);
    });

    it('inverts affine masks that declare an inverted decode in the fallback', async () => {
        expect(
            await flattenTwoPixelPage(SOFT_ALPHA_OPAQUE_THEN_CLEAR, ({background, foreground, mask}) => [
                'affine-masked-layered-jpeg',
                '72',
                '144',
                '85',
                background,
                foreground,
                mask,
                '72',
                '0',
                '0',
                '144',
                '0',
                '0',
                'inverted',
            ]),
        ).toEqual([255, 0]);
    });
});
