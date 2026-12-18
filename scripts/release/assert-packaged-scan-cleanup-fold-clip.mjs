import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateSync } from 'node:zlib';
import { getCliErrorMessage } from '../lib/cli-error.mjs';

// A packaged evb-engine binary that is merely stale reports the same CLI
// version as a fresh one: the crate version is not bumped per geometry change.
// This smoke synthesizes a multi-page PDF with Node builtins (one 400x120
// spread at 100 DPI plus a dominant 320x400 cohort at 100 DPI so the engine's
// matched canvas equals 230.4x288 pt / 320x400 px), runs the packaged
// evb-engine `scan-detect` and `scan-convert` jobs, and asserts the exact
// fold-clip terms in both leaves' renderGeometry diagnostics.
//
// Marker (D10): `foldClipRightPx` on the left leaf and `foldClipLeftPx` on the
// right leaf must both equal 37 px on the 320x400 / 230.4x288 pt canvas.
const SPREAD_WIDTH_PX = 400;
const SPREAD_HEIGHT_PX = 120;
const SPREAD_WIDTH_PT = 288;
const SPREAD_HEIGHT_PT = 86.4;
const COHORT_WIDTH_PX = 320;
const COHORT_HEIGHT_PX = 400;
const COHORT_WIDTH_PT = 230.4;
const COHORT_HEIGHT_PT = 288;
const COHORT_PAGE_COUNT = 6;
const MARGIN_LEFT_MM = 20;
const MARGIN_RIGHT_MM = 20;
const MARGIN_TOP_MM = 5;
const MARGIN_BOTTOM_MM = 5;
const PAPER_LEVEL = 240;
const INK_LEVEL = 20;
const EXPECTED_FOLD_CLIP_PX = 37;
const ENGINE_TIMEOUT_MS = 120_000;

/**
 * @typedef {{imageKey: string; widthPx: number; heightPx: number; widthPt: number; heightPt: number; pixels: Buffer}} ISyntheticPdfPage
 */

/** @returns {ISyntheticPdfPage} */
function createSyntheticSpreadPage() {
    const pixels = Buffer.alloc(SPREAD_WIDTH_PX * SPREAD_HEIGHT_PX * 3, PAPER_LEVEL);
    /** @param {number} startX @param {number} endX */
    function inkLeaf(startX, endX) {
        for (let line = 0; line < 4; line += 1) {
            const topY = 12 + line * 24;
            for (let y = topY; y < topY + 8; y += 1) {
                for (let x = startX; x < endX; x += 1) {
                    if ((x + line * 3) % 9 >= 6) {
                        continue;
                    }
                    const offset = (y * SPREAD_WIDTH_PX + x) * 3;
                    pixels[offset] = INK_LEVEL;
                    pixels[offset + 1] = INK_LEVEL;
                    pixels[offset + 2] = INK_LEVEL;
                }
            }
        }
    }
    inkLeaf(20, 156);
    inkLeaf(244, 380);
    return {
        imageKey: 'spread',
        widthPx: SPREAD_WIDTH_PX,
        heightPx: SPREAD_HEIGHT_PX,
        widthPt: SPREAD_WIDTH_PT,
        heightPt: SPREAD_HEIGHT_PT,
        pixels,
    };
}

/** @returns {ISyntheticPdfPage} */
function createSyntheticCohortPage() {
    const pixels = Buffer.alloc(COHORT_WIDTH_PX * COHORT_HEIGHT_PX * 3, PAPER_LEVEL);
    for (let y = 100; y < 300; y += 1) {
        for (let x = 100; x < 220; x += 1) {
            const offset = (y * COHORT_WIDTH_PX + x) * 3;
            pixels[offset] = INK_LEVEL;
            pixels[offset + 1] = INK_LEVEL;
            pixels[offset + 2] = INK_LEVEL;
        }
    }
    return {
        imageKey: 'cohort',
        widthPx: COHORT_WIDTH_PX,
        heightPx: COHORT_HEIGHT_PX,
        widthPt: COHORT_WIDTH_PT,
        heightPt: COHORT_HEIGHT_PT,
        pixels,
    };
}

/** @param {ISyntheticPdfPage[]} pages @returns {Buffer} */
function encodeSyntheticPdf(pages) {
    /** @type {Array<Buffer | null>} */
    const objects = [null, null];
    /** @type {string[]} */
    const pageRefs = [];
    /** @type {Map<string, number>} */
    const imageIds = new Map();
    let nextObjectId = 3;

    for (const page of pages) {
        let imageId = imageIds.get(page.imageKey);
        if (imageId === undefined) {
            imageId = nextObjectId;
            nextObjectId += 1;
            imageIds.set(page.imageKey, imageId);
            const compressed = deflateSync(page.pixels);
            objects.push(
                Buffer.concat([
                    Buffer.from(
                        `${imageId} 0 obj\n<< /Type /XObject /Subtype /Image /Width ${page.widthPx} /Height ${page.heightPx} ` +
                            `/ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length ${compressed.length} >>\nstream\n`,
                    ),
                    compressed,
                    Buffer.from('\nendstream\nendobj\n'),
                ]),
            );
        }

        const pageId = nextObjectId;
        const contentId = nextObjectId + 1;
        nextObjectId += 2;
        pageRefs.push(`${pageId} 0 R`);

        const contentStream = Buffer.from(`q\n${page.widthPt} 0 0 ${page.heightPt} 0 0 cm\n/Im0 Do\nQ\n`);
        objects.push(
            Buffer.from(
                `${pageId} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${page.widthPt} ${page.heightPt}] ` +
                    `/Resources << /XObject << /Im0 ${imageId} 0 R >> >> /Contents ${contentId} 0 R >>\nendobj\n`,
            ),
            Buffer.concat([
                Buffer.from(`${contentId} 0 obj\n<< /Length ${contentStream.length} >>\nstream\n`),
                contentStream,
                Buffer.from('\nendstream\nendobj\n'),
            ]),
        );
    }

    objects[0] = Buffer.from('1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n');
    objects[1] = Buffer.from(`2 0 obj\n<< /Type /Pages /Kids [${pageRefs.join(' ')}] /Count ${pages.length} >>\nendobj\n`);

    const header = Buffer.from('%PDF-1.4\n%\xFF\xFF\xFF\xFF\n');
    /** @type {Buffer[]} */
    const chunks = [header];
    /** @type {number[]} */
    const offsets = [];
    let offset = header.length;
    for (const objectBuffer of objects) {
        if (!objectBuffer) {
            throw new Error('Synthetic PDF object table is incomplete');
        }
        offsets.push(offset);
        chunks.push(objectBuffer);
        offset += objectBuffer.length;
    }

    const xrefOffset = offset;
    let xref = `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
    for (const objectOffset of offsets) {
        xref += `${String(objectOffset).padStart(10, '0')} 00000 n \n`;
    }
    xref += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`;
    chunks.push(Buffer.from(xref));
    return Buffer.concat(chunks);
}

/** @param {string} pdfPath */
export function writeSyntheticSpreadCohortPdf(pdfPath) {
    const spread = createSyntheticSpreadPage();
    const cohort = createSyntheticCohortPage();
    const pages = [spread];
    for (let index = 0; index < COHORT_PAGE_COUNT; index += 1) {
        pages.push(cohort);
    }
    writeFileSync(pdfPath, encodeSyntheticPdf(pages));
}

// Every layout decision is dictated rather than detected: the spread split,
// content boxes, cohort canvas, and margins are fixed, so the smoke measures
// fold-clipping and geometry serialization rather than spread heuristics.
// Six single 320x400 px (@100 DPI, 230.4x288 pt) cohort pages hold 6/8 = 75%
// of leaf votes, establishing the 320x400 px matched canvas. Minus 20 mm
// (~79 px) side margins, that leaves a 162 px inner width below each 200 px
// leaf, yielding foldClipRightPx === 37 on the left leaf and
// foldClipLeftPx === 37 on the right leaf.
function buildScanSettings() {
    const fullBox = {
        xNormalized: 0,
        yNormalized: 0,
        widthNormalized: 1,
        heightNormalized: 1,
        rotationDegrees: 0,
    };
    const horizontalMarginsPt = ((MARGIN_LEFT_MM + MARGIN_RIGHT_MM) * 72) / 25.4;
    const verticalMarginsPt = ((MARGIN_TOP_MM + MARGIN_BOTTOM_MM) * 72) / 25.4;
    const cohortBox = {
        xNormalized: 0,
        yNormalized: 0,
        widthNormalized: (COHORT_WIDTH_PT - horizontalMarginsPt) / COHORT_WIDTH_PT,
        heightNormalized: (COHORT_HEIGHT_PT - verticalMarginsPt) / COHORT_HEIGHT_PT,
        rotationDegrees: 0,
    };
    /** @type {Record<string, unknown>} */
    const pageOverrides = {
        1: {
            layoutOverride: 'spread',
            manualSplit: {
                xNormalized: 0.5,
                rotationDegrees: 0,
            },
            manualContentBoxes: {
                left: fullBox,
                right: fullBox,
            },
        },
    };
    for (let pageNumber = 2; pageNumber <= COHORT_PAGE_COUNT + 1; pageNumber += 1) {
        pageOverrides[String(pageNumber)] = {
            layoutOverride: 'single',
            manualContentBoxes: {
                full: cohortBox,
            },
        };
    }
    return {
        layoutMode: 'auto',
        outputMode: 'bw',
        despeckle: true,
        crop: true,
        matchPageSize: true,
        pageAlignment: 'top-center',
        marginsMm: {
            leftMm: MARGIN_LEFT_MM,
            topMm: MARGIN_TOP_MM,
            rightMm: MARGIN_RIGHT_MM,
            bottomMm: MARGIN_BOTTOM_MM,
        },
        pageOverrides,
    };
}

/** @param {unknown} metadata @param {string} field @param {string} label */
export function assertExpectedFoldClip(metadata, field, label) {
    const value = metadata && typeof metadata === 'object' ? /** @type {Record<string, unknown>} */ (metadata)[field] : undefined;
    if (value !== EXPECTED_FOLD_CLIP_PX) {
        throw new Error(
            `${label} emitted unexpected ${field} for the fold-clipped spread ` +
                `(expected ${EXPECTED_FOLD_CLIP_PX}, got ${JSON.stringify(value)}). ` +
                'The packaged evb-engine artifact predates or broke the fold-clip contract; rebuild the packaged artifacts.',
        );
    }
}

/**
 * @param {string} enginePath
 * @param {{inputs: string[]; scratch: string; job: Record<string, unknown>}} request
 * @param {string} label
 */
function runEngineJob(enginePath, request, label) {
    const result = spawnSync(enginePath, ['run'], {
        input: `${JSON.stringify(request)}\n`,
        encoding: 'utf8',
        timeout: ENGINE_TIMEOUT_MS,
        maxBuffer: 16 * 1024 * 1024,
        windowsHide: true,
    });

    if (result.error) {
        throw new Error(`Packaged evb-engine ${label} failed to launch: ${getCliErrorMessage(result.error)}`);
    }
    if (result.signal === 'SIGKILL') {
        const killed = new Error(`Packaged evb-engine ${label} was killed by SIGKILL`);
        /** @type {Error & { exitCode?: number }} */ (killed).exitCode = 137;
        throw killed;
    }
    if (result.status !== 0) {
        const stderr = (result.stderr ?? '').trim();
        const stdout = (result.stdout ?? '').trim();
        throw new Error(
            `Packaged evb-engine ${label} exited with code ${String(result.status)} (signal: ${String(result.signal)}): ` +
                `${stderr || stdout || 'no output'}`,
        );
    }

    const lines = (result.stdout ?? '')
        .split(/\r?\n/u)
        .map((line) => line.trim())
        .filter((line) => line.length > 0);
    /** @type {Record<string, unknown> | null} */
    let finalResult = null;
    for (const line of lines) {
        let parsed;
        try {
            parsed = JSON.parse(line);
        } catch (error) {
            throw new Error(`Packaged evb-engine ${label} emitted non-JSON stdout line "${line}": ${getCliErrorMessage(error)}`, {
                cause: error,
            });
        }
        if (parsed && typeof parsed === 'object') {
            if (parsed.type === 'error') {
                throw new Error(`Packaged evb-engine ${label} returned error (${String(parsed.code)}): ${String(parsed.message)}`);
            }
            if (parsed.type === 'result' && parsed.result && typeof parsed.result === 'object') {
                finalResult = /** @type {Record<string, unknown>} */ (parsed.result);
            }
        }
    }

    if (!finalResult) {
        throw new Error(`Packaged evb-engine ${label} completed without emitting a result event`);
    }
    return finalResult;
}

/** @param {string} enginePath */
export function runPackagedEngineFoldClipSmoke(enginePath) {
    const resolvedEnginePath = resolve(enginePath);
    const workDir = mkdtempSync(join(tmpdir(), 'evb-scan-cleanup-smoke-'));
    try {
        const inputPdfPath = join(workDir, 'spread-cohort.pdf');
        const detectScratch = join(workDir, 'detect');
        const convertScratch = join(workDir, 'convert');
        writeSyntheticSpreadCohortPdf(inputPdfPath);
        const settings = buildScanSettings();

        const detectResult = runEngineJob(
            resolvedEnginePath,
            {
                inputs: [inputPdfPath],
                scratch: detectScratch,
                job: { kind: 'scan-detect', options: { settings } },
            },
            'scan-detect',
        );
        if (typeof detectResult.output !== 'string' || detectResult.output.length === 0) {
            throw new Error('Packaged evb-engine scan-detect did not emit a detection records output');
        }
        const recordsPath = join(detectScratch, detectResult.output);

        const convertResult = runEngineJob(
            resolvedEnginePath,
            {
                inputs: [inputPdfPath, recordsPath],
                scratch: convertScratch,
                job: { kind: 'scan-convert', options: { settings, detection: true, diagnostics: true } },
            },
            'scan-convert',
        );
        if (typeof convertResult.output !== 'string' || convertResult.output.length === 0) {
            throw new Error('Packaged evb-engine scan-convert did not emit an output PDF');
        }
        const outputPdfPath = join(convertScratch, convertResult.output);
        if (statSync(outputPdfPath).size <= 0) {
            throw new Error(`Packaged evb-engine scan-convert emitted an empty PDF at ${outputPdfPath}`);
        }

        const report = /** @type {Record<string, unknown> | undefined} */ (convertResult.report);
        const streamSizes = Array.isArray(report?.perPageStreamSizes) ? report.perPageStreamSizes : [];
        const spreadLeaves = streamSizes.filter(
            (entry) => entry && typeof entry === 'object' && /** @type {Record<string, unknown>} */ (entry).sourcePageNumber === 1,
        );
        if (spreadLeaves.length !== 2) {
            throw new Error(`Packaged evb-engine scan-convert produced ${spreadLeaves.length} spread outputs for page 1 (expected 2)`);
        }

        const leftLeaf = /** @type {Record<string, unknown>} */ (spreadLeaves[0]);
        const rightLeaf = /** @type {Record<string, unknown>} */ (spreadLeaves[1]);
        if (leftLeaf.half !== 'left' || rightLeaf.half !== 'right') {
            throw new Error(
                `Packaged evb-engine scan-convert emitted unexpected spread halves: ${String(leftLeaf.half)}, ${String(rightLeaf.half)}`,
            );
        }
        const leftGeometry = /** @type {Record<string, unknown> | undefined} */ (leftLeaf.renderGeometry);
        const rightGeometry = /** @type {Record<string, unknown> | undefined} */ (rightLeaf.renderGeometry);
        if (
            leftGeometry?.canvasWidthPx !== COHORT_WIDTH_PX ||
            leftGeometry?.canvasHeightPx !== COHORT_HEIGHT_PX ||
            rightGeometry?.canvasWidthPx !== COHORT_WIDTH_PX ||
            rightGeometry?.canvasHeightPx !== COHORT_HEIGHT_PX
        ) {
            throw new Error(
                `Packaged evb-engine scan-convert emitted unexpected matched canvas dimensions ` +
                    `(expected ${COHORT_WIDTH_PX}x${COHORT_HEIGHT_PX}, got ` +
                    `${String(leftGeometry?.canvasWidthPx)}x${String(leftGeometry?.canvasHeightPx)} and ` +
                    `${String(rightGeometry?.canvasWidthPx)}x${String(rightGeometry?.canvasHeightPx)})`,
            );
        }

        assertExpectedFoldClip(leftGeometry, 'foldClipRightPx', 'Packaged evb-engine scan-convert (left leaf)');
        assertExpectedFoldClip(rightGeometry, 'foldClipLeftPx', 'Packaged evb-engine scan-convert (right leaf)');
        return { leftGeometry, rightGeometry };
    } finally {
        rmSync(workDir, {
            recursive: true,
            force: true,
        });
    }
}

/**
 * @param {string[]} argv
 * @returns {{enginePath: string}}
 */
export function parseArgs(argv) {
    const first = argv[0];
    if (argv.length === 1 && first !== undefined && !first.startsWith('--')) {
        return { enginePath: first };
    }
    /** @type {string | null} */
    let enginePath = null;
    for (let index = 0; index < argv.length; index += 1) {
        const arg = argv[index];
        const next = argv[index + 1];
        if (arg === '--engine' && next !== undefined) {
            enginePath = next;
            index += 1;
        }
    }
    if (enginePath !== null) {
        return { enginePath };
    }
    throw new Error('Usage: node scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs <evb-engine-path>');
}

const isDirectInvocation = process.argv[1] !== undefined && resolve(process.argv[1]) === resolve(fileURLToPath(import.meta.url));

if (isDirectInvocation) {
    try {
        const parsed = parseArgs(process.argv.slice(2));
        runPackagedEngineFoldClipSmoke(parsed.enginePath);
    } catch (error) {
        process.stderr.write(`${getCliErrorMessage(error)}\n`);
        const code =
            error && typeof error === 'object' && typeof (/** @type {{ exitCode?: unknown }} */ (error).exitCode) === 'number'
                ? /** @type {{ exitCode: number }} */ (error).exitCode
                : 1;
        process.exit(code);
    }
}
