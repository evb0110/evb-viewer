import { execFile } from 'node:child_process';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { promisify } from 'node:util';
import { existsSync } from 'node:fs';
import { extname, join } from 'node:path';
import { createCanvas, loadImage } from '@napi-rs/canvas';
import * as v from 'valibot';
import { resolveBenchmarkEvbEngineBinary } from '@scripts/lib/ocrLanguageBenchmarkEngine';
import { readEngineEvent } from '@contracts/engine';
import type { JobResult, Request } from '@contracts/engine.generated';

/** Fraction of the page that the capture shows, in page coordinates (0..1). */
export interface IPageFraction {
    left: number;
    top: number;
    right: number;
    bottom: number;
}

/** A window capture of the visible part of one page, as the application under test presents it. */
export interface IPageCapture {
    png: Uint8Array;
    pageFraction: IPageFraction;
}

export interface IPageMatchResult {
    page: number;
    pass: boolean;
    score: number;
    /** Scores against the neighbouring pages: the negative control for a wrong-page frame. */
    neighbourScores: Array<{ page: number; score: number }>;
}

/** Grid width for the comparison: coarse enough to ignore resampling, fine enough to resolve text lines. */
const GRID_WIDTH = 96;
const MIN_TARGET_SCORE = 0.75;
const MIN_NEIGHBOUR_MARGIN = 0.1;

const exportReportSchema = v.object({
    files: v.array(v.object({ offset: v.number(), length: v.number() })),
});

const execFileAsync = promisify(execFile);

/** One `evb-engine run` job: a request line on stdin, progress and one result or error line on stdout. */
async function runEngineJob(request: Request): Promise<JobResult> {
    const engine = execFileAsync(resolveBenchmarkEvbEngineBinary(), ['run'], {
        timeout: 120_000,
        maxBuffer: 64 * 1024 * 1024,
        windowsHide: true,
    });
    engine.child.stdin?.end(`${JSON.stringify(request)}\n`);
    const { stdout } = await engine;
    for (const line of stdout.split('\n').filter(Boolean)) {
        const event = readEngineEvent(line);
        if (event.type === 'error') {
            throw new Error(`evb-engine: ${event.message}`);
        }
        if (event.type !== 'progress') {
            return event.result;
        }
    }
    throw new Error('evb-engine returned no result');
}

async function renderReferencePage(documentPath: string, page: number, cacheDir: string) {
    const cachePath = join(cacheDir, `page-${String(page).padStart(4, '0')}.png`);
    if (existsSync(cachePath)) {
        return readFile(cachePath);
    }
    await mkdir(cacheDir, { recursive: true });
    const source = extname(documentPath).toLowerCase() === '.djvu' ? 'djvu' : 'pdf';
    const scratch = await mkdtemp(join(cacheDir, 'scratch-'));
    let png: Buffer;
    try {
        const result = await runEngineJob({
            inputs: [documentPath],
            scratch,
            job: { kind: 'image-export', options: { source, format: 'png', pageNumbers: [page], desktop: false } },
        });
        const file = v.parse(exportReportSchema, result.report).files[0];
        if (!result.output || !file) {
            throw new Error(`The engine rendered no image for page ${page}`);
        }
        png = (await readFile(join(scratch, result.output))).subarray(file.offset, file.offset + file.length);
    } finally {
        await rm(scratch, { recursive: true, force: true });
    }
    await writeFile(cachePath, png);
    return png;
}

async function toLumaGrid(png: Uint8Array, fraction: IPageFraction, aspect: number) {
    const image = await loadImage(Buffer.from(png));
    const width = GRID_WIDTH;
    const height = Math.max(8, Math.round(GRID_WIDTH * aspect));
    const canvas = createCanvas(width, height);
    const context = canvas.getContext('2d');
    context.drawImage(
        image,
        fraction.left * image.width,
        fraction.top * image.height,
        (fraction.right - fraction.left) * image.width,
        (fraction.bottom - fraction.top) * image.height,
        0,
        0,
        width,
        height,
    );
    const pixels = context.getImageData(0, 0, width, height).data;
    const luma = new Float64Array(width * height);
    for (let index = 0; index < luma.length; index += 1) {
        luma[index] = pixels[index * 4]! * 0.2126 + pixels[index * 4 + 1]! * 0.7152 + pixels[index * 4 + 2]! * 0.0722;
    }
    return luma;
}

/** Pearson correlation of two equal-length luma grids; 1 is identical structure. */
function correlate(a: Float64Array, b: Float64Array) {
    const meanA = a.reduce((total, value) => total + value, 0) / a.length;
    const meanB = b.reduce((total, value) => total + value, 0) / b.length;
    let covariance = 0;
    let varianceA = 0;
    let varianceB = 0;
    for (let index = 0; index < a.length; index += 1) {
        const da = a[index]! - meanA;
        const db = b[index]! - meanB;
        covariance += da * db;
        varianceA += da * da;
        varianceB += db * db;
    }
    return varianceA === 0 || varianceB === 0 ? 0 : covariance / Math.sqrt(varianceA * varianceB);
}

async function captureAspect(capture: IPageCapture) {
    const image = await loadImage(Buffer.from(capture.png));
    return image.height / image.width;
}

/**
 * Confirms that a window capture shows `page`: it must correlate with the
 * engine's render of the same page region and beat each neighbouring page by
 * a margin, so a stale or wrong-page frame fails.
 */
export async function matchCaptureToEnginePage(options: {
    capture: IPageCapture;
    documentPath: string;
    page: number;
    pageCount: number;
    referenceCacheDir: string;
}): Promise<IPageMatchResult> {
    const aspect = await captureAspect(options.capture);
    const captured = await toLumaGrid(options.capture.png, { left: 0, top: 0, right: 1, bottom: 1 }, aspect);
    const scoreFor = async (page: number) =>
        correlate(
            captured,
            await toLumaGrid(
                await renderReferencePage(options.documentPath, page, options.referenceCacheDir),
                options.capture.pageFraction,
                aspect,
            ),
        );
    const score = await scoreFor(options.page);
    const neighbours = [options.page - 1, options.page + 1].filter((page) => page >= 1 && page <= options.pageCount);
    const neighbourScores = [];
    for (const page of neighbours) {
        neighbourScores.push({ page, score: await scoreFor(page) });
    }
    const bestNeighbour = Math.max(-1, ...neighbourScores.map((entry) => entry.score));
    return {
        page: options.page,
        pass: score >= MIN_TARGET_SCORE && score - bestNeighbour >= MIN_NEIGHBOUR_MARGIN,
        score,
        neighbourScores,
    };
}
