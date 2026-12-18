import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { chmod, mkdir, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { deflateSync } from 'node:zlib';
import { PDFDocument } from 'pdf-lib';
import * as v from 'valibot';
import type { Request } from '@contracts/engine.generated';
import { OCR_LANGUAGE_MODEL_SHA256, type TOcrModelCode } from '@contracts/ocrLanguages';

const REPOSITORY_ROOT = resolve(import.meta.dirname, '..', '..');

const RUST_TARGET_BY_PLATFORM_ARCH = {
    'darwin-arm64': 'aarch64-apple-darwin',
    'darwin-x64': 'x86_64-apple-darwin',
    'linux-arm64': 'aarch64-unknown-linux-gnu',
    'linux-x64': 'x86_64-unknown-linux-gnu',
    'win32-arm64': 'aarch64-pc-windows-msvc',
    'win32-x64': 'x86_64-pc-windows-msvc',
} as const satisfies Readonly<Record<string, string>>;

const ENGINE_EVENT_SCHEMA = v.variant('type', [
    v.object({
        type: v.literal('progress'),
        completed: v.number(),
        total: v.number(),
    }),
    v.object({
        type: v.literal('result'),
        result: v.object({
            output: v.nullable(v.string()),
            kind: v.string(),
            report: v.record(v.string(), v.unknown()),
        }),
    }),
    v.object({
        type: v.literal('error'),
        code: v.string(),
        message: v.string(),
    }),
]);

const BBOX_SCHEMA = v.tuple([v.number(), v.number(), v.number(), v.number()]);

const CHECKPOINT_WORD_SCHEMA = v.object({
    text: v.string(),
    bbox: BBOX_SCHEMA,
    confidence: v.number(),
});

const LAYER_WORD_SCHEMA = v.object({
    text: v.string(),
    bbox: BBOX_SCHEMA,
});

const LAYER_LINE_SCHEMA = v.object({
    paragraphBreak: v.optional(v.boolean()),
    words: v.array(LAYER_WORD_SCHEMA),
});

const LAYER_BLOCK_SCHEMA = v.object({
    lines: v.array(LAYER_LINE_SCHEMA),
});

const OCR_CHECKPOINT_SCHEMA = v.object({
    version: v.literal(1),
    pageNumber: v.number(),
    text: v.string(),
    words: v.optional(v.array(CHECKPOINT_WORD_SCHEMA), []),
    layer: v.optional(
        v.nullable(
            v.object({
                blocks: v.array(LAYER_BLOCK_SCHEMA),
            }),
        ),
        null,
    ),
});

export interface IOcrRecognizedWord {
    readonly text: string;
    readonly bbox: readonly [number, number, number, number];
    readonly confidence: number;
}

export interface IOcrRecognizedPage {
    readonly pageNumber: number;
    readonly words: readonly IOcrRecognizedWord[];
    readonly paragraphs: readonly (readonly IOcrRecognizedWord[])[];
}

export interface IPnmHeaderInfo {
    readonly format: 'P5' | 'P6';
    readonly channels: 1 | 3;
    readonly width: number;
    readonly height: number;
    readonly maxValue: 255;
    readonly headerBytes: number;
    readonly pixelBytes: number;
    readonly expectedTotalBytes: number;
}

export interface IResolveEvbEngineOptions {
    readonly repositoryRoot?: string;
    readonly env?: NodeJS.ProcessEnv;
    readonly platform?: NodeJS.Platform;
    readonly arch?: string;
    readonly exists?: (path: string) => boolean;
}

export function resolveBenchmarkEvbEngineBinary(options: IResolveEvbEngineOptions = {}) {
    const repositoryRoot = options.repositoryRoot ?? REPOSITORY_ROOT;
    const env = options.env ?? process.env;
    const platform = options.platform ?? process.platform;
    const arch = options.arch ?? process.arch;
    const pathExists = options.exists ?? existsSync;
    const override = env.EVB_ENGINE_PATH?.trim();
    if (override) {
        const resolved = resolve(override);
        if (!pathExists(resolved)) {
            throw new Error(`Configured EVB_ENGINE_PATH does not exist: ${resolved}`);
        }
        return resolved;
    }

    const platformArch = `${platform}-${arch}`;
    const binaryName = platform === 'win32' ? 'evb-engine.exe' : 'evb-engine';
    const rustTarget = Object.entries(RUST_TARGET_BY_PLATFORM_ARCH).find(([key]) => key === platformArch)?.[1];
    const candidates = [
        join(repositoryRoot, 'resources', 'evb-engine', platformArch, 'bin', binaryName),
        join(repositoryRoot, '.tmp', 'evb-engine', platformArch, 'bin', binaryName),
        ...(rustTarget ? [join(repositoryRoot, 'native', 'target', rustTarget, 'release', binaryName)] : []),
        join(repositoryRoot, 'native', 'target', 'release', binaryName),
        ...(rustTarget ? [join(repositoryRoot, 'native', 'target', rustTarget, 'debug', binaryName)] : []),
        join(repositoryRoot, 'native', 'target', 'debug', binaryName),
    ];
    const found = candidates.find((candidate) => pathExists(candidate));
    if (!found) {
        throw new Error(`Unable to locate evb-engine binary. Checked: ${candidates.join(', ')}`);
    }
    return found;
}

/**
 * Verify a pinned `.traineddata` model against its registry SHA-256 and write
 * the authenticated bytes to a private staging directory so the engine never
 * reopens the untrusted source path.
 */
export async function stagePinnedOcrModel(modelDir: string, code: TOcrModelCode, stagingDir: string) {
    const sourcePath = resolve(modelDir, `${code}.traineddata`);
    const bytes = await readFile(sourcePath);
    if (createHash('sha256').update(bytes).digest('hex') !== OCR_LANGUAGE_MODEL_SHA256[code]) {
        throw new Error(`Unverified OCR benchmark input: ${sourcePath}`);
    }
    const stagedPath = join(stagingDir, `${code}.traineddata`);
    await writeFile(stagedPath, bytes, { mode: 0o600 });
    return stagedPath;
}

export function parsePnmHeader(bytes: Uint8Array): IPnmHeaderInfo | null {
    const probeLength = Math.min(bytes.byteLength, 64);
    const decoded = new TextDecoder('latin1').decode(bytes.subarray(0, probeLength));
    const match = /^(P[56])\n([1-9]\d*) ([1-9]\d*)\n255\n/u.exec(decoded);
    if (!match) {
        return null;
    }
    const rawFormat = match[1];
    if (rawFormat !== 'P5' && rawFormat !== 'P6') {
        return null;
    }
    const format: 'P5' | 'P6' = rawFormat;
    const channels: 1 | 3 = format === 'P5' ? 1 : 3;
    const width = Number(match[2]);
    const height = Number(match[3]);
    const headerBytes = match[0].length;
    const pixelBytes = width * height * channels;
    const expectedTotalBytes = headerBytes + pixelBytes;
    if (
        !Number.isSafeInteger(width) ||
        !Number.isSafeInteger(height) ||
        !Number.isSafeInteger(pixelBytes) ||
        !Number.isSafeInteger(expectedTotalBytes)
    ) {
        return null;
    }
    return {
        format,
        channels,
        width,
        height,
        maxValue: 255,
        headerBytes,
        pixelBytes,
        expectedTotalBytes,
    };
}

const PNG_SIGNATURE = Uint8Array.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

const CRC32_TABLE = (() => {
    const table = new Uint32Array(256);
    for (let i = 0; i < 256; i++) {
        let value = i;
        for (let bit = 0; bit < 8; bit++) {
            value = (value & 1) === 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
        }
        table[i] = value >>> 0;
    }
    return table;
})();

function crc32(bytes: Uint8Array) {
    let crc = 0xffffffff;
    for (let index = 0; index < bytes.length; index++) {
        crc = CRC32_TABLE[(crc ^ bytes[index]!) & 0xff]! ^ (crc >>> 8);
    }
    return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, payload: Uint8Array) {
    const chunk = new Uint8Array(12 + payload.byteLength);
    const view = new DataView(chunk.buffer);
    view.setUint32(0, payload.byteLength, false);
    for (let i = 0; i < 4; i++) {
        chunk[4 + i] = type.charCodeAt(i);
    }
    chunk.set(payload, 8);
    view.setUint32(8 + payload.byteLength, crc32(chunk.subarray(4, 8 + payload.byteLength)), false);
    return chunk;
}

function encodeGrayscalePng(width: number, height: number, pixels: Uint8Array) {
    const raw = new Uint8Array(height * (width + 1));
    for (let row = 0; row < height; row++) {
        const dst = row * (width + 1);
        raw[dst] = 0;
        raw.set(pixels.subarray(row * width, (row + 1) * width), dst + 1);
    }
    const ihdr = new Uint8Array(13);
    const ihdrView = new DataView(ihdr.buffer);
    ihdrView.setUint32(0, width, false);
    ihdrView.setUint32(4, height, false);
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 0; // grayscale
    const ihdrChunk = pngChunk('IHDR', ihdr);
    const idatChunk = pngChunk('IDAT', deflateSync(raw));
    const iendChunk = pngChunk('IEND', new Uint8Array(0));
    const out = new Uint8Array(PNG_SIGNATURE.byteLength + ihdrChunk.byteLength + idatChunk.byteLength + iendChunk.byteLength);
    let offset = 0;
    for (const part of [PNG_SIGNATURE, ihdrChunk, idatChunk, iendChunk]) {
        out.set(part, offset);
        offset += part.byteLength;
    }
    return out;
}

/**
 * Crop a binary PGM (`P5`) buffer to `[left, top, right, bottom]` and encode it
 * as an exact 8-bit lossless grayscale PNG for lossless PDF embedding.
 */
export function cropPgmToPng(
    bytes: Uint8Array,
    cropBox: readonly [number, number, number, number],
): { png: Uint8Array; left: number; top: number; width: number; height: number } | null {
    const header = parsePnmHeader(bytes);
    if (header === null || header.format !== 'P5' || bytes.byteLength < header.expectedTotalBytes) {
        return null;
    }
    const left = Math.max(0, Math.min(header.width - 1, Math.floor(cropBox[0])));
    const top = Math.max(0, Math.min(header.height - 1, Math.floor(cropBox[1])));
    const right = Math.max(left, Math.min(header.width, Math.ceil(cropBox[2])));
    const bottom = Math.max(top, Math.min(header.height, Math.ceil(cropBox[3])));
    const width = right - left;
    const height = bottom - top;
    if (width < 4 || height < 4) {
        return null;
    }
    const pixels = new Uint8Array(width * height);
    for (let row = 0; row < height; row++) {
        const srcStart = header.headerBytes + (top + row) * header.width + left;
        pixels.set(bytes.subarray(srcStart, srcStart + width), row * width);
    }
    return {
        png: encodeGrayscalePng(width, height, pixels),
        left,
        top,
        width,
        height,
    };
}

export async function writeLosslessPngPdf(pages: readonly { readonly png: Uint8Array; readonly dpi: number }[], outputPath: string) {
    const pdf = await PDFDocument.create();
    pdf.setCreationDate(new Date(0));
    pdf.setModificationDate(new Date(0));
    for (const { png, dpi } of pages) {
        const embedded = await pdf.embedPng(png);
        const widthPoints = (embedded.width * 72) / dpi;
        const heightPoints = (embedded.height * 72) / dpi;
        const page = pdf.addPage([widthPoints, heightPoints]);
        page.drawImage(embedded, {
            x: 0,
            y: 0,
            width: widthPoints,
            height: heightPoints,
        });
    }
    const bytes = await pdf.save({
        useObjectStreams: false,
        addDefaultPage: false,
    });
    await writeFile(outputPath, bytes, { mode: 0o600 });
}

export function extractCheckpointParagraphs(
    layer: v.InferOutput<typeof OCR_CHECKPOINT_SCHEMA>['layer'],
    checkpointWords: readonly IOcrRecognizedWord[],
): readonly (readonly IOcrRecognizedWord[])[] {
    if (!layer || layer.blocks.length === 0) {
        return [];
    }
    const pool = new Map<string, Array<{ readonly word: IOcrRecognizedWord; used: boolean }>>();
    for (const word of checkpointWords) {
        const bucket = pool.get(word.text);
        const entry = { word, used: false };
        if (bucket) {
            bucket.push(entry);
        } else {
            pool.set(word.text, [entry]);
        }
    }

    const matchConfidence = (text: string, bbox: readonly [number, number, number, number]) => {
        const bucket = pool.get(text);
        if (!bucket) {
            return 0;
        }
        let bestEntry: { readonly word: IOcrRecognizedWord; used: boolean } | undefined;
        let bestDistance = Number.POSITIVE_INFINITY;
        for (const entry of bucket) {
            if (entry.used) {
                continue;
            }
            const distance =
                Math.abs(entry.word.bbox[0] - bbox[0]) +
                Math.abs(entry.word.bbox[1] - bbox[1]) +
                Math.abs(entry.word.bbox[2] - bbox[2]) +
                Math.abs(entry.word.bbox[3] - bbox[3]);
            if (distance < bestDistance) {
                bestDistance = distance;
                bestEntry = entry;
            }
        }
        if (!bestEntry) {
            return 0;
        }
        bestEntry.used = true;
        return bestEntry.word.confidence;
    };

    const paragraphs: IOcrRecognizedWord[][] = [];
    for (const block of layer.blocks) {
        let current: IOcrRecognizedWord[] = [];
        for (const line of block.lines) {
            if (line.paragraphBreak && current.length > 0) {
                paragraphs.push(current);
                current = [];
            }
            for (const word of line.words) {
                current.push({
                    text: word.text,
                    bbox: word.bbox,
                    confidence: matchConfidence(word.text, word.bbox),
                });
            }
        }
        if (current.length > 0) {
            paragraphs.push(current);
        }
    }
    return paragraphs;
}

async function runEvbEngineOcrJob(binaryPath: string, request: Request) {
    const child = spawn(binaryPath, ['run'], {
        stdio: ['pipe', 'pipe', 'pipe'],
        windowsHide: true,
    });
    let stderr = '';
    child.stderr.setEncoding('utf8').on('data', (chunk: string) => {
        stderr = (stderr + chunk).slice(-8192);
    });
    let jobResult: { readonly output: string | null; readonly kind: string; readonly report: Record<string, unknown> } | null = null;
    let engineError: Error | null = null;

    const done = new Promise<{ readonly output: string | null; readonly kind: string; readonly report: Record<string, unknown> }>(
        (resolvePromise, rejectPromise) => {
            child.on('error', (error) => {
                rejectPromise(error);
            });
            child.stdin.on('error', () => {
                // Reported on process close / engine error event.
            });
            createInterface({ input: child.stdout, crlfDelay: Infinity }).on('line', (line) => {
                if (!line.trim()) {
                    return;
                }
                try {
                    const event = v.parse(ENGINE_EVENT_SCHEMA, JSON.parse(line));
                    if (event.type === 'error') {
                        engineError = new Error(`evb-engine ${event.code}: ${event.message}`);
                    } else if (event.type === 'result') {
                        jobResult = event.result;
                    }
                } catch (error) {
                    engineError = error instanceof Error ? error : new Error(String(error));
                    child.kill('SIGTERM');
                }
            });
            child.once('close', (code, signal) => {
                if (engineError) {
                    rejectPromise(engineError);
                    return;
                }
                if (!jobResult) {
                    rejectPromise(new Error(stderr.trim() || `evb-engine exited without a result (${signal ?? code})`));
                    return;
                }
                resolvePromise(jobResult);
            });
        },
    );

    child.stdin.end(`${JSON.stringify(request)}\n`);
    return done;
}

async function readEvbEngineOcrCheckpoints(scratchDir: string, outputRelativePath: string | null) {
    const candidateDirs: string[] = [];
    if (outputRelativePath) {
        candidateDirs.push(dirname(join(scratchDir, outputRelativePath)));
    } else if (existsSync(scratchDir)) {
        const entries = await readdir(scratchDir, { withFileTypes: true });
        for (const entry of entries) {
            if (entry.isDirectory()) {
                candidateDirs.push(join(scratchDir, entry.name));
            }
        }
        candidateDirs.push(scratchDir);
    }

    const pages = new Map<number, IOcrRecognizedPage>();
    for (const dir of candidateDirs) {
        if (!existsSync(dir)) {
            continue;
        }
        const entries = await readdir(dir, { withFileTypes: true });
        const pageFiles = entries
            .filter((entry) => entry.isFile() && /^page-(\d+)\.json$/u.test(entry.name))
            .sort((left, right) => left.name.localeCompare(right.name));
        if (pageFiles.length === 0) {
            continue;
        }
        for (const file of pageFiles) {
            const parsed = v.parse(OCR_CHECKPOINT_SCHEMA, JSON.parse(await readFile(join(dir, file.name), 'utf8')));
            pages.set(parsed.pageNumber, {
                pageNumber: parsed.pageNumber,
                words: parsed.words,
                paragraphs: extractCheckpointParagraphs(parsed.layer, parsed.words),
            });
        }
        if (pages.size > 0) {
            break;
        }
    }
    return pages;
}

export async function createPrivateBenchmarkTempDir(prefix: string) {
    const dir = await mkdtemp(join(tmpdir(), prefix));
    await chmod(dir, 0o700);
    return dir;
}

export interface IRecognizePdfWithEvbEngineParams {
    readonly pdfPath: string;
    readonly model: TOcrModelCode;
    readonly modelDir: string;
    readonly dpi: number;
    readonly binaryPath?: string;
}

export async function recognizePdfPagesWithEvbEngine({ pdfPath, model, modelDir, dpi, binaryPath }: IRecognizePdfWithEvbEngineParams) {
    const resolvedBinary = binaryPath ?? resolveBenchmarkEvbEngineBinary();
    const workDir = await createPrivateBenchmarkTempDir('evb-ocr-lang-');
    try {
        const stagedModelPath = await stagePinnedOcrModel(modelDir, model, workDir);
        const scratchDir = join(workDir, 'scratch');
        await mkdir(scratchDir, { recursive: true, mode: 0o700 });
        const request: Request = {
            inputs: [pdfPath, stagedModelPath],
            scratch: scratchDir,
            job: {
                kind: 'ocr',
                options: {
                    pages: { kind: 'all', languages: [model] },
                    models: [model],
                    renderDpi: dpi,
                    qualityProfile: 'balanced',
                    supersessionPolicy: 'replace-all',
                    replaceAllAcknowledged: true,
                },
            },
        };
        const result = await runEvbEngineOcrJob(resolvedBinary, request);
        if (result.kind !== 'ocr') {
            throw new Error(`Unexpected evb-engine job kind: ${result.kind}`);
        }
        return await readEvbEngineOcrCheckpoints(scratchDir, result.output);
    } finally {
        await rm(workDir, { recursive: true, force: true });
    }
}
