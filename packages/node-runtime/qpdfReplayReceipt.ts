import { createHash } from 'node:crypto';
import { access, mkdtemp, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import {
    parseReplayReceipt,
    parseReplayReceiptJson,
    QPDF_REWRITE_REPLAY_PINS,
    type IQpdfRewriteReplayReceipt,
    type TReplayFixtureId,
} from '@contracts/diagnostics/replayReceipt';
import { QPDF_SUCCESS_EXIT_CODES } from '@pdf-core/qpdfCommands';
import {
    executeDesktopQpdfCommand,
    loadQpdfModuleFactory,
    loadQpdfWasmModule,
    resolveDesktopQpdfMjsPath,
    resolveDesktopQpdfWasmPath,
} from '@node-runtime/qpdfWasmRunner';
import { isWasmIntegrityError } from '@node-runtime/verifiedWasmLoader';

/**
 * Offline replay of a `replay.v1.json` receipt. It runs only a registered
 * recipe: the receipt picks a recipe and its artifact identity, and every
 * byte, path and argument comes from this module. No receipt value is ever a
 * path, an argument or file content.
 */

const SCRATCH_PREFIX = 'evb-qpdf-replay-';
const SOURCE_FILE_NAME = 'source.pdf';
const OUTPUT_FILE_NAME = 'output.pdf';

/** Synthetic inputs, generated on the spot: no fixture bytes travel with a receipt. */
const REPLAY_FIXTURE_BYTES: Readonly<Record<TReplayFixtureId, string>> = {
    // A PDF header and nothing a parser can recover: qpdf refuses it with exit 2.
    'bad-pdf-header-only-v1': '%PDF-1.4\nnot-a-valid-pdf\n',
};

export class ReplayReceiptRejectedError extends Error {
    readonly reason: 'invalid-receipt' | 'artifact-missing' | 'artifact-mismatch';

    constructor(reason: 'invalid-receipt' | 'artifact-missing' | 'artifact-mismatch') {
        super(`Replay receipt rejected: ${reason}`);
        this.name = 'ReplayReceiptRejectedError';
        this.reason = reason;
    }
}

export interface IQpdfReplayOptions {
    /** The engine to verify and run; defaults to the one this checkout or install resolves. */
    wasmPath?: string;
    /** Where the task-owned scratch directory is created; defaults to the OS temp directory. */
    scratchRoot?: string;
}

export interface IQpdfReplayOutcome {
    exitCode: number;
    output: 'absent' | 'present';
    scratch: 'clean' | 'residual';
    /** The observed run matches the receipt's `expect`. */
    matched: boolean;
}

function sha256(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

async function readOptionalFile(path: string) {
    try {
        return await readFile(path);
    } catch {
        return null;
    }
}

/** The SHA-256 of the engine and of its glue next to it, null for one that cannot be read. */
export async function readQpdfArtifactDigests(wasmPath: string) {
    const [wasm, glue] = await Promise.all([readOptionalFile(wasmPath), readOptionalFile(resolveDesktopQpdfMjsPath(wasmPath))]);
    return {
        wasmSha256: wasm === null ? null : sha256(wasm),
        glueSha256: glue === null ? null : sha256(glue),
    };
}

function parseReceipt(receipt: unknown): IQpdfRewriteReplayReceipt {
    const parsed = typeof receipt === 'string' ? parseReplayReceiptJson(receipt) : parseReplayReceipt(receipt);
    if (parsed?.operation !== 'qpdf-rewrite') {
        throw new ReplayReceiptRejectedError('invalid-receipt');
    }
    return parsed;
}

function readExitCode(error: unknown) {
    if (typeof error === 'object' && error !== null) {
        const exitCode = (error as { exitCode?: unknown }).exitCode;
        if (typeof exitCode === 'number' && Number.isSafeInteger(exitCode)) {
            return exitCode;
        }
    }
    return null;
}

async function exists(path: string) {
    try {
        await access(path);
        return true;
    } catch {
        return false;
    }
}

/**
 * Validates a receipt, verifies the engine and glue against both the receipt
 * and the trusted release pins before any engine exists, then runs the
 * recipe's typed rewrite on a generated fixture inside a fresh scratch
 * directory that is removed afterwards. A rejected receipt throws
 * `ReplayReceiptRejectedError` and dispatches nothing.
 */
export async function replayQpdfReceipt(receipt: unknown, options: IQpdfReplayOptions = {}): Promise<IQpdfReplayOutcome> {
    const parsed = parseReceipt(receipt);
    const wasmPath = options.wasmPath ?? resolveDesktopQpdfWasmPath();
    if (wasmPath === null) {
        throw new ReplayReceiptRejectedError('artifact-missing');
    }
    const [wasmArtifact] = parsed.artifacts.wasm;
    const [glueArtifact] = parsed.artifacts.glue;
    const gluePath = resolveDesktopQpdfMjsPath(wasmPath);
    const glue = await readOptionalFile(gluePath);
    if (glue === null) {
        throw new ReplayReceiptRejectedError('artifact-missing');
    }
    if (
        wasmArtifact.sha256 !== QPDF_REWRITE_REPLAY_PINS.wasm ||
        glueArtifact.sha256 !== QPDF_REWRITE_REPLAY_PINS.glue ||
        sha256(glue) !== glueArtifact.sha256
    ) {
        throw new ReplayReceiptRejectedError('artifact-mismatch');
    }

    const wasmModule = await loadQpdfWasmModule(wasmPath, wasmArtifact.sha256).catch((error: unknown) => {
        if (isWasmIntegrityError(error)) {
            throw new ReplayReceiptRejectedError('artifact-mismatch');
        }
        if (error instanceof Error && 'code' in error) {
            throw new ReplayReceiptRejectedError('artifact-missing');
        }
        throw error;
    });
    const factory = await loadQpdfModuleFactory(gluePath);

    const scratch = await mkdtemp(join(options.scratchRoot ?? tmpdir(), SCRATCH_PREFIX));
    try {
        const [input] = parsed.inputs;
        const sourcePath = join(scratch, SOURCE_FILE_NAME);
        const outputPath = join(scratch, OUTPUT_FILE_NAME);
        await writeFile(sourcePath, Buffer.from(REPLAY_FIXTURE_BYTES[input.fixture], 'latin1'));

        let exitCode: number;
        try {
            exitCode = (
                await executeDesktopQpdfCommand(
                    wasmModule,
                    factory,
                    { command: 'rewrite', inputPath: sourcePath, outputPath },
                    { allowedExitCodes: QPDF_SUCCESS_EXIT_CODES, commandLabel: 'qpdf replay' },
                )
            ).exitCode;
        } catch (error) {
            const refusedExitCode = readExitCode(error);
            if (refusedExitCode === null) {
                throw error;
            }
            exitCode = refusedExitCode;
        }

        const output = (await exists(outputPath)) ? 'present' : 'absent';
        const residue = (await readdir(scratch)).filter((name) => name !== SOURCE_FILE_NAME && name !== OUTPUT_FILE_NAME);
        const scratchState = residue.length === 0 ? 'clean' : 'residual';
        return {
            exitCode,
            output,
            scratch: scratchState,
            matched: exitCode === parsed.expect.exitCode && output === parsed.expect.output && scratchState === parsed.expect.scratch,
        };
    } finally {
        await rm(scratch, { force: true, recursive: true });
    }
}
