#!/usr/bin/env node
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
    closeSync,
    mkdtempSync,
    openSync,
    readFileSync,
    readSync,
    rmSync,
    statSync,
    truncateSync,
    writeFileSync,
    writeSync,
} from 'node:fs';
import { arch, cpus, platform, release, tmpdir, totalmem } from 'node:os';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { build } from 'esbuild';
import { WORKER_BUNDLES_BY_ID } from '../packages/electron-worker-bundles/electronWorkerBundles.js';
import { createReceipt } from './benchmark-wasm-engines.mjs';

const root = fileURLToPath(new URL('..', import.meta.url));
const worker = WORKER_BUNDLES_BY_ID['pdf-page-ops'];
const wasmFile = 'evb-pdf-page-ops.wasm';
const { values } = parseArgs({
    options: {
        baseline: { type: 'string' },
        'artifact-dir': { type: 'string' },
        pairs: { type: 'string' },
        help: { type: 'boolean' },
    },
});
if (values.help) {
    console.log(
        'Usage: ELECTRON_RUN_AS_NODE=1 electron scripts/benchmark-wasm-telemetry.mjs --baseline REV [--artifact-dir DIR] [--pairs 40]',
    );
    process.exit(0);
}
const pairCount = Number(values.pairs ?? 40);
if (!values.baseline || !Number.isSafeInteger(pairCount) || pairCount < 1 || pairCount > 200) {
    throw new Error('Provide the pre-telemetry baseline and a pair count between 1 and 200');
}
const git = (/** @type {string[]} */ args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trimEnd();
const baseline = git(['rev-parse', '--verify', `${values.baseline}^{commit}`]);
const gitSha = git(['rev-parse', 'HEAD']);
const digest = (/** @type {Uint8Array} */ bytes) => createHash('sha256').update(bytes).digest('hex');
const wasmPath = resolve(values['artifact-dir'] ?? join(root, 'public/wasm'), wasmFile);
const workDir = mkdtempSync(join(tmpdir(), 'evb-wasm-telemetry-'));

/** The same unreferenced-stream/xref fixture used by the >2 GiB PageOps acceptance workload. */
function sparsePdf(/** @type {string} */ path, /** @type {number} */ payloadBytes) {
    const header = '%PDF-1.7\n%\xE2\xE3\xCF\xD3\n';
    const objects = [
        '<< /Type /Catalog /Pages 2 0 R >>',
        '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
        '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>',
        `<< /Length ${payloadBytes} >>\nstream\n`,
    ];
    let prefix = header;
    const offsets = ['0000000000 65535 f \n'];
    for (const [index, object] of objects.entries()) {
        offsets.push(`${String(prefix.length).padStart(10, '0')} 00000 n \n`);
        prefix += `${index + 1} 0 obj\n${object}${index < 3 ? '\nendobj\n' : ''}`;
    }
    const suffix = ' \nendstream\nendobj\n';
    const suffixAt = prefix.length + payloadBytes - 1;
    const xrefAt = suffixAt + suffix.length;
    const tail = Buffer.from(
        `${suffix}xref\n0 5\n${offsets.join('')}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n${xrefAt}\n%%EOF\n`,
        'latin1',
    );
    const head = Buffer.from(prefix, 'latin1');
    const file = openSync(path, 'w');
    try {
        writeSync(file, head, 0, head.length, 0);
        writeSync(file, tail, 0, tail.length, suffixAt);
    } finally {
        closeSync(file);
    }
    const { size, blocks } = statSync(path);
    if (size !== suffixAt + tail.length || blocks * 512 > 64 * 1024) {
        throw new Error('Benchmark fixture is not sparse or its logical size differs');
    }
    return { size, pin: { bytes: size, sha256: digest(Buffer.concat([head, tail])), hashScope: 'written extents' } };
}

/** @param {'baseline' | 'instrumented'} variant */
async function bundle(variant) {
    const output = join(workDir, variant);
    const telemetryExport =
        variant === 'instrumented' ? "export {wasmJobTelemetryRing} from './packages/wasm-runtime/wasmJobTelemetry.ts';" : '';
    const changedSources = new Set(git(['diff', '--name-only', baseline, '--', 'electron', 'packages']).split('\n'));
    /** @type {import('esbuild').BuildOptions} */
    const common = {
        bundle: true,
        platform: 'node',
        format: 'esm',
        tsconfig: join(root, 'tsconfig.base.json'),
        plugins:
            variant === 'instrumented'
                ? []
                : [
                      {
                          name: 'pinned-pre-telemetry-sources',
                          setup(builder) {
                              builder.onLoad({ filter: new RegExp('[.]ts$') }, ({ path }) => {
                                  const file = relative(root, path);
                                  return changedSources.has(file)
                                      ? {
                                            contents: git(['show', `${baseline}:${file}`]),
                                            loader: 'ts',
                                            resolveDir: dirname(path),
                                        }
                                      : undefined;
                              });
                          },
                      },
                  ],
    };
    await build({
        ...common,
        stdin: {
            resolveDir: root,
            contents: `export {runDesktopPageOpsWasm, shutdownPdfPageOpsWorkers} from './electron/native-tools/pdfPageOpsWorkerClient.ts'; ${telemetryExport}`,
        },
        outfile: join(output, 'client.mjs'),
    });
    await build({ ...common, entryPoints: [join(root, worker.entryPoint)], outfile: join(output, worker.fileName) });
    writeFileSync(join(output, 'package.json'), '{"type":"module"}\n');
    return import(pathToFileURL(join(output, 'client.mjs')).href);
}

/** @param {string} path @param {number} offset @param {number} length */
function readAppend(path, offset, length) {
    const file = openSync(path, 'r');
    try {
        const bytes = Buffer.alloc(length);
        if (readSync(file, bytes, 0, length, offset) !== length) {
            throw new Error('Short append witness read');
        }
        return bytes;
    } finally {
        closeSync(file);
    }
}

try {
    const variants = /** @type {const} */ (['baseline', 'instrumented']);
    const clients = { baseline: await bundle('baseline'), instrumented: await bundle('instrumented') };
    const corpus = {
        schemaVersion: 1,
        artifacts: [{ file: wasmFile, bytes: statSync(wasmPath).size, sha256: digest(readFileSync(wasmPath)) }],
        fixtures: /** @type {Array<{file: string, bytes: number, sha256: string, hashScope: string}>} */ ([]),
        fonts: [],
        models: [],
    };
    const runtime = {
        os: platform(),
        osRelease: release(),
        arch: arch(),
        cpu: cpus()[0]?.model,
        logicalCpus: cpus().length,
        hostMemoryBytes: totalmem(),
        node: process.versions.node,
        electron: process.versions['electron'] ?? null,
        chrome: process.versions['chrome'] ?? null,
        v8: process.versions.v8,
    };
    const mutationSet = {
        notes: [
            {
                author: 'benchmark',
                color: '#ffff00',
                createdAt: 1,
                markerRect: { left: 0.1, top: 0.1, width: 0.1, height: 0.1 },
                open: false,
                pageIndex: 0,
                stableKey: 'pw-02b-benchmark-note',
                text: 'PW-02b benchmark append',
            },
        ],
    };
    const mutations = join(workDir, 'mutation.json');
    writeFileSync(mutations, JSON.stringify(mutationSet));
    const modifiedAt = 'D:20260829120000Z';
    /**
     * The pinned pre-telemetry client takes the retired argv; HEAD takes the
     * typed request. Both write the same identity bindings file.
     * @param {typeof variants[number]} variant @param {string[]} legacyArgs @param {object} request @param {string} [bindingsPath]
     */
    async function runVariant(variant, legacyArgs, request, bindingsPath) {
        if (variant === 'baseline') {
            return clients.baseline.runDesktopPageOpsWasm(wasmPath, legacyArgs);
        }
        const data = await clients.instrumented.runDesktopPageOpsWasm(wasmPath, request);
        if (bindingsPath !== undefined) {
            writeFileSync(bindingsPath, JSON.stringify(data.report));
        }
        return { exitCode: 0, stdout: '', stderr: '' };
    }
    try {
        for (const [fixture, payloadBytes] of /** @type {const} */ ([
            ['small', 1],
            ['sparse-over-2gib', 2_200_000_000],
        ])) {
            const input = join(workDir, `${fixture}.pdf`);
            const bindings = join(workDir, 'bindings.json');
            const { size, pin } = sparsePdf(input, payloadBytes);
            corpus.fixtures.push({ file: `${fixture}.pdf`, ...pin });
            const args = [
                'save-mutations',
                '--input',
                input,
                '--output',
                input,
                '--mutations-file',
                mutations,
                '--identity-bindings-file',
                bindings,
                '--modified-at',
                modifiedAt,
                '--append',
                '--append-in-place',
            ];
            const jobsPerSample = 16;
            /** @type {string | undefined} */
            let expectedSink;
            /** @type {string | undefined} */
            let expectedIo;
            /** @param {typeof variants[number]} variant */
            async function sample(variant) {
                const client = clients[variant];
                let time = 0;
                for (let job = 0; job < jobsPerSample; job += 1) {
                    // Restore the pre-append extent before timing, and check sink bytes after timing.
                    truncateSync(input, size);
                    truncateSync(bindings, 0);
                    const started = performance.now();
                    const result = await runVariant(
                        variant,
                        args,
                        {
                            kind: 'saveMutations',
                            inputPath: input,
                            outputPath: input,
                            mutations: mutationSet,
                            modifiedAt,
                            mode: 'in-place',
                        },
                        bindings,
                    );
                    time += performance.now() - started;
                    const appended = statSync(input).size - size;
                    if (result.exitCode !== 0 || appended <= 0 || appended > 64 * 1024) {
                        throw new Error(`Expected a bounded successful append: ${result.exitCode}, ${appended} bytes`);
                    }
                    const bindingBytes = readFileSync(bindings);
                    const appendText = readAppend(input, size, appended).toString('latin1');
                    // PDF saves mint a random 16-byte trailer ID. Keep its shape and compare every other byte.
                    const normalized = appendText.replace(
                        /(?<=trailer\n<<[^\n]*)\/ID\[<[0-9A-F]{32}><[0-9A-F]{32}>\]/u,
                        '/ID[<00000000000000000000000000000000><00000000000000000000000000000000>]',
                    );
                    if (normalized === appendText) {
                        throw new Error('Incremental PDF output did not include a fresh trailer ID');
                    }
                    const actual = JSON.stringify({
                        appended,
                        normalizedAppendDigest: digest(Buffer.from(normalized, 'latin1')),
                        bindingBytes: bindingBytes.length,
                        bindingDigest: digest(bindingBytes),
                        stdout: result.stdout,
                        stderr: result.stderr,
                    });
                    expectedSink ??= actual;
                    if (expectedSink !== actual) {
                        throw new Error(`Production sink differs for ${fixture}/${variant}`);
                    }
                }
                if (variant === 'instrumented') {
                    const records = client.wasmJobTelemetryRing.snapshot();
                    if (records.length !== jobsPerSample) {
                        throw new Error('Did not collect a complete warmed sample');
                    }
                    for (const record of records) {
                        const io = JSON.stringify(record.io);
                        expectedIo ??= io;
                        if (
                            record.outcome !== 'ok' ||
                            record.io?.hostReadCalls <= 0 ||
                            record.io?.hostWriteCalls <= 0 ||
                            !record.io ||
                            expectedIo !== io ||
                            record.phases.compileReadyMs !== 0
                        ) {
                            throw new Error('Instrumented request changed outcome or I/O shape, or missed its warmed lane');
                        }
                    }
                    client.wasmJobTelemetryRing.clear();
                }
                return time / jobsPerSample;
            }

            writeFileSync(bindings, '');
            // Prime compilation, binding, worker transport, and the file cache before pairing.
            for (const variant of variants) {
                await runVariant(variant, ['page-geometry', '--input', input, '--page', '1'], {
                    kind: 'pageGeometry',
                    inputPath: input,
                    pageNumber: 1,
                });
                clients[variant].wasmJobTelemetryRing?.clear();
                await sample(variant);
            }
            const samples = [];
            for (let index = 0; index < pairCount; index += 1) {
                const first = index % 2 ? 'instrumented' : 'baseline';
                const second = first === 'baseline' ? 'instrumented' : 'baseline';
                const firstWallMs = await sample(first);
                const secondWallMs = await sample(second);
                const off = first === 'baseline' ? firstWallMs : secondWallMs;
                const on = first === 'instrumented' ? firstWallMs : secondWallMs;
                samples.push({
                    metrics: { baselineWallMs: off, instrumentedWallMs: on, overheadPercent: (100 * (on - off)) / off },
                    details: { first },
                });
            }
            const receipt = createReceipt(
                { gitSha, runtime, corpus },
                {
                    scenario: 'page-ops-telemetry-overhead',
                    mode: 'warm-worker-paired',
                    variant: fixture,
                    artifact: wasmFile,
                },
                samples,
            );
            const overhead = receipt.metrics.overheadPercent;
            if (!overhead) {
                throw new Error('Missing paired overhead statistic');
            }
            const gate = { medianLimitPercent: 1, passed: overhead.p50 < 1 };
            if (!gate.passed) {
                process.exitCode = 1;
            }
            console.log(
                JSON.stringify({
                    ...receipt,
                    baseline,
                    jobsPerSample,
                    gate,
                    sink: JSON.parse(expectedSink ?? '{}'),
                    instrumentedIo: JSON.parse(expectedIo ?? 'null'),
                }),
            );
        }
    } finally {
        await Promise.all(Object.values(clients).map((client) => client.shutdownPdfPageOpsWorkers()));
    }
} finally {
    rmSync(workDir, { recursive: true, force: true });
}
