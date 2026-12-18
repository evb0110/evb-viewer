import { execFile, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync } from 'node:fs';
import { copyFile, mkdir, open, readdir, readFile, stat, writeFile } from 'node:fs/promises';
import { basename, dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { promisify } from 'node:util';
import { PDFDocument } from 'pdf-lib';
import { tsImport } from 'tsx/esm/api';

const execFileAsync = promisify(execFile);

const RUST_TARGET_BY_PLATFORM_ARCH = Object.freeze({
    'darwin-arm64': 'aarch64-apple-darwin',
    'darwin-x64': 'x86_64-apple-darwin',
    'linux-arm64': 'aarch64-unknown-linux-gnu',
    'linux-x64': 'x86_64-unknown-linux-gnu',
    'win32-arm64': 'aarch64-pc-windows-msvc',
    'win32-x64': 'x86_64-pc-windows-msvc',
});

/** Sub-languages automatically loaded by pinned model configs in `evb-ocr-policy`. */
export const OCR_MODEL_SUBLANGUAGES = Object.freeze({
    ell: Object.freeze(['grc']),
});

/** Optional early-print rereading models consulted lazily by `evb-engine` for Latin-script pages. */
export const EARLY_PRINT_MODEL_CODES = Object.freeze(['ita_old', 'fra', 'lat_dictionary']);

const LATIN_SCRIPT_LANGUAGE_CODES = new Set([
    'eng',
    'fra',
    'spa',
    'por',
    'ita',
    'nld',
    'deu',
    'pol',
    'ces',
    'slk',
    'hun',
    'ron',
    'swe',
    'dan',
    'nor',
    'fin',
    'hrv',
    'ind',
    'vie',
    'lat',
    'tur',
    'kmr',
    'lit',
    'lav',
    'isl',
    'sqi',
]);

/**
 * Recognition option presets matching `OcrOptions` (`qualityProfile`, `preprocessingMode`).
 * @type {Readonly<{qualityProfile: 'balanced', preprocessingMode: 'off'}>}
 */
export const DEFAULT_OCR_RECOGNITION_OPTIONS = Object.freeze({
    qualityProfile: 'balanced',
    preprocessingMode: 'off',
});

/** @type {Readonly<{qualityProfile: 'poor-scan', preprocessingMode: 'clean'}>} */
export const POOR_SCAN_OCR_RECOGNITION_OPTIONS = Object.freeze({
    qualityProfile: 'poor-scan',
    preprocessingMode: 'clean',
});

/** @type {Readonly<Record<string, Readonly<{qualityProfile: 'balanced' | 'accurate' | 'poor-scan', preprocessingMode: 'off' | 'clean'}>>>} */
export const OCR_QUALITY_RECOGNITION_PRESETS = Object.freeze({
    defaults: DEFAULT_OCR_RECOGNITION_OPTIONS,
    'balanced-clean': Object.freeze({
        qualityProfile: 'balanced',
        preprocessingMode: 'clean',
    }),
    accurate: Object.freeze({
        qualityProfile: 'accurate',
        preprocessingMode: 'off',
    }),
    'poor-scan': POOR_SCAN_OCR_RECOGNITION_OPTIONS,
});

/**
 * @typedef {'balanced' | 'accurate' | 'poor-scan'} TOcrQualityProfile
 * @typedef {'off' | 'clean'} TOcrPreprocessingMode
 * @typedef {'missing-only' | 'replace-evb' | 'replace-all'} TOcrSupersessionPolicy
 * @typedef {{
 *   qualityProfile?: TOcrQualityProfile,
 *   preprocessingMode?: TOcrPreprocessingMode,
 *   pageSegmentationMode?: number,
 * }} IOcrRecognitionPresetOptions
 * @typedef {{
 *   code: string,
 *   severity: 'info' | 'warning',
 *   message: string,
 *   pageNumber?: number,
 * }} IOcrDiagnostic
 * @typedef {{
 *   text: string,
 *   bbox: [number, number, number, number],
 *   confidence: number,
 * }} IOcrCheckpointWord
 * @typedef {{
 *   text: string,
 *   bbox: [number, number, number, number],
 *   direction?: 'ltr' | 'rtl',
 *   spaceAfter?: boolean,
 * }} IOcrLayerWord
 * @typedef {{
 *   bbox: [number, number, number, number],
 *   direction?: 'ltr' | 'rtl',
 *   words: IOcrLayerWord[],
 * }} IOcrLayerLine
 * @typedef {{
 *   role?: string,
 *   lines: IOcrLayerLine[],
 * }} IOcrLayerBlock
 * @typedef {{
 *   rasterWidthPx: number,
 *   rasterHeightPx: number,
 *   renderedWidthPx?: number,
 *   renderedHeightPx?: number,
 *   preprocessInverse?: number[],
 *   blocks: IOcrLayerBlock[],
 * }} IOcrLayer
 * @typedef {{
 *   version: number,
 *   pageNumber: number,
 *   layer: IOcrLayer | null,
 *   text: string,
 *   words: IOcrCheckpointWord[],
 *   meanConfidence: number | null,
 *   diagnostics: IOcrDiagnostic[],
 * }} IOcrCheckpoint
 * @typedef {{
 *   outcome: 'selected' | 'written' | 'no-pages-to-process' | 'no-text-recognized' | 'failed',
 *   pageCount: number,
 *   requestedPages: number,
 *   recognizedPages: number,
 *   neededModels: string[],
 *   optionalModels: string[],
 *   errors: string[],
 *   diagnostics: IOcrDiagnostic[],
 *   omittedCount: number,
 *   resultSha256?: string,
 * }} IOcrReport
 */

/**
 * @param {string} repositoryRoot
 * @param {{
 *   env?: NodeJS.ProcessEnv,
 *   platform?: NodeJS.Platform,
 *   arch?: string,
 *   exists?: (path: string) => boolean,
 * }} [options]
 */
export function resolveEvbEngineBinary(repositoryRoot, options = {}) {
    const env = options.env ?? process.env;
    const platform = options.platform ?? process.platform;
    const arch = options.arch ?? process.arch;
    const pathExists = options.exists ?? existsSync;
    const override = env.EVB_ENGINE_PATH?.trim();
    if (override) {
        const resolved = resolve(override);
        return {
            binaryPath: pathExists(resolved) ? resolved : null,
            configuredPath: resolved,
            source: /** @type {'env'} */ ('env'),
            searchedPaths: [resolved],
        };
    }

    const platformArch = `${platform}-${arch}`;
    const binaryName = platform === 'win32' ? 'evb-engine.exe' : 'evb-engine';
    const rustTarget = /** @type {Record<string, string>} */ (RUST_TARGET_BY_PLATFORM_ARCH)[platformArch];
    const candidates = [
        join(repositoryRoot, 'resources', 'evb-engine', platformArch, 'bin', binaryName),
        join(repositoryRoot, '.tmp', 'evb-engine', platformArch, 'bin', binaryName),
        ...(rustTarget ? [join(repositoryRoot, 'native', 'target', rustTarget, 'release', binaryName)] : []),
        join(repositoryRoot, 'native', 'target', 'release', binaryName),
        ...(rustTarget ? [join(repositoryRoot, 'native', 'target', rustTarget, 'debug', binaryName)] : []),
        join(repositoryRoot, 'native', 'target', 'debug', binaryName),
    ];
    const found = candidates.find((candidate) => pathExists(candidate)) ?? null;
    return {
        binaryPath: found,
        configuredPath: null,
        source: /** @type {'discovered'} */ ('discovered'),
        searchedPaths: candidates,
    };
}

/**
 * Probe the native `evb-engine` executable and compute its SHA-256 identity receipt.
 * @param {string} binaryPath
 */
export async function probeEvbEngineBinary(binaryPath) {
    const [result, bytes] = await Promise.all([execFileAsync(binaryPath, ['--version'], { timeout: 10_000 }), readFile(binaryPath)]);
    return {
        name: 'evb-engine',
        binary: binaryPath,
        version: `${result.stdout}\n${result.stderr}`.trim(),
        bytes: bytes.byteLength,
        sha256: createHash('sha256').update(bytes).digest('hex'),
    };
}

/**
 * Expand requested language codes with their required sub-languages (e.g. `ell` -> `grc`)
 * and optional early-print models when explicitly required.
 * @param {readonly string[]} languageCodes
 * @param {{ requireEarlyPrintModels?: boolean }} [options]
 * @returns {string[]}
 */
export function expandRequiredOcrModels(languageCodes, options = {}) {
    /** @type {string[]} */
    const models = [];
    const seen = new Set();
    /** @param {string} code */
    const add = (code) => {
        const trimmed = code.trim();
        if (!trimmed || seen.has(trimmed)) {
            return;
        }
        seen.add(trimmed);
        models.push(trimmed);
        const sublanguages = /** @type {Record<string, readonly string[] | undefined>} */ (OCR_MODEL_SUBLANGUAGES)[trimmed];
        if (sublanguages) {
            for (const sub of sublanguages) {
                add(sub);
            }
        }
    };
    for (const code of languageCodes) {
        for (const part of code.split('+')) {
            add(part);
        }
    }
    if (options.requireEarlyPrintModels && models.some((code) => LATIN_SCRIPT_LANGUAGE_CODES.has(code))) {
        add('ita_old');
        add('fra');
        if (seen.has('lat')) {
            add('lat_dictionary');
        }
    }
    return models;
}

/**
 * Resolve ordered `models` and matching `inputs[1..]` `.traineddata` paths for an `evb-engine` OCR job.
 * Required models missing on disk are reported in `missingModels`. Available optional early-print
 * models are appended lazily because `evb-engine` only reads model inputs referenced by pages.
 *
 * @param {{
 *   tessdataDirectory: string,
 *   requiredLanguages: readonly string[],
 *   requireEarlyPrintModels?: boolean,
 *   includeAvailableEarlyPrintModels?: boolean,
 *   exists?: (path: string) => boolean,
 * }} params
 */
export function resolveOcrJobModelInputs({
    tessdataDirectory,
    requiredLanguages,
    requireEarlyPrintModels = false,
    includeAvailableEarlyPrintModels = true,
    exists = existsSync,
}) {
    const requiredModels = expandRequiredOcrModels(requiredLanguages, { requireEarlyPrintModels });
    /** @type {string[]} */
    const models = [];
    const modelPaths = [];
    const missingModels = [];
    const seen = new Set();

    for (const code of requiredModels) {
        const modelPath = join(tessdataDirectory, `${code}.traineddata`);
        if (!exists(modelPath)) {
            missingModels.push(code);
            continue;
        }
        seen.add(code);
        models.push(code);
        modelPaths.push(modelPath);
    }

    if (includeAvailableEarlyPrintModels && requiredModels.some((code) => LATIN_SCRIPT_LANGUAGE_CODES.has(code))) {
        const optionalCandidates = ['ita_old', 'fra', ...(requiredModels.includes('lat') ? ['lat_dictionary'] : [])];
        for (const code of optionalCandidates) {
            if (seen.has(code)) {
                continue;
            }
            const modelPath = join(tessdataDirectory, `${code}.traineddata`);
            if (exists(modelPath)) {
                seen.add(code);
                models.push(code);
                modelPaths.push(modelPath);
            }
        }
    }

    return {
        requiredModels,
        models,
        modelPaths,
        missingModels,
    };
}

/**
 * Build a protocol-valid `evb-engine` OCR request (`{ inputs, scratch, job: { kind: 'ocr', options } }`).
 *
 * @param {{
 *   sourcePdfPath: string,
 *   scratchDir: string,
 *   pages:
 *     | { kind: 'all', pageCount?: number, languages: string[] }
 *     | { kind: 'range', firstPage: number, lastPage: number, languages: string[] }
 *     | { kind: 'ranges', ranges: Array<{ firstPage: number, lastPage: number }>, languages: string[] }
 *     | { kind: 'pages', pages: Array<{ pageNumber: number, languages: string[] }> },
 *   models: readonly string[],
 *   modelPaths: readonly string[],
 *   renderDpi?: number,
 *   recognitionOptions?: IOcrRecognitionPresetOptions,
 *   supersessionPolicy?: TOcrSupersessionPolicy,
 *   replaceAllAcknowledged?: boolean,
 *   selectOnly?: boolean,
 *   cores?: number,
 *   memoryMb?: number,
 * }} params
 */
export function buildOcrJobRequest({
    sourcePdfPath,
    scratchDir,
    pages,
    models,
    modelPaths,
    renderDpi,
    recognitionOptions,
    supersessionPolicy = 'replace-all',
    replaceAllAcknowledged = true,
    selectOnly,
    cores,
    memoryMb,
}) {
    if (models.length !== modelPaths.length) {
        throw new Error(`OCR request model count (${models.length}) does not match modelPaths count (${modelPaths.length})`);
    }
    if (supersessionPolicy === 'replace-all' && replaceAllAcknowledged !== true) {
        throw new Error('replace-all OCR requires replaceAllAcknowledged=true');
    }
    /** @type {Record<string, unknown>} */
    const options = {
        pages,
        models: [...models],
    };
    if (renderDpi !== undefined) {
        options.renderDpi = renderDpi;
    }
    if (recognitionOptions?.qualityProfile !== undefined) {
        options.qualityProfile = recognitionOptions.qualityProfile;
    }
    if (recognitionOptions?.preprocessingMode !== undefined) {
        options.preprocessingMode = recognitionOptions.preprocessingMode;
    }
    if (recognitionOptions?.pageSegmentationMode !== undefined) {
        options.pageSegmentationMode = recognitionOptions.pageSegmentationMode;
    }
    if (supersessionPolicy !== undefined) {
        options.supersessionPolicy = supersessionPolicy;
    }
    if (replaceAllAcknowledged !== undefined) {
        options.replaceAllAcknowledged = replaceAllAcknowledged;
    }
    if (selectOnly !== undefined) {
        options.selectOnly = selectOnly;
    }
    /** @type {Record<string, unknown>} */
    const request = {
        inputs: [sourcePdfPath, ...modelPaths],
        scratch: scratchDir,
        job: {
            kind: 'ocr',
            options,
        },
    };
    if (cores !== undefined) {
        request.cores = cores;
    }
    if (memoryMb !== undefined) {
        request.memoryMb = memoryMb;
    }
    return request;
}

/**
 * Parse one NDJSON event line emitted by `evb-engine`.
 * @param {string} line
 */
export function parseEvbEngineEvent(line) {
    const parsed = /** @type {Record<string, unknown>} */ (JSON.parse(line));
    if (parsed.type === 'progress' && typeof parsed.completed === 'number' && typeof parsed.total === 'number') {
        return {
            type: /** @type {'progress'} */ ('progress'),
            completed: parsed.completed,
            total: parsed.total,
        };
    }
    if (parsed.type === 'result' && parsed.result && typeof parsed.result === 'object') {
        return {
            type: /** @type {'result'} */ ('result'),
            result: /** @type {{ output: string | null, kind: string, report: Record<string, unknown> }} */ (parsed.result),
        };
    }
    if (parsed.type === 'error' && typeof parsed.code === 'string' && typeof parsed.message === 'string') {
        return {
            type: /** @type {'error'} */ ('error'),
            code: parsed.code,
            message: parsed.message,
        };
    }
    throw new Error(`Unexpected evb-engine event payload: ${line.slice(0, 200)}`);
}

/**
 * Execute one request in an isolated `evb-engine run` process (NDJSON on stdin/stdout).
 * @param {string} binaryPath
 * @param {Record<string, unknown>} request
 * @param {{
 *   onProgress?: (completed: number, total: number) => void,
 *   timeoutMs?: number,
 * }} [options]
 */
export async function runEvbEngineJob(binaryPath, request, options = {}) {
    const child = spawn(binaryPath, ['run'], {
        stdio: ['pipe', 'pipe', 'pipe'],
        windowsHide: true,
    });
    let stderr = '';
    child.stderr.setEncoding('utf8').on('data', (chunk) => {
        stderr = (stderr + chunk).slice(-8192);
    });
    /** @type {Array<{ completed: number, total: number }>} */
    const progressEvents = [];
    /** @type {{ output: string | null, kind: string, report: Record<string, unknown> } | null} */
    let jobResult = null;
    /** @type {Error | null} */
    let engineFailure = null;
    /** @type {NodeJS.Timeout | undefined} */
    let timer;

    const completed = new Promise((resolvePromise, rejectPromise) => {
        if (options.timeoutMs !== undefined && options.timeoutMs > 0) {
            timer = setTimeout(() => {
                engineFailure = Object.assign(new Error(`evb-engine timed out after ${options.timeoutMs} ms`), {
                    code: 'timeout',
                });
                child.kill('SIGTERM');
            }, options.timeoutMs);
        }
        child.on('error', (error) => {
            rejectPromise(error);
        });
        child.stdin.on('error', () => {
            // Handled by process close / engine error event.
        });
        createInterface({ input: child.stdout, crlfDelay: Infinity }).on('line', (line) => {
            if (!line.trim()) {
                return;
            }
            try {
                const event = parseEvbEngineEvent(line);
                if (event.type === 'progress') {
                    progressEvents.push({ completed: event.completed, total: event.total });
                    options.onProgress?.(event.completed, event.total);
                } else if (event.type === 'error') {
                    engineFailure = Object.assign(new Error(event.message), { code: event.code });
                } else {
                    jobResult = event.result;
                }
            } catch (error) {
                engineFailure = error instanceof Error ? error : new Error(String(error));
                child.kill('SIGTERM');
            }
        });
        child.once('close', (code, signal) => {
            if (timer !== undefined) {
                clearTimeout(timer);
            }
            if (engineFailure) {
                rejectPromise(engineFailure);
                return;
            }
            if (!jobResult) {
                rejectPromise(new Error(stderr.trim() || `evb-engine exited without a result (${signal ?? code})`));
                return;
            }
            resolvePromise({ result: jobResult, progressEvents });
        });
    });

    child.stdin.end(`${JSON.stringify(request)}\n`);
    return /** @type {Promise<{ result: { output: string | null, kind: string, report: Record<string, unknown> }, progressEvents: Array<{ completed: number, total: number }> }>} */ (
        completed
    );
}

/**
 * Maintain a warm `evb-engine serve` process for short sequential requests
 * (such as viewer text extraction or PDF structure checks).
 * @param {string} binaryPath
 */
export function createEvbEngineServer(binaryPath) {
    const child = spawn(binaryPath, ['serve'], {
        stdio: ['pipe', 'pipe', 'pipe'],
        windowsHide: true,
    });
    let stderr = '';
    child.stderr.setEncoding('utf8').on('data', (chunk) => {
        stderr = (stderr + chunk).slice(-8192);
    });
    let closed = false;
    /** @type {{ resolve: (value: { output: string | null, kind: string, report: Record<string, unknown> }) => void, reject: (reason: unknown) => void, onProgress?: ((completed: number, total: number) => void) | undefined } | null} */
    let active = null;
    /** @type {Promise<void>} */
    let queue = Promise.resolve();
    const exitPromise = new Promise((resolveExit) => {
        child.once('close', (code, signal) => {
            closed = true;
            if (active) {
                const pending = active;
                active = null;
                pending.reject(new Error(stderr.trim() || `evb-engine serve exited (${signal ?? code})`));
            }
            resolveExit(undefined);
        });
    });

    child.on('error', (error) => {
        closed = true;
        if (active) {
            const pending = active;
            active = null;
            pending.reject(error);
        }
    });
    child.stdin.on('error', () => {
        // Handled by process close/error.
    });
    createInterface({ input: child.stdout, crlfDelay: Infinity }).on('line', (line) => {
        if (!line.trim() || !active) {
            return;
        }
        try {
            const event = parseEvbEngineEvent(line);
            if (event.type === 'progress') {
                active.onProgress?.(event.completed, event.total);
            } else if (event.type === 'error') {
                const pending = active;
                active = null;
                pending.reject(Object.assign(new Error(event.message), { code: event.code }));
            } else {
                const pending = active;
                active = null;
                pending.resolve(event.result);
            }
        } catch (error) {
            const pending = active;
            active = null;
            pending?.reject(error);
            child.kill('SIGTERM');
        }
    });

    return {
        /**
         * @param {Record<string, unknown>} request
         * @param {{ onProgress?: (completed: number, total: number) => void }} [options]
         */
        execute(request, options = {}) {
            const run = queue.then(
                () =>
                    new Promise((resolveRequest, rejectRequest) => {
                        if (closed) {
                            rejectRequest(new Error('evb-engine serve process is already closed'));
                            return;
                        }
                        active = {
                            resolve: resolveRequest,
                            reject: rejectRequest,
                            onProgress: options.onProgress,
                        };
                        child.stdin.write(`${JSON.stringify(request)}\n`);
                    }),
            );
            queue = run.then(
                () => undefined,
                () => undefined,
            );
            return /** @type {Promise<{ output: string | null, kind: string, report: Record<string, unknown> }>} */ (run);
        },
        async close() {
            if (!closed) {
                try {
                    child.stdin.end();
                } catch {
                    child.kill('SIGTERM');
                }
            }
            await exitPromise;
        },
    };
}

/**
 * Embed a PNG or JPEG raster losslessly into a real single-page PDF sized to `dpi`
 * (`widthPt = widthPx * 72 / dpi`, `heightPt = heightPx * 72 / dpi`).
 *
 * @param {{
 *   raster: Uint8Array | Buffer,
 *   dpi: number,
 *   outputPath: string,
 *   format?: 'png' | 'jpeg',
 * }} params
 */
export async function createLosslessRasterPdf({ raster, dpi, outputPath, format }) {
    if (!Number.isFinite(dpi) || dpi < 72 || dpi > 1200) {
        throw new Error(`Invalid raster PDF DPI: ${dpi}`);
    }
    const bytes = raster instanceof Uint8Array ? raster : new Uint8Array(raster);
    const detectedFormat =
        format ??
        (bytes.length >= 4 && bytes[0] === 0x89 && bytes[1] === 0x50 && bytes[2] === 0x4e && bytes[3] === 0x47
            ? 'png'
            : bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xd8
              ? 'jpeg'
              : null);
    if (!detectedFormat) {
        throw new Error('Unsupported raster format for lossless PDF embedding (expected PNG or JPEG)');
    }
    const pdf = await PDFDocument.create();
    pdf.setCreationDate(new Date(0));
    pdf.setModificationDate(new Date(0));
    const embedded = detectedFormat === 'png' ? await pdf.embedPng(bytes) : await pdf.embedJpg(bytes);
    const widthPoints = (embedded.width * 72) / dpi;
    const heightPoints = (embedded.height * 72) / dpi;
    const page = pdf.addPage([widthPoints, heightPoints]);
    page.drawImage(embedded, {
        x: 0,
        y: 0,
        width: widthPoints,
        height: heightPoints,
    });
    const pdfBytes = await pdf.save({
        useObjectStreams: false,
        addDefaultPage: false,
    });
    await mkdir(dirname(outputPath), { recursive: true });
    await writeFile(outputPath, pdfBytes);
    return {
        pdfPath: outputPath,
        width: embedded.width,
        height: embedded.height,
        dpi,
        format: detectedFormat,
        pdfSha256: createHash('sha256').update(pdfBytes).digest('hex'),
    };
}

/**
 * Convert one page of a DjVu document to a real single-page PDF via `evb-engine`.
 *
 * @param {{
 *   binaryPath: string,
 *   djvuPath: string,
 *   pageNumber: number,
 *   scratchDir: string,
 *   outputPath: string,
 * }} params
 */
export async function convertDjvuPageToPdf({ binaryPath, djvuPath, pageNumber, scratchDir, outputPath }) {
    await mkdir(scratchDir, { recursive: true });
    const { result } = await runEvbEngineJob(binaryPath, {
        inputs: [djvuPath],
        scratch: scratchDir,
        job: {
            kind: 'djvu-to-pdf',
            options: {
                pageNumbers: [pageNumber],
                pdfStrategy: 'direct',
            },
        },
    });
    if (result.kind !== 'djvu-to-pdf' || !result.output) {
        throw new Error(`evb-engine djvu-to-pdf produced no output for page ${pageNumber}`);
    }
    const stagedPath = join(scratchDir, result.output);
    await mkdir(dirname(outputPath), { recursive: true });
    await copyFile(stagedPath, outputPath);
    const bytes = await readFile(outputPath);
    return {
        pdfPath: outputPath,
        pageCount: Number(result.report.pageCount ?? 0),
        strategy: String(result.report.strategy ?? 'direct'),
        pdfSha256: createHash('sha256').update(bytes).digest('hex'),
    };
}

/**
 * Serialize a checkpoint `Layer` into text identically to `evb_ocr_policy::layer::Layer::text`.
 * @param {IOcrLayer | null | undefined} layer
 */
export function ocrLayerText(layer) {
    if (!layer || !Array.isArray(layer.blocks)) {
        return '';
    }
    return layer.blocks
        .flatMap((block) =>
            (block.lines ?? []).map((line) =>
                (line.words ?? [])
                    .map((word) => (word.spaceAfter ? `${word.text} ` : word.text))
                    .join('')
                    .trimEnd(),
            ),
        )
        .join('\n');
}

/**
 * Extract flat word rectangles from a checkpoint `Layer` (matching `ocrPageLayerWords`).
 * @param {IOcrLayer | null | undefined} layer
 */
export function ocrLayerWords(layer) {
    if (!layer || !Array.isArray(layer.blocks)) {
        return [];
    }
    return layer.blocks.flatMap((block) =>
        (block.lines ?? []).flatMap((line) =>
            (line.words ?? []).map((word) => ({
                text: word.text,
                bbox: word.bbox,
                x: word.bbox[0],
                y: word.bbox[1],
                width: word.bbox[2] - word.bbox[0],
                height: word.bbox[3] - word.bbox[1],
                direction: word.direction,
            })),
        ),
    );
}

/**
 * Read every `page-{n}.json` checkpoint written by `evb-engine` inside `scratch/<identity>/`.
 * Supports both written jobs (`output = "<identity>/output"`) and no-text jobs (`output = null`).
 *
 * @param {string} scratchDir
 * @param {string | null} [outputRelativePath]
 * @returns {Promise<{ checkpointDirectory: string | null, checkpoints: Map<number, IOcrCheckpoint> }>}
 */
export async function readOcrCheckpoints(scratchDir, outputRelativePath = null) {
    /** @type {string[]} */
    const searchDirs = [];
    if (outputRelativePath) {
        searchDirs.push(dirname(join(scratchDir, outputRelativePath)));
    } else if (existsSync(scratchDir)) {
        const entries = await readdir(scratchDir, { withFileTypes: true });
        for (const entry of entries) {
            if (entry.isDirectory()) {
                searchDirs.push(join(scratchDir, entry.name));
            }
        }
        searchDirs.push(scratchDir);
    }

    /** @type {Map<number, IOcrCheckpoint>} */
    const checkpoints = new Map();
    /** @type {string | null} */
    let checkpointDirectory = null;

    for (const dir of searchDirs) {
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
        checkpointDirectory ??= dir;
        for (const file of pageFiles) {
            const match = /^page-(\d+)\.json$/u.exec(file.name);
            if (!match) {
                continue;
            }
            const pageNumber = Number(match[1]);
            const raw = /** @type {Record<string, unknown>} */ (JSON.parse(await readFile(join(dir, file.name), 'utf8')));
            if (raw.version !== 1 || raw.pageNumber !== pageNumber) {
                throw new Error(`Invalid OCR checkpoint metadata in ${join(dir, file.name)}`);
            }
            if (typeof raw.text !== 'string') {
                throw new Error(`OCR checkpoint ${file.name} is missing string text`);
            }
            const checkpoint = /** @type {IOcrCheckpoint} */ ({
                version: raw.version,
                pageNumber,
                layer: raw.layer ?? null,
                text: raw.text,
                words: Array.isArray(raw.words) ? raw.words : [],
                meanConfidence: typeof raw.meanConfidence === 'number' ? raw.meanConfidence : null,
                diagnostics: Array.isArray(raw.diagnostics) ? raw.diagnostics : [],
            });
            checkpoints.set(pageNumber, checkpoint);
        }
        if (checkpoints.size > 0) {
            break;
        }
    }

    return {
        checkpointDirectory,
        checkpoints,
    };
}

/**
 * Derive production preprocessing coverage state from requested preprocessing mode and page diagnostics.
 * @param {TOcrPreprocessingMode | undefined} preprocessingMode
 * @param {readonly IOcrDiagnostic[]} diagnostics
 * @returns {'off' | 'clean-applied' | 'raw-fallback'}
 */
export function classifyOcrPreprocessingState(preprocessingMode, diagnostics) {
    if (preprocessingMode !== 'clean') {
        return 'off';
    }
    return diagnostics.some((diagnostic) => diagnostic.code.startsWith('OCR_PREPROCESSING')) ? 'raw-fallback' : 'clean-applied';
}

/**
 * Project one page's checkpoint + job report into the measured page result used by quality gates.
 *
 * @param {{
 *   pageNumber: number,
 *   checkpoint: IOcrCheckpoint | undefined,
 *   report: IOcrReport,
 *   preprocessingMode: TOcrPreprocessingMode | undefined,
 * }} params
 */
export function extractPageOcrMeasurement({ pageNumber, checkpoint, report, preprocessingMode }) {
    const pageReportDiagnostics = (report.diagnostics ?? []).filter(
        (diagnostic) => diagnostic.pageNumber === undefined || diagnostic.pageNumber === pageNumber,
    );
    const diagnostics = checkpoint?.diagnostics?.length ? checkpoint.diagnostics : pageReportDiagnostics;
    const layer = checkpoint?.layer ?? null;
    const layerWords = layer
        ? ocrLayerWords(layer)
        : (checkpoint?.words ?? []).map((word) => ({
              text: word.text,
              bbox: word.bbox,
              x: word.bbox[0],
              y: word.bbox[1],
              width: word.bbox[2] - word.bbox[0],
              height: word.bbox[3] - word.bbox[1],
              direction: undefined,
          }));
    const checkpointWords = checkpoint?.words ?? [];
    const text = checkpoint ? checkpoint.text : '';
    const meanConfidence =
        checkpoint?.meanConfidence ??
        (checkpointWords.length > 0 ? checkpointWords.reduce((sum, word) => sum + word.confidence, 0) / checkpointWords.length : null);
    return {
        pageNumber,
        layer,
        text,
        words: layerWords,
        checkpointWords,
        wordCount: layerWords.length,
        meanConfidence,
        diagnostics,
        preprocessing: classifyOcrPreprocessingState(preprocessingMode, diagnostics),
        imageWidth: layer?.rasterWidthPx ?? null,
        imageHeight: layer?.rasterHeightPx ?? null,
    };
}

/**
 * Compute viewport transform matching `electron/features/search/pdfTextExtraction.ts`.
 * @param {readonly [number, number, number, number]} view
 * @param {0 | 90 | 180 | 270} rotation
 * @param {number} userUnit
 * @param {number} scale
 */
function computeRustPdfPageViewport(view, rotation, userUnit, scale) {
    /** @param {number} value */
    const normalizeZero = (value) => (value === 0 ? 0 : value);
    const [x0, y0, x1, y1] = view;
    const totalScale = scale * userUnit;
    const pageWidth = x1 - x0;
    const pageHeight = y1 - y0;
    const swapsAxes = rotation === 90 || rotation === 270;
    const width = normalizeZero((swapsAxes ? pageHeight : pageWidth) * totalScale);
    const height = normalizeZero((swapsAxes ? pageWidth : pageHeight) * totalScale);
    /** @type {readonly [number, number, number, number]} */
    const linear =
        rotation === 90
            ? [0, totalScale, totalScale, 0]
            : rotation === 180
              ? [-totalScale, 0, 0, totalScale]
              : rotation === 270
                ? [0, -totalScale, -totalScale, 0]
                : [totalScale, 0, 0, -totalScale];
    const [a, b, c, d] = linear;
    const corner0X = a * x0 + c * y0;
    const corner0Y = b * x0 + d * y0;
    const corner1X = a * x1 + c * y1;
    const corner1Y = b * x1 + d * y1;
    const e = normalizeZero(-Math.min(corner0X, corner1X));
    const f = normalizeZero(-Math.min(corner0Y, corner1Y));
    return {
        width,
        height,
        transform: [normalizeZero(a), normalizeZero(b), normalizeZero(c), normalizeZero(d), e, f],
    };
}

/** @type {Promise<{ readPdfPageText: (...args: any[]) => Promise<any>, UnsupportedPdfPageTextError: new (pageNumber: number) => Error }> | null} */
let cachedPdfPageTextModule = null;

function loadPdfPageTextModule() {
    cachedPdfPageTextModule ??= tsImport('../packages/pdf-core/pdfPageText.ts', import.meta.url);
    return cachedPdfPageTextModule;
}

/**
 * Extract independent viewer text from a PDF using `evb-engine` `search` (`op: 'text'`)
 * projected through `packages/pdf-core/pdfPageText.ts`. The OCR probe preserves
 * line-ending hyphens that visible search intentionally joins across lines.
 *
 * @param {{
 *   pdfPath: string,
 *   scratchDir: string,
 *   server?: ReturnType<typeof createEvbEngineServer>,
 *   binaryPath?: string,
 *   pageNumbers?: readonly number[],
 *   purpose?: 'visible-search' | 'ocr-probe',
 * }} params
 * @returns {Promise<string[]>}
 */
export async function extractViewerPageTexts({ pdfPath, scratchDir, server, binaryPath, pageNumbers, purpose = 'visible-search' }) {
    if (!server && !binaryPath) {
        throw new Error('extractViewerPageTexts requires either an evb-engine server or binaryPath');
    }
    const { readPdfPageText, UnsupportedPdfPageTextError } = await loadPdfPageTextModule();
    await mkdir(scratchDir, { recursive: true });
    /** @param {Record<string, unknown>} request */
    const execute = async (request) => {
        if (server) {
            return server.execute(request);
        }
        return (await runEvbEngineJob(/** @type {string} */ (binaryPath), request)).result;
    };

    /** @type {string[]} */
    const extracted = [];
    let requested = pageNumbers ? [...pageNumbers] : null;
    if (!requested) {
        const countResult = await execute({
            inputs: [pdfPath],
            scratch: scratchDir,
            job: { kind: 'pdf-structure', options: { kind: 'page-count' } },
        });
        if (countResult.kind !== 'pdf-structure' || typeof countResult.report.pageCount !== 'number') {
            throw new Error(`Unable to determine page count for viewer text extraction: ${pdfPath}`);
        }
        requested = Array.from({ length: countResult.report.pageCount }, (_, index) => index + 1);
    }

    for (let offset = 0; offset < requested.length; offset += 256) {
        const batch = requested.slice(offset, offset + 256);
        const result = await execute({
            inputs: [pdfPath],
            scratch: scratchDir,
            job: {
                kind: 'search',
                options: {
                    op: 'text',
                    purpose,
                    pages: batch,
                },
            },
        });
        if (result.kind !== 'search' || result.report.op !== 'text' || !result.output) {
            throw new Error(`evb-engine search text extraction failed for ${basename(pdfPath)}`);
        }
        const outputPath = join(scratchDir, result.output);
        const handle = await open(outputPath, 'r');
        try {
            for await (const line of handle.readLines()) {
                if (!line.trim()) {
                    continue;
                }
                const [geometry, text, structure] = JSON.parse(line);
                const pageAdapter = {
                    ...geometry,
                    /** @param {{ scale: number }} options */
                    getViewport: ({ scale }) => computeRustPdfPageViewport(geometry.view, geometry.rotation, geometry.userUnit, scale),
                    async getTextContent() {
                        if (text.error) {
                            throw new Error(text.error);
                        }
                        if (!text.content) {
                            throw new UnsupportedPdfPageTextError(geometry.pageNumber);
                        }
                        return text.content;
                    },
                    async getStructTree() {
                        return structure?.tree ?? null;
                    },
                };
                const pageResult = await readPdfPageText(pageAdapter, { purpose });
                if (pageResult.status === 'available') {
                    extracted.push(pageResult.text);
                } else if (pageResult.reason === 'extraction-failed') {
                    throw new Error(pageResult.message);
                } else {
                    extracted.push('');
                }
            }
        } finally {
            await handle.close();
        }
    }

    return extracted;
}

/**
 * Compute byte length and SHA-256 digest of a file for proof receipts.
 * @param {string} filePath
 */
export async function hashFileWithSize(filePath) {
    const [info, bytes] = await Promise.all([stat(filePath), readFile(filePath)]);
    return {
        bytes: info.size,
        sha256: createHash('sha256').update(bytes).digest('hex'),
    };
}
