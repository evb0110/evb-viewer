import { createHash, randomUUID } from 'node:crypto';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { mkdir, readdir, readFile, rename, rm, stat, utimes, writeFile } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { uniqBy } from 'es-toolkit/array';
import * as v from 'valibot';
import { BROWSER_OCR_ENGINE_REVISION } from '@contracts/browserOcrEngine';
import { BROWSER_QPDF_ENGINE_WASM_SHA256 } from '@contracts/browserQpdfEngine';
import type { IDocumentRevisionInfo } from '@contracts/documentRevision';
import {
    OCR_DIAGNOSTIC_SCHEMA,
    type IOcrSearchablePdfOptions,
    type TOcrDiagnosticCode,
    type TOcrSearchablePdfPages,
} from '@contracts/electronApiOcr';
import {
    EARLY_PRINT_MODEL_CODES,
    OCR_LANGUAGE_MODEL_SHA256,
    type TOcrLanguageCode,
    withOcrModelSublanguages,
} from '@contracts/ocrLanguages';
import {
    decodeOcrStructuredPageLayer,
    encodeOcrStructuredPageLayer,
    OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES,
} from '@contracts/ocrStructuredPageLayer';
import {
    PDF_RASTER_PROTOCOL_VERSION,
    type TPdfRasterAnnotationMode,
    type TPdfRasterChannels,
    type TPdfRasterIntent,
} from '@contracts/pdfRasterJob';
import { resolvePdfTileWasmPath } from '@node-runtime/pdfPageOpsHost';
import { readExpectedDesktopWasmSha256, type TDesktopWasmRole } from '@node-runtime/verifiedWasmLoader';
import { EARLY_PRINT_RECIPE_REVISION } from '@ocr-core/earlyPrintReading';
import {
    canReadEarlyPrintForSelection,
    MULTILINGUAL_FUSION_RECIPE_REVISION,
    planMultilingualScriptPasses,
} from '@ocr-core/multilingualFusion';
import { EARLY_PRINT_REREAD_LANGUAGES, isSingleFraLanguage, type IOcrRecognizedPage } from '@ocr-core/recognizeOcrPages';
import { createTesseractPassPlan, resolveTesseractRecipe } from '@ocr-core/tesseractRecipe';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/public';
import { OCR_RASTER_PAINT_OPTIONS, OCR_RASTER_POLICY_VERSION } from '@electron/features/ocr/pipeline/popplerStage';
import {
    getScanCleanupEngineIdentitySync,
    type IScanCleanupEngineIdentity,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import { getNativeToolBuildIdentity } from '@electron/native-tools/runNativeToolCommand';

/** Version 6: the page's structured layer replaced Tesseract's page PDF and its word fitting. */
const CHECKPOINT_VERSION = 6;
const OCR_JOB_TTL_MS = 7 * 24 * 60 * 60 * 1000;

const OCR_RASTER_BACKEND_SCHEMA = v.literal('rust-scan-with-rust-host-fallback');
const OCR_RASTER_HOST_BUNDLE_FILES = ['entry.js', 'rangePdf.worker.js', 'sink.worker.js', 'preload.cjs'] as const;

interface IOcrFileDigestCacheEntry {
    fingerprint: string;
    digest: string;
}

const ocrFileDigestCache = new Map<string, IOcrFileDigestCacheEntry>();
const ocrSingleFileSha256Cache = new Map<string, IOcrFileDigestCacheEntry>();

function hashFilesDeterministicallySync(filePaths: readonly string[]): string | null {
    const fingerprints: string[] = [];
    for (const filePath of filePaths) {
        try {
            const st = statSync(filePath, { bigint: true });
            if (!st.isFile()) {
                return null;
            }
            fingerprints.push(`${filePath}:${st.size}:${st.mtimeNs}:${st.ctimeNs}`);
        } catch {
            return null;
        }
    }
    const cacheKey = filePaths.join('\u0000');
    const fingerprint = fingerprints.join('|');
    const cached = ocrFileDigestCache.get(cacheKey);
    if (cached?.fingerprint === fingerprint) {
        return cached.digest;
    }
    const hash = createHash('sha256');
    for (const filePath of filePaths) {
        const bytes = readFileSync(filePath);
        hash.update(String(bytes.byteLength));
        hash.update('\0');
        hash.update(bytes);
        hash.update('\0');
    }
    const digest = hash.digest('hex');
    ocrFileDigestCache.set(cacheKey, { fingerprint, digest });
    return digest;
}

function hashSingleFileSyncCached(filePath: string): string | null {
    try {
        const st = statSync(filePath, { bigint: true });
        if (!st.isFile()) {
            return null;
        }
        const fingerprint = `${filePath}:${st.size}:${st.mtimeNs}:${st.ctimeNs}`;
        const cached = ocrSingleFileSha256Cache.get(filePath);
        if (cached?.fingerprint === fingerprint) {
            return cached.digest;
        }
        const digest = createHash('sha256').update(readFileSync(filePath)).digest('hex');
        ocrSingleFileSha256Cache.set(filePath, { fingerprint, digest });
        return digest;
    } catch {
        return null;
    }
}

function resolveDefaultOcrRasterHostBundleDir(
    moduleDir: string = dirname(fileURLToPath(import.meta.url)),
    cwd: string = process.cwd(),
): string | null {
    const candidates = [
        join(moduleDir, 'pdf-raster'),
        join(moduleDir, '..', 'pdf-raster'),
        join(moduleDir, '..', '..', 'pdf-raster'),
        join(moduleDir, '..', '..', 'dist-electron', 'pdf-raster'),
        join(moduleDir, '..', '..', '..', '..', 'dist-electron', 'pdf-raster'),
        join(cwd, 'dist-electron', 'pdf-raster'),
    ];
    for (const candidate of candidates) {
        if (OCR_RASTER_HOST_BUNDLE_FILES.every((name) => existsSync(join(candidate, name)))) {
            return candidate;
        }
    }
    return null;
}

function resolveDesktopWasmArtifactSha256Sync(input: {
    role: Extract<TDesktopWasmRole, 'page-ops' | 'pdf-tile'>;
    stagedArtifactId: 'pdf-page-ops' | 'pdf-tile';
    resolvedPath: string | null | undefined;
    defaultPath: string | null;
}): string | null {
    const { role, stagedArtifactId, resolvedPath, defaultPath } = input;
    if (resolvedPath === null || resolvedPath === undefined || !existsSync(resolvedPath)) {
        return null;
    }
    const isDefaultArtifact = defaultPath !== null && resolve(resolvedPath) === resolve(defaultPath);
    if (isDefaultArtifact) {
        try {
            return readExpectedDesktopWasmSha256(role, { stagedArtifactId });
        } catch {
            // Unstaged test or checkout without .tmp/wasm-build-ids.json: fall back to hashing the resolved file.
        }
    }
    return hashSingleFileSyncCached(resolvedPath);
}

const checkpointSchema = v.object({
    version: v.literal(CHECKPOINT_VERSION),
    /** The SHA-256 of the page's serialized layer, the file the writer reads. */
    layerSha256: v.pipe(v.string(), v.regex(/^[\da-f]{64}$/u)),
    /** Which raster backend actually produced the pixels for this checkpointed page. */
    rasterBackend: v.optional(OCR_RASTER_BACKEND_SCHEMA),
    page: v.object({
        pageNumber: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
        diagnostics: v.array(OCR_DIAGNOSTIC_SCHEMA),
    }),
});

/**
 * Diagnostics of a page read from a fallback (raw render instead of the
 * cleaned page, first reading instead of the early-print one). Such a
 * checkpoint serves the run that wrote it; a later run reads the page again.
 */
const DEGRADED_DIAGNOSTIC_CODES = new Set<TOcrDiagnosticCode>([
    'OCR_PREPROCESSING_UNAVAILABLE',
    'OCR_PREPROCESSING_FAILED',
    'OCR_PREPROCESSING_GEOMETRY_CHANGED',
    'OCR_EARLY_PRINT_UNAVAILABLE',
]);

function selectionLanguageSets(selection: TOcrSearchablePdfPages): (readonly string[])[] {
    const sets = Array.isArray(selection)
        ? selection.map((page) => page.languages)
        : selection.kind === 'pages'
          ? selection.pages.map((page) => page.languages)
          : [selection.languages];
    return uniqBy(sets, (languages) => languages.join('+'));
}

/**
 * Derives one early-print pass's recipe identity from `createTesseractPassPlan`
 * so `lstm_choice_mode=2`, `hocrCharBoxes`, and `initKey` stay automatically in
 * sync with the engine. Per-page `dpi` and `outputBase` are excluded here since
 * `options` already captures `renderDpi`.
 */
function describeEarlyPrintPassPlan(
    role: 'base' | 'longS' | 'ligatures',
    languages: readonly string[],
    options: IOcrSearchablePdfOptions,
    characters: boolean,
) {
    const plan = createTesseractPassPlan({
        outputBase: `/work/${role}`,
        languages,
        dpi: 300,
        options,
        characters,
    });
    return {
        role,
        languages: plan.languages,
        models: plan.models,
        initVariables: plan.initVariables,
        initKey: plan.initKey,
        hocrCharBoxes: plan.runtime.hocrCharBoxes,
        ...(plan.runtime.psm === undefined ? {} : { psm: plan.runtime.psm }),
        ...(plan.runtime.thresholdingMethod === undefined ? {} : { thresholdingMethod: plan.runtime.thresholdingMethod }),
    };
}

/**
 * What the engine runs for each language set of the selection: each planned
 * script pass's recipe in Primary-first order, early-print rereads when the
 * selection is all-Latin, the fusion algorithm revision for multi-script
 * selections, and every model file those passes mount, sub-languages included,
 * with its pinned digest.
 */
export function describeOcrRecipePlan(selection: TOcrSearchablePdfPages, options: IOcrSearchablePdfOptions) {
    return selectionLanguageSets(selection).map((languages) => {
        const scriptPlan = planMultilingualScriptPasses(languages as readonly TOcrLanguageCode[]);
        const earlyPrint = canReadEarlyPrintForSelection(languages as readonly TOcrLanguageCode[]);
        const reuseBaseAsLigatures = earlyPrint && isSingleFraLanguage(scriptPlan.passes[0]!.languages);
        const passes = [
            ...scriptPlan.passes.map((pass) => pass.languages),
            ...(earlyPrint
                ? [EARLY_PRINT_REREAD_LANGUAGES.longS, ...(reuseBaseAsLigatures ? [] : [EARLY_PRINT_REREAD_LANGUAGES.ligatures])]
                : []),
        ];
        const models = [
            ...withOcrModelSublanguages([
                ...scriptPlan.passes.flatMap((pass) => pass.models),
                ...(earlyPrint ? EARLY_PRINT_MODEL_CODES : []),
            ]),
        ].sort();
        return {
            passes: passes.map((passLanguages) => resolveTesseractRecipe(passLanguages, options)),
            models: models.map((model) => [model, OCR_LANGUAGE_MODEL_SHA256[model]]),
            ...(scriptPlan.passes.length > 1
                ? {
                      multilingualFusion: {
                          revision: MULTILINGUAL_FUSION_RECIPE_REVISION,
                          primaryLanguage: scriptPlan.primaryLanguage,
                          primaryDirection: scriptPlan.primaryDirection,
                          scripts: scriptPlan.passes.map((pass) => pass.script),
                      },
                  }
                : {}),
            ...(earlyPrint
                ? {
                      earlyPrint: {
                          revision: EARLY_PRINT_RECIPE_REVISION,
                          passes: [
                              describeEarlyPrintPassPlan('base', scriptPlan.passes[0]!.languages, options, true),
                              describeEarlyPrintPassPlan('longS', EARLY_PRINT_REREAD_LANGUAGES.longS, options, true),
                              reuseBaseAsLigatures
                                  ? { role: 'ligatures' as const, reusedFromBase: true as const }
                                  : describeEarlyPrintPassPlan('ligatures', EARLY_PRINT_REREAD_LANGUAGES.ligatures, options, false),
                          ],
                      },
                  }
                : {}),
        };
    });
}

export type TOcrRasterBackend = 'rust-scan-with-rust-host-fallback';

export interface IOcrRasterRecipeIdentity {
    backend: TOcrRasterBackend;
    policyVersion: number;
    rasterProtocolVersion: number;
    paintOptions: {
        intent: TPdfRasterIntent;
        annotations: TPdfRasterAnnotationMode;
        channels: TPdfRasterChannels;
    };
    pageOpsWasmSha256: string | null;
    tileWasmSha256: string | null;
    rasterHostBundleDigest: string | null;
}

/**
 * Resolves the Rust WASM (`evb-pdf-page-ops.wasm` + `evb-pdf-tile.wasm`)
 * content digests, isolated renderer bundle digest (`entry.js`,
 * `rangePdf.worker.js`, `sink.worker.js`, `preload.cjs`, optional
 * `index.html`), protocol version, paint options, and raster policy version
 * included in OCR checkpoint recipes so checkpoints from different renderer
 * bundles, WASM engines, or paint modes are never silently reused.
 */
export function resolveOcrRasterRecipeIdentity(options?: {
    pageOpsWasmPath?: string | null | undefined;
    tileWasmPath?: string | null | undefined;
    rasterAssetsDir?: string | undefined;
}): IOcrRasterRecipeIdentity {
    const defaultPageOpsPath = resolveNativePageOpsPath();
    const pageOpsPath = options?.pageOpsWasmPath === undefined ? defaultPageOpsPath : options.pageOpsWasmPath;
    const pageOpsWasmSha256 = resolveDesktopWasmArtifactSha256Sync({
        role: 'page-ops',
        stagedArtifactId: 'pdf-page-ops',
        resolvedPath: pageOpsPath,
        defaultPath: defaultPageOpsPath,
    });

    const defaultTilePath = resolvePdfTileWasmPath({
        ...(defaultPageOpsPath === null ? {} : { pageOpsWasmPath: defaultPageOpsPath }),
    });
    const tilePath =
        options?.tileWasmPath !== undefined
            ? options.tileWasmPath
            : pageOpsPath !== null && pageOpsPath !== undefined
              ? resolvePdfTileWasmPath({ pageOpsWasmPath: pageOpsPath })
              : defaultTilePath;
    const tileWasmSha256 = resolveDesktopWasmArtifactSha256Sync({
        role: 'pdf-tile',
        stagedArtifactId: 'pdf-tile',
        resolvedPath: tilePath,
        defaultPath: defaultTilePath,
    });

    const rasterDir = options?.rasterAssetsDir ?? resolveDefaultOcrRasterHostBundleDir();
    let rasterHostBundleDigest: string | null = null;
    if (rasterDir !== null) {
        const rasterFiles = OCR_RASTER_HOST_BUNDLE_FILES.map((name) => join(rasterDir, name));
        const indexHtmlPath = join(rasterDir, 'index.html');
        if (existsSync(indexHtmlPath)) {
            rasterFiles.push(indexHtmlPath);
        }
        rasterHostBundleDigest = hashFilesDeterministicallySync(rasterFiles);
    }

    return {
        backend: 'rust-scan-with-rust-host-fallback',
        policyVersion: OCR_RASTER_POLICY_VERSION,
        rasterProtocolVersion: PDF_RASTER_PROTOCOL_VERSION,
        paintOptions: {
            intent: OCR_RASTER_PAINT_OPTIONS.intent,
            annotations: OCR_RASTER_PAINT_OPTIONS.annotations,
            channels: OCR_RASTER_PAINT_OPTIONS.channels,
        },
        pageOpsWasmSha256,
        tileWasmSha256,
        rasterHostBundleDigest,
    };
}

/**
 * One checkpoint directory per job identity: the same document revision,
 * pages, options, engine, tools, raster policy/assets, and the models each
 * page's passes mount. A changed recipe or model digest starts over.
 */
export function createOcrCheckpointFingerprint(job: {
    sourcePdfPath: string;
    documentRevision: Pick<IDocumentRevisionInfo, 'token'>;
    pages: TOcrSearchablePdfPages;
    options: IOcrSearchablePdfOptions;
    raster?: IOcrRasterRecipeIdentity;
    scanCleanup?: IScanCleanupEngineIdentity | null;
}) {
    return createHash('sha256')
        .update(
            JSON.stringify({
                sourcePdfPath: job.sourcePdfPath,
                documentRevision: job.documentRevision.token,
                pages: job.pages,
                options: job.options,
                recipe: {
                    version: 14,
                    engine: BROWSER_OCR_ENGINE_REVISION,
                    scanCleanup: job.scanCleanup !== undefined ? job.scanCleanup : getScanCleanupEngineIdentitySync(),
                    pageOps: getNativeToolBuildIdentity('evb-pdf-page-ops'),
                    qpdf: BROWSER_QPDF_ENGINE_WASM_SHA256,
                    raster: job.raster ?? resolveOcrRasterRecipeIdentity(),
                    plan: describeOcrRecipePlan(job.pages, job.options),
                },
            }),
        )
        .digest('hex');
}

/** Names of checkpoint directories a job of this process is using. */
const activeCheckpointDirNames = new Set<string>();
let checkpointClaims: Promise<unknown> = Promise.resolve();

/** Removes checkpoint directories nobody used within a week, except those a running job holds. */
async function cleanupStaleOcrJobDirectories(rootDir: string, now: number) {
    const entries = await readdir(rootDir, { withFileTypes: true }).catch(() => []);
    await Promise.all(
        entries
            .filter((entry) => entry.isDirectory() && !activeCheckpointDirNames.has(entry.name))
            .map(async (entry) => {
                const path = join(rootDir, entry.name);
                const info = await stat(path).catch(() => null);
                if (info && now - info.mtimeMs > OCR_JOB_TTL_MS) {
                    await rm(path, {
                        recursive: true,
                        force: true,
                    });
                }
            }),
    );
}

/**
 * Claims the job's checkpoint directory under `rootDir`: the fingerprint's
 * own, or a fresh `-concurrent-` one while a twin job holds it. Claims and the
 * stale sweep run one at a time, and the sweep runs before the directory is
 * created or touched, so it never removes a directory a job holds or is about
 * to resume; the claimed directory is then marked used now. `release` ends
 * the claim.
 */
export function claimOcrCheckpointDir(rootDir: string, fingerprint: string) {
    const claim = checkpointClaims.then(async () => {
        const name = activeCheckpointDirNames.has(fingerprint) ? `${fingerprint}-concurrent-${randomUUID()}` : fingerprint;
        activeCheckpointDirNames.add(name);
        try {
            const now = new Date();
            await cleanupStaleOcrJobDirectories(rootDir, now.getTime());
            const dir = join(rootDir, name);
            await mkdir(dir, { recursive: true });
            await utimes(dir, now, now);
            return {
                dir,
                release: () => {
                    activeCheckpointDirNames.delete(name);
                },
            };
        } catch (error) {
            activeCheckpointDirNames.delete(name);
            throw error;
        }
    });
    checkpointClaims = claim.catch(() => undefined);
    return claim;
}

function checkpointPaths(checkpointDir: string, pageNumber: number) {
    return {
        json: join(checkpointDir, `page-${pageNumber}.json`),
        layer: join(checkpointDir, `page-${pageNumber}.layer.json`),
    };
}

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

/**
 * Persists a recognized page so an interrupted job resumes after it: the
 * page's serialized layer first, then the record naming its digest, each
 * renamed into place.
 */
export async function persistOcrPageCheckpoint(
    checkpointDir: string,
    page: IOcrRecognizedPage,
    options?: { rasterBackend?: TOcrRasterBackend },
) {
    const paths = checkpointPaths(checkpointDir, page.pageNumber);
    const suffix = `.${process.pid}.${randomUUID()}.tmp`;
    const layer = encodeOcrStructuredPageLayer(page.layer);
    try {
        await writeFile(`${paths.layer}${suffix}`, layer);
        await writeFile(
            `${paths.json}${suffix}`,
            JSON.stringify({
                version: CHECKPOINT_VERSION,
                layerSha256: sha256(layer),
                ...(options?.rasterBackend === undefined ? {} : { rasterBackend: options.rasterBackend }),
                page: { pageNumber: page.pageNumber, diagnostics: page.diagnostics },
            }),
        );
        await rename(`${paths.layer}${suffix}`, paths.layer);
        await rename(`${paths.json}${suffix}`, paths.json);
    } finally {
        await Promise.all([rm(`${paths.layer}${suffix}`, { force: true }), rm(`${paths.json}${suffix}`, { force: true })]).catch(
            () => undefined,
        );
    }
}

/**
 * A page's checkpoint when its record parses and its layer is the one the
 * record's digest names and a layer the writer takes; otherwise none.
 */
async function readCheckpoint(checkpointDir: string, pageNumber: number) {
    const paths = checkpointPaths(checkpointDir, pageNumber);
    try {
        const parsed = v.safeParse(checkpointSchema, JSON.parse(await readFile(paths.json, 'utf8')), { abortEarly: true });
        if (!parsed.success || parsed.output.page.pageNumber !== pageNumber) {
            return null;
        }
        const info = await stat(paths.layer);
        if (info.size === 0 || info.size > OCR_STRUCTURED_PAGE_LAYER_MAX_BYTES) {
            return null;
        }
        const bytes = await readFile(paths.layer);
        const layer = sha256(bytes) === parsed.output.layerSha256 ? decodeOcrStructuredPageLayer(bytes) : null;
        if (!layer) {
            return null;
        }
        return {
            layerPath: paths.layer,
            rasterBackend: parsed.output.rasterBackend,
            page: { ...parsed.output.page, layer } satisfies IOcrRecognizedPage,
        };
    } catch {
        return null;
    }
}

/** The pages with a checkpoint record in the directory, intact or not, read from its listing alone. */
export async function listOcrPageCheckpointPages(checkpointDir: string) {
    const pages = new Set<number>();
    for (const name of await readdir(checkpointDir).catch(() => [])) {
        const match = /^page-(\d+)\.json$/u.exec(name);
        if (match) {
            pages.add(Number(match[1]));
        }
    }
    return pages;
}

/**
 * The page an earlier run recognized, when its record and layer are intact,
 * it was not read from a fallback, and (when specified) it was rendered by
 * `expectedRasterBackend`; otherwise none, and the page is read again.
 */
export async function restoreOcrPageCheckpoint(
    checkpointDir: string,
    pageNumber: number,
    expectedRasterBackend?: TOcrRasterBackend,
): Promise<IOcrRecognizedPage | null> {
    const checkpoint = await readCheckpoint(checkpointDir, pageNumber);
    if (!checkpoint) {
        const paths = checkpointPaths(checkpointDir, pageNumber);
        await Promise.all([rm(paths.json, { force: true }), rm(paths.layer, { force: true })]).catch(() => undefined);
        return null;
    }
    if (checkpoint.page.diagnostics.some((diagnostic) => DEGRADED_DIAGNOSTIC_CODES.has(diagnostic.code))) {
        return null;
    }
    if (expectedRasterBackend !== undefined && checkpoint.rasterBackend !== expectedRasterBackend) {
        return null;
    }
    return checkpoint.page;
}

/**
 * The checkpoints of the pages this run accepted, in page order, one record
 * at a time, for the text-layer writer, which reads each page's layer file.
 * A checkpoint of another run in the same directory is never written; an
 * accepted page whose record or layer no longer matches its digest fails the
 * write rather than leaving the page out.
 */
export async function* iterateOcrPageCheckpoints(acceptedPages: ReadonlySet<number>, checkpointDir: string, signal: AbortSignal) {
    for (const pageNumber of [...acceptedPages].sort((left, right) => left - right)) {
        signal.throwIfAborted();
        const checkpoint = await readCheckpoint(checkpointDir, pageNumber);
        if (!checkpoint) {
            throw new Error(`The recognized text of page ${pageNumber} is missing or damaged; run OCR again`);
        }
        yield { pageNumber, layerPath: checkpoint.layerPath };
    }
}
