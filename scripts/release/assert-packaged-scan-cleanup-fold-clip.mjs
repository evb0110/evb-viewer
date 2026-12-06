import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {Worker} from 'node:worker_threads';
import {getCliErrorMessage} from '../lib/cli-error.mjs';

// A packaged cleanup module that is merely stale reports the same protocol
// version as a fresh one: the batch manifest stays v3 across schema-additive
// changes and the crate version is not bumped per change. This smoke runs the
// packaged scan-cleanup Wasm module through its unpacked worker (or the legacy
// native CLI while verify-packaged-native-tools.sh transitions in P2-17) on a
// synthesized spread and asserts the exact fold-clip terms in both leaves'
// metadata.
//
// Marker (D10): `foldClipRightPx` on the left leaf and `foldClipLeftPx` on the
// right leaf must both equal 37 px on the 320x400 / 230.4x288 pt canvas.
const SPREAD_WIDTH_PX = 400;
const SPREAD_HEIGHT_PX = 120;
const PAPER_LEVEL = 240;
const INK_LEVEL = 20;
const EXPECTED_FOLD_CLIP_PX = 37;
const WORKER_TIMEOUT_MS = 120_000;

// A P6 raster is written rather than committed so the input stays reviewable
// as source: two inked leaves with a white fold tail on each side of the cut.
/** @param {string} path */
function writeSyntheticSpread(path) {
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
    const header = Buffer.from(`P6\n${SPREAD_WIDTH_PX} ${SPREAD_HEIGHT_PX}\n255\n`);
    writeFileSync(path, Buffer.concat([header, pixels]));
}

function buildSpreadOptions() {
    const fullBox = {
        xNormalized: 0,
        yNormalized: 0,
        widthNormalized: 1,
        heightNormalized: 1,
        rotationDegrees: 0,
    };
    return {
        dpi: 100,
        layout: 'force-two-page',
        despeckle: true,
        manualSplit: {
            xNormalized: 0.5,
            rotationDegrees: 0,
        },
        matchPageSize: true,
        cropContent: true,
        pageAlignment: 'top-center',
        manualContentBoxes: {
            left: fullBox,
            right: fullBox,
        },
        margins: {
            leftMm: 20,
            topMm: 5,
            rightMm: 20,
            bottomMm: 5,
        },
        outputMode: 'bw',
    };
}

function buildDocumentCanvas() {
    return {
        widthPoints: 230.4,
        heightPoints: 288,
        widthPx: 320,
        heightPx: 400,
    };
}

// Every layout decision is dictated rather than detected: the cut, both content
// boxes, and the margins are given, so the smoke measures serialization and not
// the tuning of the spread heuristics. Cropped matched canvases place leaves at
// native physical scale (1.0), so the 320x400 px canvas at 100 DPI minus 20 mm
// (~79 px) side margins leaves a 162 px inner width below each 200 px leaf,
// yielding foldClipRightPx === 37 on the left leaf and foldClipLeftPx === 37 on
// the right leaf.
/** @param {string} workDir @param {string} inputPath */
function buildManifest(workDir, inputPath) {
    return {
        version: 3,
        operation: 'render',
        renderMode: 'final',
        canvasScope: 'document',
        documentCanvas: buildDocumentCanvas(),
        pages: [
            {
                inputPath,
                sourcePageIndex: 0,
                pageMetadataPath: join(workDir, 'page.json'),
                options: buildSpreadOptions(),
                outputs: [
                    {
                        outputPath: join(workDir, 'left.png'),
                        metadataPath: join(workDir, 'left.json'),
                    },
                    {
                        outputPath: join(workDir, 'right.png'),
                        metadataPath: join(workDir, 'right.json'),
                    },
                ],
            },
        ],
    };
}

/** @param {unknown} metadata @param {string} field @param {string} label */
function assertExpectedFoldClip(metadata, field, label) {
    const value = metadata && typeof metadata === 'object' ? /** @type {Record<string, unknown>} */ (metadata)[field] : undefined;
    if (value !== EXPECTED_FOLD_CLIP_PX) {
        throw new Error(
            `${label} emitted unexpected ${field} for the fold-clipped spread ` +
                `(expected ${EXPECTED_FOLD_CLIP_PX}, got ${JSON.stringify(value)}). ` +
                'The packaged scan-cleanup artifact predates or broke the fold-clip contract; rebuild the packaged artifacts.',
        );
    }
}

/** @param {string} workerPath @param {string} wasmPath @param {string} workDir @param {string} inputPath */
async function runWasmWorkerSmoke(workerPath, wasmPath, workDir, inputPath) {
    const resolvedWorkerPath = resolve(workerPath);
    const resolvedWasmPath = resolve(wasmPath);
    const wasmBytes = readFileSync(resolvedWasmPath);
    const expectedSha256 = createHash('sha256').update(wasmBytes).digest('hex');
    // The worker accepts only the host-verified compiled module and its digest
    // (IScanCleanupEngineWorkerData), exactly as the app's engine client posts it.
    const worker = new Worker(resolvedWorkerPath, {
        workerData: {
            module: await WebAssembly.compile(wasmBytes),
            moduleSha256: expectedSha256,
        },
    });
    const requestJson = JSON.stringify({
        options: buildSpreadOptions(),
        sourcePageIndex: 0,
        canvasScope: 'document',
        renderMode: 'final',
        documentCanvas: buildDocumentCanvas(),
        outputs: [{}, {}],
    });
    const request = {
        operation: 'render-page',
        planesMode: 'encoded',
        requestJson,
        attachments: [{role: 'input', path: inputPath}],
        outputs: [
            {outputIndex: 0, role: 'composite', path: join(workDir, 'left.png'), encoding: 'png'},
            {outputIndex: 1, role: 'composite', path: join(workDir, 'right.png'), encoding: 'png'},
        ],
    };

    try {
        const result = await new Promise((resolveResult, rejectResult) => {
            let settled = false;
            const timer = setTimeout(() => {
                if (!settled) {
                    settled = true;
                    rejectResult(new Error(`Packaged scan-cleanup worker timed out after ${WORKER_TIMEOUT_MS}ms`));
                }
            }, WORKER_TIMEOUT_MS);
            /** @param {Error} error */
            const fail = (error) => {
                if (!settled) {
                    settled = true;
                    clearTimeout(timer);
                    rejectResult(error);
                }
            };
            worker.on('error', (error) => fail(new Error(`Packaged scan-cleanup worker failed: ${getCliErrorMessage(error)}`)));
            worker.on('exit', (code) => {
                if (!settled) {
                    fail(new Error(`Packaged scan-cleanup worker exited unexpectedly (${code})`));
                }
            });
            worker.on('message', (reply) => {
                if (settled || !reply || typeof reply !== 'object') {
                    return;
                }
                if (reply.type === 'ready') {
                    if (reply.moduleSha256 !== expectedSha256) {
                        fail(new Error('Packaged scan-cleanup WASM digest mismatch between host and worker'));
                        return;
                    }
                    worker.postMessage({
                        type: 'call',
                        callId: 1,
                        request,
                    });
                    return;
                }
                if (reply.type === 'result' && reply.ok === false) {
                    fail(new Error(`Packaged scan-cleanup worker startup error: ${reply.error}`));
                    return;
                }
                if (reply.type === 'call-result' && reply.callId === 1) {
                    if (!reply.ok) {
                        fail(new Error(`Packaged scan-cleanup WASM call failed (${reply.code}): ${reply.error}`));
                        return;
                    }
                    settled = true;
                    clearTimeout(timer);
                    resolveResult(reply.result);
                }
            });
        });

        const outputs = result && typeof result === 'object' && Array.isArray(result.outputs) ? result.outputs : [];
        if (outputs.length !== 2) {
            throw new Error(`Packaged scan-cleanup WASM produced ${outputs.length} outputs for a 2-leaf spread (expected 2)`);
        }
        const leftMetadata = JSON.parse(outputs[0].metadataJson);
        const rightMetadata = JSON.parse(outputs[1].metadataJson);
        assertExpectedFoldClip(leftMetadata, 'foldClipRightPx', 'Packaged scan-cleanup WASM');
        assertExpectedFoldClip(rightMetadata, 'foldClipLeftPx', 'Packaged scan-cleanup WASM');
    } finally {
        await worker.terminate();
    }
}

/** @param {string} toolPath @param {string} workDir @param {string} inputPath */
function runLegacyNativeSmoke(toolPath, workDir, inputPath) {
    const manifestPath = join(workDir, 'manifest.json');
    writeFileSync(manifestPath, JSON.stringify(buildManifest(workDir, inputPath)));

    const run = spawnSync(toolPath, ['--manifest', manifestPath], {
        encoding: 'utf8',
        timeout: WORKER_TIMEOUT_MS,
    });
    if (run.error) {
        throw new Error(`Packaged evb-scan-cleanup could not be executed: ${run.error.message}`);
    }
    if (run.status !== 0) {
        throw new Error(
            `Packaged evb-scan-cleanup exited ${run.status} on the fold-clip smoke manifest:\n` + `${run.stdout ?? ''}${run.stderr ?? ''}`,
        );
    }
    if (!(run.stdout ?? '').includes('"status":"success"')) {
        throw new Error(`Packaged evb-scan-cleanup reported no success envelope:\n${run.stdout ?? ''}`);
    }

    assertExpectedFoldClip(JSON.parse(readFileSync(join(workDir, 'left.json'), 'utf8')), 'foldClipRightPx', 'Packaged evb-scan-cleanup');
    assertExpectedFoldClip(JSON.parse(readFileSync(join(workDir, 'right.json'), 'utf8')), 'foldClipLeftPx', 'Packaged evb-scan-cleanup');
}

/**
 * @param {string[]} argv
 * @returns {{mode: 'native'; toolPath: string} | {mode: 'wasm'; workerPath: string; wasmPath: string}}
 */
function parseArgs(argv) {
    const first = argv[0];
    const second = argv[1];
    if (argv.length === 1 && first !== undefined && !first.startsWith('--')) {
        return {mode: 'native', toolPath: first};
    }
    if (argv.length === 2 && first !== undefined && second !== undefined && !first.startsWith('--') && !second.startsWith('--')) {
        return {mode: 'wasm', workerPath: first, wasmPath: second};
    }
    /** @type {string | null} */
    let workerPath = null;
    /** @type {string | null} */
    let wasmPath = null;
    for (let index = 0; index < argv.length; index += 1) {
        const arg = argv[index];
        const next = argv[index + 1];
        if (arg === '--worker' && next !== undefined) {
            workerPath = next;
            index += 1;
        } else if (arg === '--wasm' && next !== undefined) {
            wasmPath = next;
            index += 1;
        }
    }
    if (workerPath !== null && wasmPath !== null) {
        return {mode: 'wasm', workerPath, wasmPath};
    }
    throw new Error(
        'Usage: node scripts/release/assert-packaged-scan-cleanup-fold-clip.mjs <worker-path> <wasm-module-path> | <legacy-tool-path>',
    );
}

/** @returns {Promise<void>} */
async function main() {
    const parsed = parseArgs(process.argv.slice(2));
    const workDir = mkdtempSync(join(tmpdir(), 'evb-scan-cleanup-smoke-'));
    try {
        const inputPath = join(workDir, 'spread.ppm');
        writeSyntheticSpread(inputPath);
        if (parsed.mode === 'wasm') {
            await runWasmWorkerSmoke(parsed.workerPath, parsed.wasmPath, workDir, inputPath);
        } else {
            runLegacyNativeSmoke(parsed.toolPath, workDir, inputPath);
        }
    } finally {
        rmSync(workDir, {
            recursive: true,
            force: true,
        });
    }
}

try {
    await main();
} catch (error) {
    process.stderr.write(`${getCliErrorMessage(error)}\n`);
    process.exit(1);
}
