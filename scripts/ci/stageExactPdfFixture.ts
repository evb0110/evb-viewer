import { BROWSER_QPDF_ENGINE_WASM_SHA256 } from '@contracts/browserQpdfEngine';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { fsyncFile } from '@electron/utils/fsyncPath';
import {
    executeDesktopQpdfCommand,
    loadQpdfModuleFactory,
    loadQpdfWasmModule,
    resolveDesktopQpdfMjsPath,
    resolveDesktopQpdfWasmPath,
    type IDesktopQpdfResult,
    type TQpdfEmscriptenFactory,
} from '@node-runtime/qpdfWasmRunner';
import { createHash, randomUUID } from 'node:crypto';
import { constants as fsConstants, createReadStream, createWriteStream, existsSync, readFileSync } from 'node:fs';
import { copyFile, mkdir, rename, stat, unlink } from 'node:fs/promises';
import { Transform } from 'node:stream';
import { pipeline } from 'node:stream/promises';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Worker } from 'node:worker_threads';
import * as v from 'valibot';

export type TExactPdfFixtureCopyMode = 'clone' | 'stream';

export interface IExactPdfFixtureIdentity {
    bytes: number;
    pages: number;
    sha256: string;
}

export interface IExactPdfFixtureExpectation extends IExactPdfFixtureIdentity {
    profile: string;
}

export interface IExactPdfFixtureStageResult {
    copyMode: TExactPdfFixtureCopyMode;
    sourceIdentity: IExactPdfFixtureIdentity;
    sourcePath: string;
    stagedIdentity: IExactPdfFixtureIdentity;
    stagedPath: string;
}

type TCopyFileImplementation = (sourcePath: string, targetPath: string, mode?: number) => Promise<void>;

type TStreamCopyImplementation = (sourcePath: string, targetPath: string, signal?: AbortSignal) => Promise<void>;

type TSyncFileImplementation = (path: string) => Promise<void>;

export interface IExactPdfCopyOptions {
    copyFileImpl?: TCopyFileImplementation;
    maxBytes?: number;
    mode?: 'auto' | TExactPdfFixtureCopyMode;
    signal?: AbortSignal;
    streamCopyImpl?: TStreamCopyImplementation;
    syncFileImpl?: TSyncFileImplementation;
}

export interface IExactPdfIdentityOptions {
    maxBytes?: number;
    signal?: AbortSignal;
    timeoutMs?: number;
}

export interface IStageExactPdfFixtureOptions extends IExactPdfIdentityOptions, IExactPdfCopyOptions {
    expectedIdentity: IExactPdfFixtureIdentity;
    outputPath: string;
    sourcePath: string;
}

/**
 * Exact-fixture identities live in a machine-local manifest, never in git:
 * the fixtures are private documents and their hashes would identify them.
 * Hosted CI does not run the exact-fixture lane, so each local run selects a
 * profile explicitly and the manifest stays next to the fixture it describes.
 */
export const EXACT_PDF_FIXTURE_MANIFEST_ENV = 'EVB_EXACT_FIXTURE_MANIFEST';
const DEFAULT_EXACT_PDF_FIXTURE_MANIFEST_PATH = join(homedir(), '.config', 'evb-viewer', 'exact-pdf-fixtures.json');

const exactPdfFixtureManifestSchema = v.object({
    profiles: v.record(
        v.string(),
        v.object({
            bytes: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
            pages: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
            sha256: v.pipe(v.string(), v.regex(/^[0-9a-f]{64}$/u)),
        }),
    ),
});

function readExactPdfFixtureManifest(env: NodeJS.ProcessEnv) {
    const manifestPath = env[EXACT_PDF_FIXTURE_MANIFEST_ENV]?.trim() || DEFAULT_EXACT_PDF_FIXTURE_MANIFEST_PATH;
    let raw: unknown;
    try {
        raw = JSON.parse(readFileSync(manifestPath, 'utf8'));
    } catch (error) {
        throw new Error(
            `Exact fixture manifest ${manifestPath} is unreadable. Set ${EXACT_PDF_FIXTURE_MANIFEST_ENV} ` +
                'to a machine-local JSON file of the form {"profiles": {"<name>": {"bytes", "pages", "sha256"}}}',
            { cause: error },
        );
    }
    return v.parse(exactPdfFixtureManifestSchema, raw).profiles;
}

/** Resolve one named profile from the machine-local exact-fixture manifest. */
export function loadExactPdfFixtureProfile(profile: string, env: NodeJS.ProcessEnv = process.env): IExactPdfFixtureExpectation {
    const profiles = readExactPdfFixtureManifest(env);
    const identity = profiles[profile];
    if (identity === undefined) {
        throw new Error(`Unknown exact fixture profile '${profile}'. Expected one of ${Object.keys(profiles).join(', ')}`);
    }
    return { ...identity, profile };
}

const EXACT_FIXTURE_OPT_IN_REQUIRED = 'EXACT_FIXTURE_OPT_IN_REQUIRED';

const DEFAULT_MAX_BYTES = 2_500_000_000;
const DEFAULT_TIMEOUT_MS = 15 * 60_000;
const CLONE_UNSUPPORTED_CODES = new Set(['EINVAL', 'ENOSYS', 'ENOTSUP', 'EOPNOTSUPP', 'EXDEV']);

function asPositiveInteger(value: string, label: string) {
    const parsed = Number(value);
    if (!Number.isSafeInteger(parsed) || parsed <= 0) {
        throw new Error(`${label} must be a positive integer: ${value}`);
    }
    return parsed;
}

function parseErrnoCode(error: unknown) {
    if (!error || typeof error !== 'object') {
        return undefined;
    }
    const code = (error as { code?: unknown }).code;
    return typeof code === 'string' ? code : undefined;
}

function isCloneUnsupportedError(error: unknown) {
    return CLONE_UNSUPPORTED_CODES.has(parseErrnoCode(error) ?? '');
}

function formatIdentity(identity: IExactPdfFixtureIdentity) {
    return `bytes=${identity.bytes}, pages=${identity.pages}, sha256=${identity.sha256}`;
}

function throwIfAborted(signal?: AbortSignal) {
    if (!signal?.aborted) {
        return;
    }
    const reason: unknown = signal.reason;
    throw reason instanceof Error ? reason : new Error('Exact fixture operation was aborted');
}

function abortError(signal: AbortSignal) {
    const reason: unknown = signal.reason;
    return reason instanceof Error ? reason : new Error('Exact fixture operation was aborted');
}

function assertMaxBytes(maxBytes: number) {
    if (!Number.isSafeInteger(maxBytes) || maxBytes <= 0) {
        throw new Error(`Maximum fixture size must be a positive integer: ${maxBytes}`);
    }
}

async function raceWithAbort<T>(operation: Promise<T>, signal?: AbortSignal): Promise<T> {
    if (!signal) {
        return operation;
    }
    throwIfAborted(signal);
    return new Promise<T>((resolvePromise, rejectPromise) => {
        let settled = false;
        const cleanup = () => {
            signal.removeEventListener('abort', onAbort);
        };
        const resolve = (value: T) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            resolvePromise(value);
        };
        const rejectOperation = (error: unknown) => {
            if (settled) {
                return;
            }
            settled = true;
            cleanup();
            rejectPromise(error);
        };
        const onAbort = () => rejectOperation(abortError(signal));
        signal.addEventListener('abort', onAbort, { once: true });
        operation.then(resolve, rejectOperation);
        if (signal.aborted) {
            onAbort();
        }
    });
}

function createStageAbortController(timeoutMs: number, parentSignal?: AbortSignal) {
    assertTimeout(timeoutMs);
    const controller = new AbortController();
    const onParentAbort = () => controller.abort(parentSignal?.reason);
    parentSignal?.addEventListener('abort', onParentAbort, { once: true });
    const timer = setTimeout(() => {
        controller.abort(new Error(`Exact fixture staging exceeded ${timeoutMs}ms`));
    }, timeoutMs);
    if (parentSignal?.aborted) {
        onParentAbort();
    }
    return {
        signal: controller.signal,
        dispose: () => {
            clearTimeout(timer);
            parentSignal?.removeEventListener('abort', onParentAbort);
        },
    };
}

export function validateExactPdfFixtureIdentity(actual: IExactPdfFixtureIdentity, expected: IExactPdfFixtureIdentity) {
    const identityKeys: Array<keyof IExactPdfFixtureIdentity> = ['bytes', 'pages', 'sha256'];
    const mismatches = identityKeys
        .filter((key) => actual[key] !== expected[key])
        .map((key) => `${key}: expected ${String(expected[key])}, got ${String(actual[key])}`);
    if (mismatches.length > 0) {
        throw new Error(`Exact PDF fixture identity mismatch: ${mismatches.join('; ')} ` + `(${formatIdentity(actual)})`);
    }
    return actual;
}

function createMaxBytesTransform(maxBytes: number) {
    let bytesRead = 0;
    return new Transform({
        transform(chunk: Buffer, _encoding, callback) {
            bytesRead += chunk.byteLength;
            if (bytesRead > maxBytes) {
                callback(new Error(`Exact PDF fixture exceeds the ${maxBytes}-byte resource limit while streaming`));
                return;
            }
            callback(null, chunk);
        },
    });
}

async function streamCopyFile(sourcePath: string, targetPath: string, maxBytes: number, signal?: AbortSignal) {
    assertMaxBytes(maxBytes);
    throwIfAborted(signal);
    await pipeline(
        createReadStream(sourcePath, { highWaterMark: 1024 * 1024 }),
        createMaxBytesTransform(maxBytes),
        createWriteStream(targetPath, { flags: 'wx' }),
        { signal },
    );
}

/**
 * Stage one fixture without silently replacing a failed clone with a green
 * clone-only result. Linux filesystems may reject FICLONE_FORCE, so auto mode
 * records the tested streaming fallback explicitly.
 */
export async function copyExactPdfFixture(
    sourcePath: string,
    targetPath: string,
    options: IExactPdfCopyOptions = {},
): Promise<{ mode: TExactPdfFixtureCopyMode }> {
    const copyFileImpl = options.copyFileImpl ?? copyFile;
    const maxBytes = options.maxBytes ?? DEFAULT_MAX_BYTES;
    assertMaxBytes(maxBytes);
    const streamCopyImpl =
        options.streamCopyImpl ??
        ((sourcePathToCopy, targetPathToCopy, signal) => streamCopyFile(sourcePathToCopy, targetPathToCopy, maxBytes, signal));
    const syncFileImpl = options.syncFileImpl ?? fsyncFile;
    const mode = options.mode ?? 'auto';
    const temporaryPath = `${targetPath}.${process.pid}.${randomUUID()}.tmp`;

    await mkdir(dirname(targetPath), { recursive: true });
    throwIfAborted(options.signal);
    try {
        let copyMode: TExactPdfFixtureCopyMode;
        if (mode === 'stream') {
            await raceWithAbort(streamCopyImpl(sourcePath, temporaryPath, options.signal), options.signal);
            copyMode = 'stream';
        } else {
            try {
                throwIfAborted(options.signal);
                await raceWithAbort(copyFileImpl(sourcePath, temporaryPath, fsConstants.COPYFILE_FICLONE_FORCE), options.signal);
                throwIfAborted(options.signal);
                copyMode = 'clone';
            } catch (error) {
                if (options.signal?.aborted) {
                    throw error;
                }
                if (mode === 'clone' || !isCloneUnsupportedError(error)) {
                    throw new Error(`Exact PDF fixture clone staging failed for ${sourcePath}`, { cause: error });
                }
                // A failed clone may have left a partial destination behind.
                // Remove it before the streaming implementation opens the same
                // temporary path with exclusive-create semantics.
                await unlink(temporaryPath).catch(() => undefined);
                throwIfAborted(options.signal);
                await raceWithAbort(streamCopyImpl(sourcePath, temporaryPath, options.signal), options.signal);
                copyMode = 'stream';
            }
        }

        throwIfAborted(options.signal);
        await raceWithAbort(syncFileImpl(temporaryPath), options.signal);
        throwIfAborted(options.signal);
        await raceWithAbort(rename(temporaryPath, targetPath), options.signal);
        return { mode: copyMode };
    } catch (error) {
        await unlink(temporaryPath).catch(() => undefined);
        throw error;
    }
}

function assertTimeout(timeoutMs: number) {
    if (!Number.isSafeInteger(timeoutMs) || timeoutMs <= 0) {
        throw new Error(`Timeout must be a positive integer: ${timeoutMs}`);
    }
}

async function hashFile(path: string, timeoutMs: number, signal?: AbortSignal) {
    assertTimeout(timeoutMs);
    throwIfAborted(signal);
    return new Promise<string>((resolvePromise, reject) => {
        const digest = createHash('sha256');
        const stream = createReadStream(path, { highWaterMark: 1024 * 1024 });
        let settled = false;
        const timer = setTimeout(() => {
            fail(new Error(`SHA-256 for ${path} exceeded ${timeoutMs}ms`));
        }, timeoutMs);
        const settle = (callback: () => void) => {
            if (settled) {
                return;
            }
            settled = true;
            clearTimeout(timer);
            signal?.removeEventListener('abort', onAbort);
            callback();
        };
        const fail = (error: Error) =>
            settle(() => {
                stream.destroy(error);
                reject(error);
            });
        const onAbort = () => {
            const reason: unknown = signal?.reason;
            const error = reason instanceof Error ? reason : new Error(`SHA-256 for ${path} was aborted`);
            fail(error);
        };
        signal?.addEventListener('abort', onAbort, { once: true });
        stream.on('data', (chunk) => digest.update(chunk));
        stream.on('error', (error) => settle(() => reject(error)));
        stream.on('end', () => settle(() => resolvePromise(digest.digest('hex'))));
        if (signal?.aborted) {
            onAbort();
        }
    });
}

let standaloneQpdfWasmPromise: Promise<{ wasmModule: WebAssembly.Module; mjsPath: string }> | null = null;
let standaloneQpdfRuntimePromise: Promise<{ wasmModule: WebAssembly.Module; factory: TQpdfEmscriptenFactory }> | null = null;

function resolveBuiltQpdfWorkerPath(): string | null {
    const currentDir = dirname(fileURLToPath(import.meta.url));
    const candidate = resolve(currentDir, '..', '..', 'dist-electron', 'pdf-page-ops-worker.js');
    return existsSync(candidate) ? candidate : null;
}

function getStandaloneQpdfWasm() {
    if (standaloneQpdfWasmPromise === null) {
        const currentDir = dirname(fileURLToPath(import.meta.url));
        const wasmPath = resolveDesktopQpdfWasmPath({ currentDir, isPackaged: false });
        if (wasmPath === null) {
            return Promise.reject(new Error('evb-qpdf.wasm was not found'));
        }
        const mjsPath = resolveDesktopQpdfMjsPath(wasmPath);
        // The standalone CLI has no bundled desktop digest manifest. Both
        // targets use the same pinned qpdf module.
        const pending = loadQpdfWasmModule(wasmPath, BROWSER_QPDF_ENGINE_WASM_SHA256).then((wasmModule) => ({ wasmModule, mjsPath }));
        standaloneQpdfWasmPromise = pending;
        void pending.catch(() => {
            if (standaloneQpdfWasmPromise === pending) {
                standaloneQpdfWasmPromise = null;
            }
        });
    }
    return standaloneQpdfWasmPromise;
}

function getStandaloneQpdfRuntime() {
    if (standaloneQpdfRuntimePromise === null) {
        const pending = getStandaloneQpdfWasm().then(async ({ wasmModule, mjsPath }) => ({
            wasmModule,
            factory: await loadQpdfModuleFactory(mjsPath),
        }));
        standaloneQpdfRuntimePromise = pending;
        void pending.catch(() => {
            if (standaloneQpdfRuntimePromise === pending) {
                standaloneQpdfRuntimePromise = null;
            }
        });
    }
    return standaloneQpdfRuntimePromise;
}

async function runQpdfInWorker(
    workerPath: string,
    wasmModule: WebAssembly.Module,
    mjsPath: string,
    command: { command: 'check' | 'page-count'; inputPath: string },
    signal: AbortSignal,
): Promise<IDesktopQpdfResult> {
    throwIfAborted(signal);
    const worker = new Worker(workerPath, {
        workerData: {
            kind: 'qpdf',
            wasmModule,
            mjsPath,
        },
    });
    return new Promise<IDesktopQpdfResult>((resolveResult, rejectResult) => {
        let settled = false;
        const finish = (settle: () => void) => {
            if (settled) {
                return;
            }
            settled = true;
            signal.removeEventListener('abort', onAbort);
            worker.removeAllListeners();
            void worker.terminate().then(settle, settle);
        };
        const onAbort = () => {
            finish(() => rejectResult(abortError(signal)));
        };
        signal.addEventListener('abort', onAbort, { once: true });
        worker.on('message', (rawReply: unknown) => {
            if (settled || typeof rawReply !== 'object' || rawReply === null) {
                return;
            }
            const reply = rawReply as { id?: unknown; ok?: unknown; data?: IDesktopQpdfResult; error?: unknown };
            if (reply.id !== 1) {
                return;
            }
            if (reply.ok === true && reply.data !== undefined) {
                const data = reply.data;
                finish(() => {
                    if (signal.aborted) {
                        rejectResult(abortError(signal));
                        return;
                    }
                    resolveResult(data);
                });
                return;
            }
            const message = typeof reply.error === 'string' && reply.error.length > 0 ? reply.error : 'qpdf worker failed';
            finish(() => rejectResult(new Error(message)));
        });
        worker.on('error', (error: Error) => {
            finish(() => rejectResult(error));
        });
        worker.on('exit', (code: number) => {
            finish(() => rejectResult(new Error(`qpdf worker exited unexpectedly with code ${code}`)));
        });
        if (signal.aborted) {
            onAbort();
            return;
        }
        worker.postMessage({
            id: 1,
            command,
            options: {
                commandLabel: 'qpdf(stage-exact-fixture)',
                maxStdoutBytes: 128 * 1024,
                maxStderrBytes: 128 * 1024,
            },
        });
    });
}

async function runQpdf(command: { command: 'check' | 'page-count'; inputPath: string }, timeoutMs: number, signal?: AbortSignal) {
    const deadlineMs = Date.now() + timeoutMs;
    const operation = createStageAbortController(timeoutMs, signal);
    try {
        throwIfAborted(operation.signal);
        const workerPath = resolveBuiltQpdfWorkerPath();
        let result: IDesktopQpdfResult;
        if (workerPath !== null) {
            const { wasmModule, mjsPath } = await raceWithAbort(getStandaloneQpdfWasm(), operation.signal);
            throwIfAborted(operation.signal);
            result = await runQpdfInWorker(workerPath, wasmModule, mjsPath, command, operation.signal);
        } else {
            const { wasmModule, factory } = await raceWithAbort(getStandaloneQpdfRuntime(), operation.signal);
            throwIfAborted(operation.signal);
            result = await raceWithAbort(
                executeDesktopQpdfCommand(wasmModule, factory, command, {
                    commandLabel: 'qpdf(stage-exact-fixture)',
                    maxStdoutBytes: 128 * 1024,
                    maxStderrBytes: 128 * 1024,
                }),
                operation.signal,
            );
        }
        throwIfAborted(operation.signal);
        if (Date.now() >= deadlineMs) {
            throw new Error(`Exact fixture staging exceeded ${timeoutMs}ms`);
        }
        return result;
    } catch (error) {
        throw new Error(`qpdf failed for ${command.inputPath}`, { cause: error });
    } finally {
        operation.dispose();
    }
}

export async function readExactPdfFixtureIdentity(path: string, options: IExactPdfIdentityOptions = {}): Promise<IExactPdfFixtureIdentity> {
    const maxBytes = options.maxBytes ?? DEFAULT_MAX_BYTES;
    const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    assertTimeout(timeoutMs);
    throwIfAborted(options.signal);
    assertMaxBytes(maxBytes);
    const fileStat = await stat(path);
    if (!fileStat.isFile()) {
        throw new Error(`Exact PDF fixture must be a regular file: ${path}`);
    }
    if (fileStat.size > maxBytes) {
        throw new Error(`Exact PDF fixture exceeds the ${maxBytes}-byte resource limit: ${path}`);
    }
    const siblingController = new AbortController();
    const onAbort = () => siblingController.abort(options.signal?.reason);
    options.signal?.addEventListener('abort', onAbort, { once: true });
    let pageCountOutput: string;
    let sha256: string;
    try {
        [{ stdout: pageCountOutput }, sha256] = await Promise.all([
            runQpdf({ command: 'page-count', inputPath: path }, timeoutMs, siblingController.signal),
            hashFile(path, timeoutMs, siblingController.signal),
        ]);
    } catch (error) {
        siblingController.abort(error);
        throw error;
    } finally {
        options.signal?.removeEventListener('abort', onAbort);
    }
    await runQpdf({ command: 'check', inputPath: path }, timeoutMs, options.signal);
    const pages = Number.parseInt(pageCountOutput.trim(), 10);
    if (!Number.isSafeInteger(pages) || pages <= 0) {
        throw new Error(`qpdf returned an invalid page count for ${path}: ${pageCountOutput}`);
    }
    return {
        bytes: fileStat.size,
        pages,
        sha256,
    };
}

export async function stageExactPdfFixture(options: IStageExactPdfFixtureOptions): Promise<IExactPdfFixtureStageResult> {
    const sourcePath = resolve(options.sourcePath);
    const stagedPath = resolve(options.outputPath);
    const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    const operation = createStageAbortController(timeoutMs, options.signal);
    const operationOptions = {
        ...options,
        signal: operation.signal,
        timeoutMs,
    };
    let stagedOutputCreated = false;
    try {
        const sourceIdentity = await readExactPdfFixtureIdentity(sourcePath, operationOptions);
        validateExactPdfFixtureIdentity(sourceIdentity, options.expectedIdentity);
        const copy = await copyExactPdfFixture(sourcePath, stagedPath, operationOptions);
        stagedOutputCreated = true;
        const stagedIdentity = await readExactPdfFixtureIdentity(stagedPath, operationOptions);
        validateExactPdfFixtureIdentity(stagedIdentity, options.expectedIdentity);
        return {
            copyMode: copy.mode,
            sourceIdentity,
            sourcePath,
            stagedIdentity,
            stagedPath,
        };
    } catch (error) {
        if (stagedOutputCreated) {
            await unlink(stagedPath).catch(() => undefined);
        }
        throw error;
    } finally {
        operation.dispose();
    }
}

export function resolveExactPdfFixtureExpectation(env: NodeJS.ProcessEnv = process.env): IExactPdfFixtureExpectation {
    const configuredProfile = env.EVB_EXACT_FIXTURE_PROFILE?.trim();
    if (configuredProfile === undefined || configuredProfile === '') {
        throw Object.assign(
            new Error(
                'Exact fixture opt-in boundary: a runner must set EVB_EXACT_FIXTURE_PROFILE ' +
                    `to a profile in the ${EXACT_PDF_FIXTURE_MANIFEST_ENV} manifest; ` +
                    'fixture absence cannot produce a green exact-fixture lane',
            ),
            { code: EXACT_FIXTURE_OPT_IN_REQUIRED },
        );
    }

    const identityOverrideKeys = ['EVB_EXACT_FIXTURE_BYTES', 'EVB_EXACT_FIXTURE_PAGES', 'EVB_EXACT_FIXTURE_SHA256'] as const;
    const identityOverrides = identityOverrideKeys.filter((key) => {
        const value = env[key];
        return value !== undefined && value.trim() !== '';
    });
    if (identityOverrides.length > 0) {
        throw new Error(`Exact fixture identity override is not supported: ${identityOverrides.join(', ')}`);
    }
    return loadExactPdfFixtureProfile(configuredProfile, env);
}

function readArgument(argv: string[], name: string) {
    const prefix = `--${name}=`;
    return argv.find((argument) => argument.startsWith(prefix))?.slice(prefix.length);
}

async function main(argv = process.argv.slice(2)) {
    const sourcePath = readArgument(argv, 'source') ?? process.env.EVB_EXACT_FIXTURE_SOURCE?.trim();
    const outputPath = readArgument(argv, 'output') ?? process.env.EVB_EXACT_FIXTURE_OUTPUT?.trim();
    if (!sourcePath || !outputPath) {
        throw new Error(
            'Exact fixture staging requires --source=<path> and --output=<path> ' +
                '(or EVB_EXACT_FIXTURE_SOURCE/EVB_EXACT_FIXTURE_OUTPUT)',
        );
    }
    const expectation = resolveExactPdfFixtureExpectation();
    const result = await stageExactPdfFixture({
        expectedIdentity: expectation,
        maxBytes: process.env.EVB_EXACT_FIXTURE_MAX_BYTES
            ? asPositiveInteger(process.env.EVB_EXACT_FIXTURE_MAX_BYTES, 'EVB_EXACT_FIXTURE_MAX_BYTES')
            : DEFAULT_MAX_BYTES,
        mode: (readArgument(argv, 'mode') ?? process.env.EVB_EXACT_FIXTURE_STAGE_MODE ?? 'auto') as 'auto' | TExactPdfFixtureCopyMode,
        outputPath,
        sourcePath,
        timeoutMs: process.env.EVB_EXACT_FIXTURE_TIMEOUT_MS
            ? asPositiveInteger(process.env.EVB_EXACT_FIXTURE_TIMEOUT_MS, 'EVB_EXACT_FIXTURE_TIMEOUT_MS')
            : DEFAULT_TIMEOUT_MS,
    });
    process.stdout.write(
        `${JSON.stringify(
            {
                ...result,
                expectedIdentity: expectation,
            },
            null,
            2,
        )}\n`,
    );
}

if (process.argv[1] !== undefined && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
    main().catch((error) => {
        console.error(getErrorMessage(error));
        process.exitCode = 1;
    });
}
