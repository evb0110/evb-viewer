#!/usr/bin/env node
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { arch, cpus, platform, release, tmpdir, totalmem } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { isMainThread, parentPort, Worker, workerData } from 'node:worker_threads';
import { deflateSync } from 'node:zlib';
import { build } from 'esbuild';
import { encodePng as encode } from './lib/raster-io-codec.mjs';
import { WORKER_BUNDLES_BY_ID } from '../packages/electron-worker-bundles/electronWorkerBundles.js';

const scriptUrl = new URL(import.meta.url);
const scriptPath = fileURLToPath(scriptUrl);
const root = fileURLToPath(new URL('..', scriptUrl));
const engines = ['djvulibre', 'tesseract', 'scan-cleanup'];
const artifacts = [...engines, 'pdf-page-ops'].flatMap((engine) => [
    `evb-${engine}.wasm`,
    ...(engine === 'djvulibre' || engine === 'tesseract' ? [`evb-${engine}.mjs`] : []),
]);
const mib = 1024 * 1024;
const wasmPage = 65_536;
const releaseWindowMs = 5000;
const burstWorkers = 4;
const pageOpsDimensions = /** @type {const} */ ([
    [320, 240],
    [8000, 6000],
]);
const previewDimensions = /** @type {const} */ ([900, 1200]);
const pageOpsWorker = WORKER_BUNDLES_BY_ID['pdf-page-ops'];

/** @typedef {{file: string, bytes: number, sha256: string}} IFilePin */
/** @typedef {{schemaVersion: number, artifacts: IFilePin[], fixtures: IFilePin[], models: IFilePin[], fonts: IFilePin[]}} ICorpus */
/** @typedef {{metrics: Record<string, number>, details?: unknown}} ISample */
/** @typedef {{kind: string, variant: string, path: string, workDir: string, requestPath: string, sha256: string}} ITrial */

function runtime() {
    return {
        os: platform(),
        osRelease: release(),
        arch: arch(),
        cpu: cpus()[0]?.model,
        logicalCpus: cpus().length,
        hostMemoryBytes: totalmem(),
        node: process.versions.node,
        electron: /** @type {string | undefined} */ (process.versions.electron) ?? null,
        chrome: /** @type {string | undefined} */ (process.versions.chrome) ?? null,
        v8: process.versions.v8,
    };
}

/** @param {Uint8Array} bytes */
function sha256(bytes) {
    return createHash('sha256').update(bytes).digest('hex');
}

/** @param {string} directory @param {string[]} names */
function filePins(directory, names) {
    return names.map((file) => {
        const bytes = readFileSync(join(directory, file));
        return { file, bytes: bytes.length, sha256: sha256(bytes) };
    });
}

/** @param {ICorpus} corpus @param {ICorpus} expected */
export function assertCorpus(corpus, expected) {
    for (const field of /** @type {const} */ (['artifacts', 'fixtures', 'models', 'fonts'])) {
        if (expected.schemaVersion !== corpus.schemaVersion || expected[field]?.length !== corpus[field].length) {
            throw new Error(`Corpus schema or ${field} count differs from the pin file`);
        }
        for (const actual of corpus[field]) {
            const pin = expected[field].find(({ file }) => file === actual.file);
            if (pin?.sha256 !== actual.sha256 || pin.bytes !== actual.bytes) {
                throw new Error(`Corpus pin mismatch for ${actual.file}`);
            }
        }
    }
}

/** @param {number[]} sorted @param {number} p */
function quantile(sorted, p) {
    return sorted[Math.max(0, Math.ceil(sorted.length * p) - 1)] ?? 0;
}

/** @param {number[]} values */
export function summarizeSamples(values) {
    if (values.length === 0 || !values.every(Number.isFinite)) {
        throw new Error('Expected at least one finite measurement');
    }
    const sorted = [...values].sort((a, b) => a - b);
    /** @type {number[]} */
    const medians = [];
    /** @type {number[]} */
    const tails = [];
    // Fixed-seed resampling keeps regenerated receipts stable.
    let state = 0x4f1bbcdc;
    for (let round = 0; round < 2000; round += 1) {
        const resample = sorted
            .map(() => {
                state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
                return sorted[Math.floor((state / 2 ** 32) * sorted.length)] ?? 0;
            })
            .sort((a, b) => a - b);
        medians.push(quantile(resample, 0.5));
        tails.push(quantile(resample, 0.95));
    }
    medians.sort((a, b) => a - b);
    tails.sort((a, b) => a - b);
    return {
        p50: quantile(sorted, 0.5),
        p95: quantile(sorted, 0.95),
        ci95: {
            p50: [quantile(medians, 0.025), quantile(medians, 0.975)],
            p95: [quantile(tails, 0.025), quantile(tails, 0.975)],
        },
    };
}

/** @param {{gitSha: string, runtime: ReturnType<typeof runtime>, corpus: ICorpus}} context
 * @param {{scenario: string, mode: string, variant: string, artifact: string}} group
 * @param {ISample[]} samples
 */
export function createReceipt(context, group, samples) {
    if (samples.length === 0) {
        throw new Error('Cannot emit an empty receipt');
    }
    const names = [...new Set(samples.flatMap(({ metrics }) => Object.keys(metrics)))].sort();
    return {
        schemaVersion: 1,
        ...context,
        ...group,
        cache: { profile: null, network: null, persisted: null },
        sampleCount: samples.length,
        uncertainty: 'nearest-rank percentiles, 95% percentile bootstrap with 2000 deterministic resamples',
        metrics: Object.fromEntries(
            names.map((name) => {
                const values = samples.flatMap(({ metrics }) => (metrics[name] === undefined ? [] : [metrics[name]]));
                return [name, { sampleCount: values.length, ...summarizeSamples(values) }];
            }),
        ),
        samples,
    };
}

/** @param {number} width @param {number} height */
function imagePixels(width, height) {
    return Buffer.alloc(width * height, Buffer.from([36, 36, 36, 232, 232, 232, 232, 232]));
}

/** @param {number} width @param {number} height */
function scanPdf(width, height) {
    const image = deflateSync(imagePixels(width, height));
    const draw = `q ${width} 0 0 ${height} 0 0 cm /Im Do Q\n`;
    const objects = [
        '<< /Type /Catalog /Pages 2 0 R >>',
        '<< /Type /Pages /Count 1 /Kids [3 0 R] >>',
        `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${width} ${height}] /Resources << /XObject << /Im 4 0 R >> >> /Contents 5 0 R >>`,
        Buffer.concat([
            Buffer.from(
                `<< /Type /XObject /Subtype /Image /Width ${width} /Height ${height} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /FlateDecode /Length ${image.length} >>\nstream\n`,
            ),
            image,
            Buffer.from('\nendstream'),
        ]),
        `<< /Length ${draw.length} >>\nstream\n${draw}endstream`,
    ];
    const chunks = [Buffer.from('%PDF-1.4\n')];
    const offsets = ['0000000000 65535 f \n'];
    let length = chunks[0]?.length ?? 0;
    for (const [index, object] of objects.entries()) {
        offsets.push(`${String(length).padStart(10, '0')} 00000 n \n`);
        const chunk = Buffer.concat([Buffer.from(`${index + 1} 0 obj\n`), Buffer.from(object), Buffer.from('\nendobj\n')]);
        chunks.push(chunk);
        length += chunk.length;
    }
    return Buffer.concat([
        ...chunks,
        Buffer.from(
            `xref\n0 ${offsets.length}\n${offsets.join('')}trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${length}\n%%EOF\n`,
        ),
    ]);
}

async function prepareCorpus(/** @type {string} */ workDir) {
    // Bundle production helpers without starting Electron or building the viewer.
    const common = {
        bundle: true,
        platform: /** @type {const} */ ('node'),
        format: /** @type {const} */ ('esm'),
        tsconfig: join(root, 'tsconfig.base.json'),
    };
    await build({
        ...common,
        stdin: {
            resolveDir: root,
            contents: `
                export {createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest} from './packages/node-runtime/pdfPageOpsWasmRunner.ts';
                export {runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers} from './electron/native-tools/pdfPageOpsWorkerClient.ts';
                export {encodeScanCleanupWasmRenderPreviewRequest} from './packages/contracts/scan-cleanup/browserScanCleanupWasm.ts';
                export {createOcrScanCleanupOptions} from './packages/contracts/scan-cleanup/ocrPreprocessing.ts';
            `,
        },
        outfile: join(workDir, 'helpers.mjs'),
    });
    await build({ ...common, entryPoints: [join(root, pageOpsWorker.entryPoint)], outfile: join(workDir, pageOpsWorker.fileName) });
    writeFileSync(join(workDir, 'package.json'), '{"type":"module"}\n');

    const { encodeScanCleanupWasmRenderPreviewRequest, createOcrScanCleanupOptions } = await loadHelpers(workDir);
    const [width, height] = previewDimensions;
    const pixels = Buffer.alloc(width * height, 235);
    for (let y = 100; y < height - 100; y += 1) {
        for (let x = 100; x < width - 100; x += 1) {
            if (y % 44 < 9 && x % 23 < 13) {
                pixels[y * width + x] = 35;
            }
        }
    }
    writeFileSync(
        join(workDir, 'scan-preview.frame'),
        encodeScanCleanupWasmRenderPreviewRequest({
            input: encode({ width, height, data: pixels, channels: 1 }),
            page: {
                options: { ...createOcrScanCleanupOptions('clean', 300), ocrMode: false, matchPageSize: false, outputMode: 'auto' },
                sourcePageIndex: 0,
                canvasScope: 'page',
            },
            planeEncoding: 'png',
        }),
    );
    for (const [index, [w, h]] of pageOpsDimensions.entries()) {
        writeFileSync(join(workDir, `page-${index}.pdf`), scanPdf(w, h));
    }
}

/** @param {string} directory */
function loadHelpers(directory) {
    return import(pathToFileURL(join(directory, 'helpers.mjs')).href);
}

/** @param {string} path */
function compile(path) {
    return new WebAssembly.Module(readFileSync(path));
}

/** @param {Worker} worker */
function nextWorkerMessage(worker) {
    return new Promise((resolve, reject) => {
        const clear = () => {
            worker.off('message', onMessage);
            worker.off('error', onError);
            worker.off('exit', onExit);
        };
        /** @param {unknown} value */
        const onMessage = (value) => {
            clear();
            resolve(value);
        };
        /** @param {Error} error */
        const onError = (error) => {
            clear();
            reject(error);
        };
        /** @param {number} code */
        const onExit = (code) => onError(new Error(`Benchmark worker exited before its reply (${code})`));
        worker.once('message', onMessage).once('error', onError).once('exit', onExit);
    });
}

/** @param {number} beforeRss */
function memoryMetrics(beforeRss) {
    const rssBytes = process.memoryUsage.rss();
    return {
        rssBytes,
        rssDeltaBytes: rssBytes - beforeRss,
        peakProcessRssBytes: process.resourceUsage().maxRSS * 1024,
    };
}

/** @param {ITrial} trial @returns {Promise<ISample>} */
async function compileTrial({ path, kind, variant }) {
    /** @type {Worker[]} */
    const workers = [];
    const beforeRss = process.memoryUsage.rss();
    const begin = performance.now();
    const beforeCpu = process.cpuUsage();
    const start = new Int32Array(new SharedArrayBuffer(4));
    const sharedModule = variant === 'shared' ? compile(path) : null;
    function launch() {
        const worker = new Worker(scriptUrl, {
            workerData: { kind: 'compile', path, sharedModule, start: kind === 'dedup' ? null : start },
        });
        workers.push(worker);
        return worker;
    }
    try {
        if (kind === 'dedup') {
            // Hold the first isolate and its module alive while the second compiles.
            for (let index = 0; index < 2; index += 1) {
                const worker = launch();
                await nextWorkerMessage(worker);
                worker.postMessage('compile');
                await nextWorkerMessage(worker);
            }
        } else {
            const replies = workersForBurst();
            await Promise.all(replies.map(({ ready }) => ready));
            const results = replies.map(({ worker }) => nextWorkerMessage(worker));
            Atomics.store(start, 0, 1);
            Atomics.notify(start, 0);
            await Promise.all(results);
        }
        const wallMs = performance.now() - begin;
        const cpu = process.cpuUsage(beforeCpu);
        return { metrics: { wallMs, cpuMs: (cpu.user + cpu.system) / 1000, ...memoryMetrics(beforeRss), linearHeapBytes: 0 } };
    } finally {
        await Promise.all(workers.map((worker) => worker.terminate()));
    }

    function workersForBurst() {
        return Array.from({ length: burstWorkers }, () => {
            const worker = launch();
            return { worker, ready: nextWorkerMessage(worker) };
        });
    }
}

/** @param {ITrial} trial @returns {ISample[]} */
function hashTrial({ path, sha256: expected }) {
    const beforeRss = process.memoryUsage.rss();
    const readAt = performance.now();
    const bytes = readFileSync(path);
    const readMs = performance.now() - readAt;
    return Array.from({ length: 2 }, () => {
        const began = performance.now();
        const digest = sha256(bytes);
        const hashMs = performance.now() - began;
        if (digest !== expected) {
            throw new Error('Hashed bytes differ from the pinned artifact');
        }
        return { metrics: { hashMs, readMs, ...memoryMetrics(beforeRss), linearHeapBytes: 0 } };
    });
}

/** @param {ITrial} trial @returns {Promise<ISample>} */
async function pageOpsTrial({ path, workDir, variant }) {
    const { createPdfPageOpsWasmRunner, executeDesktopPageOpsRequest, runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers } =
        await loadHelpers(workDir);
    const order = variant === 'large' ? [0, 1, 0] : [0, 0, 0];
    /** @param {number} page @param {string} output */
    const request = (page, output) => ({
        kind: 'renderScanCleanupRaster',
        inputPath: join(workDir, `page-${page}.pdf`),
        outputPath: output,
        instructions: { pageNumber: 1, dpi: 72, renderBox: 'cropBox', maxPixels: 48_000_000 },
    });
    const residentBefore = process.memoryUsage.rss();
    const workerIds = /** @type {number[]} */ ([]);
    /** @param {Worker} worker */
    const onWorker = (worker) => {
        workerIds.push(worker.threadId);
    };
    process.on('worker', onWorker);
    /** @type {Array<{wallMs: number, retired: boolean, workerId: number | undefined, outputBytes: number, rssBytes: number}>} */
    const client = [];
    try {
        for (const [index, page] of order.entries()) {
            const pathOut = join(workDir, `client-${index}.ppm`);
            /** @type {Promise<boolean> | undefined} */
            let retirement;
            const started = performance.now();
            await runDesktopPageOpsWasm(path, request(page, pathOut), {
                /** @param {Promise<boolean>} proof */
                onTerminationProof: (proof) => {
                    retirement = proof;
                },
            });
            client.push({
                wallMs: performance.now() - started,
                retired: retirement ? await retirement : false,
                workerId: workerIds.at(-1),
                rssBytes: process.memoryUsage.rss(),
                outputBytes: statSync(pathOut).size,
            });
            rmSync(pathOut);
        }
    } finally {
        process.off('worker', onWorker);
        shutdownPdfPageOpsWorkers();
    }
    const runner = createPdfPageOpsWasmRunner(compile(path), { workerOwnsRetirement: true });
    try {
        const standalone = order.map((page, index) => {
            const pathOut = join(workDir, `runner-${index}.ppm`);
            const started = performance.now();
            runner.beginRequestMemorySample();
            executeDesktopPageOpsRequest(runner, request(page, pathOut));
            const memory = runner.readWorkerMemoryDisposition();
            if (memory.retireWorker) {
                runner.dispose();
            }
            const data = {
                wallMs: performance.now() - started,
                peakLinearBytes: memory.peakLinearBytes,
                retainedLinearBytes: memory.retainedLinearBytes,
                rssBytes: process.memoryUsage.rss(),
                outputBytes: statSync(pathOut).size,
            };
            rmSync(pathOut);
            if (data.outputBytes !== client[index]?.outputBytes) {
                throw new Error('PageOps client and standalone raster sizes differ');
            }
            return data;
        });
        const large = standalone[1];
        const middle = client[1];
        if (!large || !middle || client.some(({ workerId }) => workerId === undefined)) {
            throw new Error('PageOps worker lifecycle was not observed');
        }
        return {
            metrics: {
                ...memoryMetrics(residentBefore),
                peakLinearBytes: large.peakLinearBytes,
                retainedLinearBytes: large.retainedLinearBytes,
                postMiddleWallMs: client[2]?.wallMs ?? 0,
                retireAfterRecycle: Number(middle.retired && large.retainedLinearBytes === 0),
            },
            details: { client, standalone },
        };
    } finally {
        runner.dispose();
    }
}

/** @param {WebAssembly.Module} module */
function instantiateWithUnusedImports(module) {
    /** @type {WebAssembly.Imports} */
    const imports = {};
    for (const { module: namespace, name, kind } of WebAssembly.Module.imports(module)) {
        if (kind !== 'function') {
            throw new Error(`Unexpected import kind in the memory probe: ${kind}`);
        }
        (imports[namespace] ??= {})[name] = () => {
            throw new Error('Unexpected import call in the memory probe');
        };
    }
    return new WebAssembly.Instance(module, imports);
}

/** @param {ITrial} trial @returns {Promise<ISample>} */
async function releaseTrial({ path, variant }) {
    if (typeof Reflect.get(globalThis, 'gc') === 'function') {
        throw new Error('The release probe requires natural GC');
    }
    /** @type {WebAssembly.Instance | null} */
    let instance = instantiateWithUnusedImports(compile(path));
    const beforeRss = process.memoryUsage.rss();
    function growAndTouch() {
        const memory = /** @type {WebAssembly.Memory} */ (instance?.exports.memory);
        memory.grow((324 * mib - memory.buffer.byteLength) / wasmPage);
        const view = new Uint8Array(memory.buffer);
        // A 4 KiB stride also dirties every 16 KiB page on Apple Silicon.
        for (let offset = 0; offset < view.length; offset += 4096) {
            view[offset] = 1;
        }
        return { weak: new WeakRef(memory), linearBytes: view.byteLength };
    }
    const { weak, linearBytes } = growAndTouch();
    const atDrop = process.memoryUsage();
    const start = performance.now();
    /** @type {WebAssembly.Instance | null} */
    let retained = instance;
    // Clear both owners in the drop lane. Keep the control alive through the last sample.
    instance = null;
    if (variant === 'drop') {
        retained = null;
    }
    const timeline = [];
    for (const targetMs of [50, 250, 1000, 2500, releaseWindowMs - 50, releaseWindowMs]) {
        await delay(Math.max(0, Math.ceil(targetMs - (performance.now() - start))));
        const { rss, arrayBuffers } = process.memoryUsage();
        timeline.push({ elapsedMs: performance.now() - start, rssBytes: rss, arrayBufferBytes: arrayBuffers });
    }
    const end = timeline.findLast(({ elapsedMs }) => elapsedMs <= releaseWindowMs);
    if (!end) {
        throw new Error('Missing release observation');
    }
    const memoryAliveAtEnd = weak.deref() !== undefined;
    if (retained && retained.exports.memory !== weak.deref()) {
        throw new Error('Retained-memory control lost its instance');
    }
    const withinWindow = timeline.filter(({ elapsedMs }) => elapsedMs <= releaseWindowMs);
    const rssReleasedBytes = atDrop.rss - end.rssBytes;
    const arrayBufferReleasedBytes = atDrop.arrayBuffers - end.arrayBufferBytes;
    const maxReleasedBytes = Math.max(
        0,
        ...withinWindow.flatMap(({ rssBytes, arrayBufferBytes }) => [atDrop.rss - rssBytes, atDrop.arrayBuffers - arrayBufferBytes]),
    );
    return {
        metrics: {
            ...memoryMetrics(beforeRss),
            linearBytesBeforeDrop: linearBytes,
            rssGainBytesFromTouch: atDrop.rss - beforeRss,
            rssReleasedBytes,
            arrayBufferReleasedBytes,
            releaseFraction: maxReleasedBytes / linearBytes,
        },
        details: { atDrop, timeline, memoryAliveAtEnd },
    };
}

/** @param {ITrial} trial @returns {Promise<ISample>} */
async function cancelTrial({ path, requestPath, variant }) {
    const rssBefore = process.memoryUsage.rss();
    const signal = new BigInt64Array(new SharedArrayBuffer(8));
    const worker = new Worker(scriptUrl, { workerData: { kind: 'cancel', path, requestPath, variant, signal } });
    try {
        let reply = await nextWorkerMessage(worker);
        if (reply.type === 'signal-now') {
            const finished = nextWorkerMessage(worker);
            Atomics.store(signal, 0, process.hrtime.bigint());
            reply = await finished;
        }
        if (reply.type !== 'result') {
            throw new Error('Scan Cleanup worker did not report its outcome');
        }
        return { metrics: { ...memoryMetrics(rssBefore), ...reply.metrics }, details: reply.details };
    } finally {
        await worker.terminate();
    }
}

/** @param {{path: string, variant: string, requestPath: string, signal: BigInt64Array}} input */
function cancelWorker({ path, variant, requestPath, signal }) {
    const module = compile(path);
    const request = readFileSync(requestPath);
    const sentinel = new Error('PW-12a cancellation sentinel');
    const control = variant === 'control';
    let armed = !control;
    let ordinal = 0;
    let announced = false;
    let seenAt = 0n;
    let signalAt = 0n;
    /** @type {number[]} */
    const progressStages = [];
    function runPreview() {
        const instance = new WebAssembly.Instance(module, {
            env: {
                evb_now_ms: () => performance.now(),
                /** @param {number} stage */
                evb_progress: (stage) => {
                    ordinal += 1;
                    if (progressStages.at(-1) !== stage) {
                        progressStages.push(stage);
                    }
                    if (!armed) {
                        return;
                    }
                    signalAt = Atomics.load(signal, 0);
                    if (signalAt !== 0n) {
                        seenAt = process.hrtime.bigint();
                        throw sentinel;
                    }
                    if (!announced && stage === (variant === 'decode' ? 1 : 3)) {
                        announced = true;
                        parentPort?.postMessage({ type: 'signal-now' });
                    }
                },
            },
        });
        const wasm = /** @type {{memory: WebAssembly.Memory, evb_scan_cleanup_alloc: (n: number) => number,
            evb_scan_cleanup_run: (p: number, n: number) => number, evb_scan_cleanup_free: (p: number, n: number) => void,
            evb_scan_cleanup_output_len: () => number, evb_scan_cleanup_output_ptr: () => number, evb_scan_cleanup_error_len: () => number, evb_scan_cleanup_error_ptr: () => number}} */ (
            /** @type {unknown} */ (instance.exports)
        );
        const pointer = wasm.evb_scan_cleanup_alloc(request.length) >>> 0;
        if (!pointer) {
            throw new Error('Scan Cleanup request allocation failed');
        }
        new Uint8Array(wasm.memory.buffer, pointer, request.length).set(request);
        const code = wasm.evb_scan_cleanup_run(pointer, request.length);
        if (code !== 0) {
            throw new Error(
                `Scan Cleanup status ${code}: ${Buffer.from(wasm.memory.buffer, wasm.evb_scan_cleanup_error_ptr(), wasm.evb_scan_cleanup_error_len()).toString()}`,
            );
        }
        const outputBytes = wasm.evb_scan_cleanup_output_len();
        if (!outputBytes) {
            throw new Error('Scan Cleanup returned an empty output');
        }
        const outputSha256 = sha256(new Uint8Array(wasm.memory.buffer, wasm.evb_scan_cleanup_output_ptr(), outputBytes));
        wasm.evb_scan_cleanup_free(pointer, request.length);
        return { outputBytes, outputSha256, linearHeapBytes: wasm.memory.buffer.byteLength };
    }
    const before = performance.now();
    let normalOutput;
    let sameError = false;
    let caughtAt = 0n;
    let failure = null;
    try {
        normalOutput = runPreview();
    } catch (error) {
        caughtAt = process.hrtime.bigint();
        sameError = error === sentinel;
        failure = error instanceof Error ? error.message : String(error);
    }
    const wallMs = performance.now() - before;
    const canceledStages = [...progressStages];
    const canceledCheckpoint = ordinal;
    armed = false;
    // A thrown import abandons that instance, including its request allocation.
    const recovery = control ? normalOutput : runPreview();
    if (!recovery) {
        throw new Error(failure ?? 'Scan Cleanup control did not produce output');
    }
    const metrics = {
        wallMs,
        linearHeapBytes: recovery.linearHeapBytes,
        ...(seenAt === 0n
            ? {}
            : {
                  signalToCheckpointMs: Number(seenAt - signalAt) / 1e6,
                  ...(caughtAt === 0n
                      ? {}
                      : {
                            signalToHostCatchMs: Number(caughtAt - signalAt) / 1e6,
                            checkpointToHostCatchMs: Number(caughtAt - seenAt) / 1e6,
                        }),
              }),
    };
    return { metrics, details: { sameError, failure, announced, canceledCheckpoint, canceledStages, allStages: progressStages, recovery } };
}

/** @param {ITrial} trial */
function runTrial(trial) {
    const flags =
        trial.kind !== 'dedup'
            ? []
            : [
                  '--no-wasm-lazy-compilation',
                  '--trace-wasm-compilation-times',
                  ...(trial.variant === 'cache-disabled' ? ['--no-wasm-native-module-cache'] : []),
              ];
    const env = { ...process.env };
    delete env.NODE_OPTIONS;
    const child = spawnSync(process.execPath, [...flags, scriptPath, '--trial', JSON.stringify(trial)], {
        env,
        encoding: 'utf8',
        maxBuffer: 16 * mib,
        timeout: 120_000,
    });
    if (child.error || child.status !== 0) {
        throw new Error(`${trial.kind}/${trial.variant} failed: ${child.error ?? child.stderr ?? child.signal}`);
    }
    const match = /^EVB_RESULT (.*)$/m.exec(child.stdout);
    if (!match?.[1]) {
        throw new Error(`Missing child result for ${trial.kind}/${trial.variant}`);
    }
    const value = JSON.parse(match[1]);
    if (trial.kind !== 'dedup') {
        return value;
    }
    /** @type {Map<string, number>} */
    const compiled = new Map();
    for (const match of child.stdout.matchAll(/^Compiled function (0x[\da-f]+)#\d+ using Liftoff,/gm)) {
        const address = match[1] ?? '';
        compiled.set(address, (compiled.get(address) ?? 0) + 1);
    }
    const counts = [...compiled.values()];
    if (!counts.length) {
        throw new Error('V8 emitted no eager WASM compilation trace');
    }
    return {
        metrics: { nativeModulesCompiled: counts.length, liftoffCompilations: counts.reduce((sum, count) => sum + count, 0) },
        details: { liftoffCompilationsPerNativeModule: counts, retainedIsolates: 2, flags },
    };
}

/** @param {ITrial} trial */
async function childMain(trial) {
    const { kind } = trial;
    switch (kind) {
        case 'compile':
        case 'dedup':
            return compileTrial(trial);
        case 'hash':
            return hashTrial(trial);
        case 'page-ops':
            return pageOpsTrial(trial);
        case 'release':
            return releaseTrial(trial);
        case 'cancel':
            return cancelTrial(trial);
        default:
            throw new Error(`Unknown trial ${kind}`);
    }
}

function workerMain() {
    const port = parentPort;
    if (!port) {
        throw new Error('Benchmark worker requires a parent port');
    }
    if (workerData.kind === 'cancel') {
        port.postMessage({ type: 'result', ...cancelWorker(workerData) });
        return;
    }
    let module = workerData.sharedModule;
    const { path, start } = /** @type {{path: string, start: Int32Array | null}} */ (workerData);
    function compileIfNeeded() {
        module ??= compile(path);
        port?.postMessage(WebAssembly.Module.exports(module).length);
    }
    port.on('message', compileIfNeeded);
    port.postMessage('ready');
    if (start) {
        Atomics.wait(start, 0, 0, 30_000);
        if (Atomics.load(start, 0) === 1) {
            compileIfNeeded();
        }
    }
}

/** @param {string | undefined} value @param {number} fallback */
function parseCount(value, fallback) {
    const count = value === undefined ? fallback : Number(value);
    if (!Number.isSafeInteger(count) || count < 1 || count > 200) {
        throw new Error('Sample counts must be integers from 1 to 200');
    }
    return count;
}

async function main() {
    const { values } = parseArgs({
        options: {
            'artifact-dir': { type: 'string' },
            pins: { type: 'string' },
            'write-pins': { type: 'string' },
            samples: { type: 'string' },
            'lifecycle-samples': { type: 'string' },
            'cancel-samples': { type: 'string' },
            only: { type: 'string', multiple: true },
            help: { type: 'boolean' },
        },
    });
    if (values.help) {
        console.log(`Usage: node scripts/benchmark-wasm-engines.mjs (--pins FILE | --write-pins FILE)
  --artifact-dir DIR        staged WASM and glue (default public/wasm)
  --samples N               timing repetitions per variant (default 40)
  --lifecycle-samples N     PageOps and five-second release repetitions (default 6)
  --cancel-samples N        Scan Cleanup repetitions per arm point (default 15)
  --only SCENARIO          repeatable: compile, page-ops, release, hash, cancel
  --write-pins FILE        record current input hashes, then exit
  --pins FILE              verify the pinned corpus, emit JSONL on stdout

Set ELECTRON_RUN_AS_NODE=1 and invoke the same script with the packaged Electron executable to measure Electron's V8.`);
        return;
    }
    if (Boolean(values.pins) === Boolean(values['write-pins'])) {
        throw new Error('Supply exactly one of --pins or --write-pins');
    }
    const scenarios = ['compile', 'page-ops', 'release', 'hash', 'cancel'];
    const only = new Set(values.only ?? scenarios);
    for (const scenario of only) {
        if (!scenarios.includes(scenario)) {
            throw new Error(`Unknown benchmark scenario ${scenario}`);
        }
    }
    const sampleCount = parseCount(values.samples, 40);
    const lifecycleCount = parseCount(values['lifecycle-samples'], 6);
    const cancelCount = parseCount(values['cancel-samples'], 15);
    const artifactDir = resolve(values['artifact-dir'] ?? join(root, 'public/wasm'));
    const workDir = mkdtempSync(join(tmpdir(), 'evb-wasm-benchmark-'));
    try {
        await prepareCorpus(workDir);
        const corpus = {
            schemaVersion: 1,
            artifacts: filePins(artifactDir, artifacts),
            fixtures: filePins(workDir, ['page-0.pdf', 'page-1.pdf', 'scan-preview.frame']),
            models: [],
            fonts: [],
        };
        if (values['write-pins']) {
            writeFileSync(values['write-pins'], JSON.stringify(corpus, null, 2) + '\n', { flag: 'wx' });
            return;
        }
        assertCorpus(corpus, JSON.parse(readFileSync(values.pins ?? '', 'utf8')));
        const gitSha = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: root, encoding: 'utf8' }).trim();
        const context = { gitSha, runtime: runtime(), corpus };
        /**
         * @param {string} scenario @param {string} engine @param {string} mode @param {string} variant @param {ISample[]} samples
         */
        const emit = (scenario, engine, mode, variant, samples) => {
            console.log(JSON.stringify(createReceipt(context, { scenario, artifact: `evb-${engine}.wasm`, mode, variant }, samples)));
        };
        /** @param {string} kind @param {string} variant @param {string} engine */
        const trial = (kind, variant, engine) => {
            const file = `evb-${engine}.wasm`;
            const pin = corpus.artifacts.find((item) => item.file === file);
            if (!pin) {
                throw new Error(`Missing corpus entry for ${engine}`);
            }
            return runTrial({
                kind,
                variant,
                path: join(artifactDir, file),
                sha256: pin.sha256,
                workDir,
                requestPath: join(workDir, 'scan-preview.frame'),
            });
        };
        /**
         * @param {string} kind @param {string} engine @param {number} count
         * @param {Array<{variant: string, mode: string}>} variants
         */
        function alternating(kind, engine, count, variants) {
            const groups = variants.map(() => /** @type {ISample[]} */ ([]));
            for (let sample = 0; sample < count; sample += 1) {
                for (let offset = 0; offset < variants.length; offset += 1) {
                    const index = (sample + offset) % variants.length;
                    const group = variants[index];
                    if (group) {
                        groups[index]?.push(trial(kind, group.variant, engine));
                    }
                }
            }
            for (const [index, { mode, variant }] of variants.entries()) {
                emit(kind, engine, mode, variant, groups[index] ?? []);
            }
        }
        if (only.has('compile')) {
            for (const engine of engines) {
                alternating('dedup', engine, 1, [
                    { variant: 'default-cache', mode: 'worker-restart' },
                    { variant: 'cache-disabled', mode: 'worker-restart' },
                ]);
                alternating('compile', engine, sampleCount, [
                    { variant: 'per-worker', mode: 'cold-process' },
                    { variant: 'shared', mode: 'compiled-module-reuse' },
                ]);
            }
        }
        if (only.has('page-ops')) {
            alternating('page-ops', 'pdf-page-ops', lifecycleCount, [
                { variant: 'large', mode: 'worker-restart' },
                { variant: 'small-control', mode: 'cold-process' },
            ]);
        }
        if (only.has('release')) {
            alternating('release', 'pdf-page-ops', lifecycleCount, [
                { variant: 'drop', mode: 'cold-process' },
                { variant: 'hold-control', mode: 'cold-process' },
            ]);
        }
        if (only.has('hash')) {
            const pairs = Array.from({ length: sampleCount }, () => trial('hash', 'sha256', 'pdf-page-ops'));
            emit(
                'hash',
                'pdf-page-ops',
                'cold-process',
                'first-hash',
                pairs.map(([first]) => first),
            );
            emit(
                'hash',
                'pdf-page-ops',
                'warm-process',
                'second-hash',
                pairs.map(([, second]) => second),
            );
        }
        if (only.has('cancel')) {
            alternating('cancel', 'scan-cleanup', cancelCount, [
                { variant: 'control', mode: 'cold-process' },
                { variant: 'decode', mode: 'compiled-module-reuse' },
                { variant: 'analyze', mode: 'compiled-module-reuse' },
            ]);
        }
    } finally {
        rmSync(workDir, { recursive: true, force: true });
    }
}

if (!isMainThread) {
    workerMain();
} else if (process.argv[1] && resolve(process.argv[1]) === scriptPath) {
    try {
        if (process.argv[2] === '--trial') {
            console.log(`EVB_RESULT ${JSON.stringify(await childMain(JSON.parse(process.argv[3] ?? '')))}`);
        } else {
            await main();
        }
    } catch (error) {
        console.error(error);
        process.exitCode = 1;
    }
}
