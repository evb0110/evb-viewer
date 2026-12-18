#!/usr/bin/env node
import { execFileSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { arch, cpus, platform, release, tmpdir, totalmem } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { isMainThread, parentPort, Worker, workerData } from 'node:worker_threads';
import { callWasmTool, fillCheckedWasmCryptoRandom, instantiateWasmTool } from 'evb-pdf-rs';
import { openFile } from 'evb-pdf-rs/node';
import { tsImport } from 'tsx/esm/api';
import { REQUIRED_WEB_WASM_ASSETS } from './wasm-artifacts.mjs';

const scriptUrl = new URL(import.meta.url);
const scriptPath = fileURLToPath(scriptUrl);
const root = fileURLToPath(new URL('..', scriptUrl));
const scriptsTsconfig = process.env.TSX_TSCONFIG_PATH ?? join(root, 'tsconfig.scripts.json');

export const BENCHMARK_WASM_ARTIFACTS = REQUIRED_WEB_WASM_ASSETS.map(({ relativePath }) => basename(relativePath));
export const BENCHMARK_SCENARIOS = ['compile', 'engine', 'viewer'];

const ENGINE_ARTIFACT = 'evb-engine.wasm';
const PDF_READER_ARTIFACT = 'evb-pdf-reader.wasm';
const PDF_TILE_ARTIFACT = 'evb-pdf-tile.wasm';
const PDF_SEARCH_ARTIFACT = 'evb-pdf-search.wasm';
const DJVU_ARTIFACT = 'evb-djvu.wasm';

const PDF_FIXTURE_RELATIVE = 'tests/fixtures/optimize-typeset-photo.pdf';
const DJVU_FIXTURE_RELATIVE = 'tests/fixtures/djvu/sources/color-text-stamps-maps.djvu';
const BENCHMARK_FIXTURES = [PDF_FIXTURE_RELATIVE, DJVU_FIXTURE_RELATIVE];

const mib = 1024 * 1024;
const burstWorkers = 4;

/** @typedef {{file: string, bytes: number, sha256: string}} IFilePin */
/** @typedef {{schemaVersion: number, artifacts: IFilePin[], fixtures: IFilePin[], models: IFilePin[], fonts: IFilePin[]}} ICorpus */
/** @typedef {{metrics: Record<string, number>, details?: unknown}} ISample */
/** @typedef {{kind: string, variant: string, artifactDir: string, artifact: string, workDir: string}} ITrial */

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

/** @param {string} directory @param {string[]} names */
function filePins(directory, names) {
    return names.map((file) => {
        const bytes = readFileSync(join(directory, file));
        return { file, bytes: bytes.length, sha256: createHash('sha256').update(bytes).digest('hex') };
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

/**
 * @param {{gitSha: string, runtime: ReturnType<typeof runtime>, corpus: ICorpus}} context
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

/** @param {string} path */
function compile(path) {
    return new WebAssembly.Module(readFileSync(path));
}

/** @param {number} beforeRss */
function memoryMetrics(beforeRss) {
    const rssBytes = process.memoryUsage.rss();
    return { rssBytes, rssDeltaBytes: rssBytes - beforeRss, peakProcessRssBytes: process.resourceUsage().maxRSS * 1024 };
}

/** @param {Worker} worker */
function nextWorkerMessage(worker) {
    return new Promise((resolvePromise, rejectPromise) => {
        const clear = () => {
            worker.off('message', onMessage).off('error', onError).off('exit', onExit);
        };
        /** @param {unknown} value */
        const onMessage = (value) => {
            clear();
            resolvePromise(value);
        };
        /** @param {Error} error */
        const onError = (error) => {
            clear();
            rejectPromise(error);
        };
        /** @param {number} code */
        const onExit = (code) => onError(new Error(`Benchmark worker exited before its reply (${code})`));
        worker.once('message', onMessage).once('error', onError).once('exit', onExit);
    });
}

/** @param {ITrial} trial @returns {Promise<ISample>} */
async function compileTrial({ artifactDir, artifact, variant }) {
    const path = join(artifactDir, artifact);
    const start = new Int32Array(new SharedArrayBuffer(4));
    const beforeRss = process.memoryUsage.rss();
    const begin = performance.now();
    const beforeCpu = process.cpuUsage();
    const sharedModule = variant === 'shared' ? compile(path) : null;
    const workers = Array.from(
        { length: burstWorkers },
        () => new Worker(scriptUrl, { workerData: { evbBenchmarkWorker: true, path, sharedModule, start } }),
    );
    try {
        await Promise.all(workers.map((worker) => nextWorkerMessage(worker)));
        const replies = workers.map((worker) => nextWorkerMessage(worker));
        Atomics.store(start, 0, 1);
        Atomics.notify(start, 0);
        await Promise.all(replies);
        const wallMs = performance.now() - begin;
        const cpu = process.cpuUsage(beforeCpu);
        return { metrics: { wallMs, cpuMs: (cpu.user + cpu.system) / 1000, ...memoryMetrics(beforeRss), linearHeapBytes: 0 } };
    } finally {
        await Promise.all(workers.map((worker) => worker.terminate()));
    }
}

/**
 * Independent system qpdf validation oracle (D10). Never invokes bundled/WASM qpdf.
 * @param {Uint8Array} pdfBytes @param {string} workDir @param {string} tag
 */
function checkPdfWithSystemQpdf(pdfBytes, workDir, tag) {
    const outPath = join(workDir, `${tag}.pdf`);
    writeFileSync(outPath, pdfBytes);
    try {
        const result = spawnSync('qpdf', ['--check', outPath], { encoding: 'utf8', timeout: 30_000 });
        if (result.error) {
            if (/** @type {NodeJS.ErrnoException} */ (result.error).code === 'ENOENT') {
                return 'unavailable';
            }
            throw result.error;
        }
        if (result.status !== 0) {
            throw new Error(`System qpdf --check failed (${result.status}): ${result.stderr || result.stdout}`);
        }
        return 'passed';
    } finally {
        rmSync(outPath, { force: true });
    }
}

/** @param {string} wasmPath @param {Uint8Array} inputBytes @param {object} job */
function runEngineWasmJob(wasmPath, inputBytes, job) {
    const decoder = new TextDecoder();
    /** @type {Map<string, number>} */
    const handles = new Map();
    /** @type {Map<number, Buffer[]>} */
    const files = new Map();
    let nextHandle = 1;
    /** @type {{memory: WebAssembly.Memory | undefined}} */
    const state = { memory: undefined };
    /** @param {number} ptr @param {number} len */
    const view = (ptr, len) => new Uint8Array(/** @type {WebAssembly.Memory} */ (state.memory).buffer, ptr >>> 0, len >>> 0);
    /** @param {number} ptr @param {number} len */
    const readName = (ptr, len) => decoder.decode(view(ptr, len).slice());
    /** @param {number} index */
    const materialize = (index) => {
        if (index === 0) {
            return inputBytes;
        }
        const chunks = files.get(index);
        if (!chunks) {
            return undefined;
        }
        if (chunks.length !== 1) {
            const merged = Buffer.concat(chunks);
            files.set(index, [merged]);
            return merged;
        }
        return chunks[0];
    };
    const tool = instantiateWasmTool(
        compile(wasmPath),
        { prefix: 'evb_engine', runExport: 'run' },
        {
            env: { evb_now_ms: () => performance.now() },
            evb_host: {
                /** @param {number} ptr @param {number} len */
                evb_host_random_fill: (ptr, len) =>
                    fillCheckedWasmCryptoRandom(() => /** @type {WebAssembly.Memory} */ (state.memory), ptr, len),
                /** @param {number} index */
                evb_host_source_len: (index) => materialize(index)?.byteLength ?? -1,
                /** @param {number} index @param {number} offset @param {number} ptr @param {number} len */
                evb_host_source_read: (index, offset, ptr, len) => {
                    const source = materialize(index);
                    if (!source || offset < 0 || offset + len > source.byteLength) {
                        return -1;
                    }
                    view(ptr, len).set(source.subarray(offset, offset + len));
                    return 0;
                },
                /** @param {number} ptr @param {number} len @param {number} create */
                evb_host_open: (ptr, len, create) => {
                    const key = readName(ptr, len);
                    if (!create) {
                        return handles.get(key) ?? -1;
                    }
                    const index = handles.get(key) ?? nextHandle++;
                    handles.set(key, index);
                    files.set(index, create === 2 ? [Buffer.from(inputBytes)] : []);
                    return index;
                },
                /** @param {number} index @param {number} ptr @param {number} len */
                evb_host_write: (index, ptr, len) => {
                    const chunks = files.get(index);
                    if (!chunks) {
                        return -1;
                    }
                    chunks.push(Buffer.from(view(ptr, len)));
                    return 0;
                },
                /** @param {number} fromPtr @param {number} fromLen @param {number} toPtr @param {number} toLen */
                evb_host_move: (fromPtr, fromLen, toPtr, toLen) => {
                    const from = readName(fromPtr, fromLen);
                    const index = handles.get(from);
                    handles.delete(from);
                    if (toLen === 0) {
                        if (index !== undefined) {
                            files.delete(index);
                        }
                        return 0;
                    }
                    if (index === undefined) {
                        return -1;
                    }
                    const destination = readName(toPtr, toLen);
                    const previous = handles.get(destination);
                    if (previous !== undefined) {
                        files.delete(previous);
                    }
                    handles.set(destination, index);
                    return 0;
                },
                evb_host_progress: () => undefined,
            },
        },
    );
    if (!tool) {
        throw new Error(`Unable to admit evb-engine WASM exports from ${wasmPath}`);
    }
    state.memory = tool.memory;
    const requestBytes = new TextEncoder().encode(JSON.stringify({ inputs: ['0'], scratch: 'bench', job, cores: 1 }));
    const outcome = callWasmTool(tool, { label: 'evb-engine', maxRequestBytes: 64 * mib, maxOutputBytes: 128 * mib }, requestBytes);
    if (outcome.status !== 'succeeded') {
        throw new Error(`evb-engine failed (${outcome.error.code}): ${outcome.error.message}`);
    }
    const event = JSON.parse(decoder.decode(outcome.output));
    if (event.type !== 'result') {
        throw new Error(`evb-engine returned ${event.type}: ${event.message ?? 'unexpected event'}`);
    }
    const outputKey = event.result.output;
    const outputBytes = outputKey === null ? null : (materialize(handles.get(outputKey) ?? -1) ?? null);
    return { report: event.result.report, outputBytes, linearHeapBytes: state.memory.buffer.byteLength };
}

/** @param {ITrial} trial @returns {ISample} */
function engineTrial({ artifactDir, artifact, variant, workDir }) {
    const fixturePath = join(root, variant === 'djvu-to-pdf' ? DJVU_FIXTURE_RELATIVE : PDF_FIXTURE_RELATIVE);
    const inputBytes = readFileSync(fixturePath);
    const job =
        variant === 'djvu-to-pdf'
            ? { kind: 'djvu-to-pdf', options: { pdfStrategy: 'auto' } }
            : { kind: 'optimize', options: { preset: 'balancedScanned' } };
    const beforeRss = process.memoryUsage.rss();
    const beforeCpu = process.cpuUsage();
    const started = performance.now();
    const { report, outputBytes, linearHeapBytes } = runEngineWasmJob(join(artifactDir, artifact), inputBytes, job);
    const wallMs = performance.now() - started;
    const cpu = process.cpuUsage(beforeCpu);
    if (!outputBytes || outputBytes.byteLength === 0) {
        throw new Error(`evb-engine ${variant} produced no PDF output`);
    }
    if (variant === 'optimize-pdf' && (report.outcome !== 'ready' || outputBytes.byteLength >= inputBytes.byteLength)) {
        throw new Error(`Unexpected optimize-pdf outcome: ${report.outcome} (${outputBytes.byteLength} vs ${inputBytes.byteLength})`);
    }
    if (variant === 'djvu-to-pdf' && !(report.pageCount >= 1)) {
        throw new Error(`Unexpected djvu-to-pdf page count: ${report.pageCount}`);
    }
    const qpdfOracle = checkPdfWithSystemQpdf(outputBytes, workDir, `engine-${variant}`);
    return {
        metrics: {
            wallMs,
            cpuMs: (cpu.user + cpu.system) / 1000,
            outputBytes: outputBytes.byteLength,
            linearHeapBytes,
            ...memoryMetrics(beforeRss),
        },
        details: { report, qpdfOracle },
    };
}

/** @param {ITrial} trial @returns {Promise<ISample>} */
async function viewerTrial({ artifactDir, variant }) {
    if (variant === 'pdf-viewer') {
        const beforeRss = process.memoryUsage.rss();
        const beforeCpu = process.cpuUsage();
        const started = performance.now();
        const doc = await openFile(join(root, PDF_FIXTURE_RELATIVE), {
            readerWasm: join(artifactDir, PDF_READER_ARTIFACT),
            tileWasm: join(artifactDir, PDF_TILE_ARTIFACT),
        });
        try {
            const opened = performance.now();
            const page = await doc.getPage(1);
            const text = await page.getTextContent();
            const extracted = performance.now();
            const rendered = await page.renderToRGBA({ viewport: page.getViewport({ scale: 1 }) });
            const wallMs = performance.now() - started;
            const cpu = process.cpuUsage(beforeCpu);
            if (doc.numPages < 1 || text.items.length === 0 || rendered.data.byteLength !== rendered.width * rendered.height * 4) {
                throw new Error('D9 PDF viewer produced incomplete output');
            }
            return {
                metrics: {
                    wallMs,
                    openMs: opened - started,
                    textMs: extracted - opened,
                    renderMs: started + wallMs - extracted,
                    cpuMs: (cpu.user + cpu.system) / 1000,
                    outputBytes: rendered.data.byteLength,
                    ...memoryMetrics(beforeRss),
                },
                details: { numPages: doc.numPages, textItems: text.items.length, width: rendered.width, height: rendered.height },
            };
        } finally {
            await doc.loadingTask.destroy();
        }
    }
    if (variant === 'djvu-viewer') {
        const { createDjvuEngine } = await tsImport('../packages/djvu-core/djvuEngine.ts', {
            parentURL: import.meta.url,
            tsconfig: scriptsTsconfig,
        });
        const djvuBytes = readFileSync(join(root, DJVU_FIXTURE_RELATIVE));
        const djvuModule = compile(join(artifactDir, DJVU_ARTIFACT));
        const engine = createDjvuEngine({ loadEngine: async () => djvuModule });
        const beforeRss = process.memoryUsage.rss();
        const beforeCpu = process.cpuUsage();
        const started = performance.now();
        const doc = await engine.openDocument({ initBytes: djvuBytes });
        try {
            const info = await doc.getDocInfo();
            const rendered = await doc.renderPage(1, { pixelFormat: 'rgb' });
            const wallMs = performance.now() - started;
            const cpu = process.cpuUsage(beforeCpu);
            const linearHeapBytes = engine.getHeapBytes();
            if (info.pageCount < 1 || !rendered.present || rendered.bytes.byteLength !== rendered.width * rendered.height * 3) {
                throw new Error('D9 DjVu viewer produced incomplete output');
            }
            return {
                metrics: {
                    wallMs,
                    cpuMs: (cpu.user + cpu.system) / 1000,
                    outputBytes: rendered.bytes.byteLength,
                    linearHeapBytes,
                    ...memoryMetrics(beforeRss),
                },
                details: { pageCount: info.pageCount, width: rendered.width, height: rendered.height },
            };
        } finally {
            doc.close();
            engine.dispose();
        }
    }
    if (variant === 'pdf-search') {
        const searchWire = await tsImport('../packages/contracts/searchIndexWire.ts', {
            parentURL: import.meta.url,
            tsconfig: scriptsTsconfig,
        });
        const doc = await openFile(join(root, PDF_FIXTURE_RELATIVE), {
            readerWasm: join(artifactDir, PDF_READER_ARTIFACT),
            tileWasm: join(artifactDir, PDF_TILE_ARTIFACT),
        });
        let pageText = '';
        try {
            const text = await (await doc.getPage(1)).getTextContent();
            pageText = text.items.map((item) => ('str' in item ? item.str : '')).join(' ');
        } finally {
            await doc.loadingTask.destroy();
        }
        const tool = instantiateWasmTool(compile(join(artifactDir, PDF_SEARCH_ARTIFACT)), {
            prefix: searchWire.PDF_SEARCH_WASM_EXPORT_PREFIX,
            runExport: 'run',
        });
        if (!tool) {
            throw new Error('Unable to admit evb-pdf-search WASM exports');
        }
        const limits = {
            label: 'evb-pdf-search',
            maxRequestBytes: searchWire.PDF_SEARCH_WASM_MAX_REQUEST_BYTES,
            maxOutputBytes: searchWire.PDF_SEARCH_WASM_MAX_OUTPUT_BYTES,
        };
        const pagesPayload = searchWire.encodePdfSearchPagesPayload([{ pageNumber: 1, text: pageText }]);
        const beforeRss = process.memoryUsage.rss();
        const beforeCpu = process.cpuUsage();
        const started = performance.now();
        const indexed = callWasmTool(
            tool,
            limits,
            searchWire.encodePdfSearchWasmRequest(
                {
                    op: 'index',
                    documentRevision: 'bench',
                    pageCount: 1,
                    maxPageTextBytes: searchWire.SEARCH_INDEX_TEXT_BUDGET.maxPageTextBytes,
                    maxTotalTextBytes: searchWire.SEARCH_INDEX_TEXT_BUDGET.maxTotalTextBytes,
                },
                pagesPayload,
            ),
        );
        if (indexed.status !== 'succeeded') {
            throw new Error(`evb-pdf-search index failed: ${indexed.error.message}`);
        }
        const { indexBytes } = searchWire.decodePdfSearchIndexWasmOutput(indexed.output);
        const afterIndex = performance.now();
        const searched = callWasmTool(
            tool,
            limits,
            searchWire.encodePdfSearchWasmRequest(
                {
                    op: 'search',
                    documentRevision: 'bench',
                    query: 'visible',
                    limit: 20,
                    contextChars: 24,
                    matchCase: false,
                    wholeWord: false,
                    useRegex: false,
                },
                indexBytes,
            ),
        );
        const wallMs = performance.now() - started;
        const cpu = process.cpuUsage(beforeCpu);
        if (searched.status !== 'succeeded') {
            throw new Error(`evb-pdf-search query failed: ${searched.error.message}`);
        }
        const response = searchWire.decodePdfSearchJsonOutput(searched.output);
        if (!Array.isArray(response.results) || response.results.length === 0) {
            throw new Error('D9 PDF search returned no matches on the typeset fixture');
        }
        return {
            metrics: {
                wallMs,
                indexMs: afterIndex - started,
                searchMs: started + wallMs - afterIndex,
                cpuMs: (cpu.user + cpu.system) / 1000,
                indexBytes: indexBytes.byteLength,
                linearHeapBytes: tool.memory.buffer.byteLength,
                ...memoryMetrics(beforeRss),
            },
            details: { matches: response.results.length },
        };
    }
    throw new Error(`Unknown viewer variant ${variant}`);
}

/** @param {ITrial} trial */
function runTrial(trial) {
    const env = { ...process.env };
    delete env.NODE_OPTIONS;
    const child = spawnSync(process.execPath, [scriptPath, '--trial', JSON.stringify(trial)], {
        env,
        encoding: 'utf8',
        maxBuffer: 16 * mib,
        timeout: 120_000,
    });
    if (child.error || child.status !== 0) {
        throw new Error(`${trial.kind}/${trial.variant} (${trial.artifact}) failed: ${child.error ?? child.stderr ?? child.signal}`);
    }
    const match = /^EVB_RESULT (.*)$/m.exec(child.stdout);
    if (!match?.[1]) {
        throw new Error(`Missing child result for ${trial.kind}/${trial.variant} (${trial.artifact})`);
    }
    return JSON.parse(match[1]);
}

/** @param {ITrial} trial */
async function childMain(trial) {
    switch (trial.kind) {
        case 'compile':
            return compileTrial(trial);
        case 'engine':
            return engineTrial(trial);
        case 'viewer':
            return viewerTrial(trial);
        default:
            throw new Error(`Unknown trial ${trial.kind}`);
    }
}

function workerMain() {
    const port = parentPort;
    if (!port) {
        throw new Error('Benchmark worker requires a parent port');
    }
    let module = workerData.sharedModule;
    const { path, start } = /** @type {{path: string, start: Int32Array}} */ (workerData);
    port.postMessage('ready');
    Atomics.wait(start, 0, 0, 30_000);
    if (Atomics.load(start, 0) === 1) {
        module ??= compile(path);
        port.postMessage(WebAssembly.Module.exports(module).length);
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
            artifact: { type: 'string', multiple: true },
            pins: { type: 'string' },
            'write-pins': { type: 'string' },
            samples: { type: 'string' },
            only: { type: 'string', multiple: true },
            help: { type: 'boolean' },
        },
    });
    if (values.help) {
        console.log(`Usage: node scripts/benchmark-wasm-engines.mjs (--pins FILE | --write-pins FILE)
  --artifact-dir DIR        staged six-artifact WASM directory (default public/wasm)
  --artifact FILE           repeatable artifact filter for compile (default all six artifacts)
  --samples N               timing repetitions per variant (default 40)
  --only SCENARIO           repeatable: compile, engine, viewer
  --write-pins FILE         record current input hashes, then exit
  --pins FILE               verify the pinned corpus, emit JSONL on stdout

Set ELECTRON_RUN_AS_NODE=1 and invoke the same script with the packaged Electron executable to measure Electron's V8.`);
        return;
    }
    if (Boolean(values.pins) === Boolean(values['write-pins'])) {
        throw new Error('Supply exactly one of --pins or --write-pins');
    }
    const only = new Set(values.only ?? BENCHMARK_SCENARIOS);
    for (const scenario of only) {
        if (!BENCHMARK_SCENARIOS.includes(scenario)) {
            throw new Error(`Unknown benchmark scenario ${scenario}`);
        }
    }
    const compileArtifacts = values.artifact ?? BENCHMARK_WASM_ARTIFACTS;
    for (const artifact of compileArtifacts) {
        if (!BENCHMARK_WASM_ARTIFACTS.includes(artifact)) {
            throw new Error(`Unknown WASM artifact ${artifact}`);
        }
    }
    const sampleCount = parseCount(values.samples, 40);
    const artifactDir = resolve(values['artifact-dir'] ?? join(root, 'public/wasm'));
    const workDir = mkdtempSync(join(tmpdir(), 'evb-wasm-benchmark-'));
    try {
        const corpus = {
            schemaVersion: 1,
            artifacts: filePins(artifactDir, BENCHMARK_WASM_ARTIFACTS),
            fixtures: filePins(root, BENCHMARK_FIXTURES),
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
         * @param {string} kind @param {string} artifact @param {number} count
         * @param {Array<{variant: string, mode: string}>} variants
         */
        function alternating(kind, artifact, count, variants) {
            const groups = variants.map(() => /** @type {ISample[]} */ ([]));
            for (let sample = 0; sample < count; sample += 1) {
                for (let offset = 0; offset < variants.length; offset += 1) {
                    const index = (sample + offset) % variants.length;
                    const group = variants[index];
                    if (group) {
                        groups[index]?.push(runTrial({ kind, variant: group.variant, artifactDir, artifact, workDir }));
                    }
                }
            }
            for (const [index, { mode, variant }] of variants.entries()) {
                console.log(JSON.stringify(createReceipt(context, { scenario: kind, artifact, mode, variant }, groups[index] ?? [])));
            }
        }
        if (only.has('compile')) {
            for (const artifact of compileArtifacts) {
                alternating('compile', artifact, sampleCount, [
                    { variant: 'per-worker', mode: 'cold-process' },
                    { variant: 'shared', mode: 'compiled-module-reuse' },
                ]);
            }
        }
        if (only.has('engine')) {
            alternating('engine', ENGINE_ARTIFACT, sampleCount, [
                { variant: 'optimize-pdf', mode: 'cold-process' },
                { variant: 'djvu-to-pdf', mode: 'cold-process' },
            ]);
        }
        if (only.has('viewer')) {
            for (const { artifact, variant } of [
                { artifact: PDF_READER_ARTIFACT, variant: 'pdf-viewer' },
                { artifact: DJVU_ARTIFACT, variant: 'djvu-viewer' },
                { artifact: PDF_SEARCH_ARTIFACT, variant: 'pdf-search' },
            ]) {
                alternating('viewer', artifact, sampleCount, [{ variant, mode: 'cold-process' }]);
            }
        }
    } finally {
        rmSync(workDir, { recursive: true, force: true });
    }
}

if (!isMainThread && workerData?.evbBenchmarkWorker) {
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
