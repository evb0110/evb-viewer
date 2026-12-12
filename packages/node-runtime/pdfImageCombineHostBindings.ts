import {
    closeSync,
    constants as fsConstants,
    fstatSync,
    ftruncateSync,
    openSync,
    readSync,
    realpathSync,
    statSync,
    writeSync,
} from 'node:fs';
import { admitNativeWasmTool, type INativeWasmStandardExports } from '@contracts/admitNativeWasmTool';
import { getCheckedWasmMemoryView } from '@contracts/getCheckedWasmMemoryView';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { isErrnoException } from '@contracts/runtimeGuards';
import { NATIVE_ERROR_ENVELOPE_SCHEMA, type INativeErrorEnvelope, type TNativeErrorCode } from '@contracts/nativeErrors';
import type { TPdfImageCombineProgress } from '@contracts/pdfImageCombineProgress';
import { PDF_IMAGE_COMBINE_HOST_ABI_VERSION, PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME } from '@contracts/pdfImageCombineHostAbi';
import { ImageCombineHostRefusal, type IImageCombineHostInputs, type IImageCombineHostSink } from '@contracts/pdfImageCombineHostImports';
import { decodeSerializableErrorEnvelope } from '@contracts/serializableError';
import type { IWorkerFileIdentity } from './pdfImageCombineWorkerProtocol';

const textDecoder = new TextDecoder();

export class PdfImageCombineHostNativeError extends Error {
    readonly code: TNativeErrorCode;
    readonly cancelled: boolean;
    readonly errnoCode?: string | undefined;

    constructor(code: TNativeErrorCode, message: string, cancelled = false, errnoCode?: string) {
        super(message);
        this.name = 'PdfImageCombineHostNativeError';
        this.code = code;
        this.cancelled = cancelled;
        if (errnoCode !== undefined) {
            this.errnoCode = errnoCode;
        }
    }
}

export function instantiateImageCombineHost(module: WebAssembly.Module, imports: WebAssembly.Imports): INativeWasmStandardExports {
    const { exports } = new WebAssembly.Instance(module, imports);
    const admitted = admitNativeWasmTool(exports, {
        prefix: 'evb_pdf_image_combine',
        runExport: 'build_pdf_host',
        abiVersion: { export: 'evb_pdf_image_combine_host_abi_version', version: PDF_IMAGE_COMBINE_HOST_ABI_VERSION },
    });
    if (!admitted.ok) {
        throw new PdfImageCombineHostNativeError(
            'native-failure',
            `${PDF_IMAGE_COMBINE_HOST_WASM_FILE_NAME} does not match this version of the app: ${admitted.reason}`,
        );
    }
    return admitted.tool;
}

export function readHostErrorEnvelope(tool: INativeWasmStandardExports, resultCode: number): INativeErrorEnvelope {
    const length = tool.errorLen();
    const encoded =
        length === 0
            ? null
            : textDecoder.decode(getCheckedWasmMemoryView(tool.memory, tool.errorPtr(), length, 'evb-pdf-image-combine-host').slice());
    return (
        decodeSerializableErrorEnvelope(encoded, NATIVE_ERROR_ENVELOPE_SCHEMA, { allowBareJsonString: true }) ?? {
            code: 'native-failure',
            message: encoded ?? `evb-pdf-image-combine-host failed with result code ${resultCode}`,
        }
    );
}

export function imageCombineProgress(processed: number, total: number, startedAtMs: number): TPdfImageCombineProgress {
    const elapsedMs = Math.max(0, Date.now() - startedAtMs);
    return {
        processed,
        total,
        percent: Math.min(100, Math.max(0, (processed / total) * 100)),
        elapsedMs,
        estimatedRemainingMs: processed >= total ? 0 : processed > 0 ? Math.round((elapsedMs / processed) * (total - processed)) : null,
    };
}

export function canonicalPathBestEffort(filePath: string): string | null {
    try {
        return realpathSync(filePath);
    } catch {
        return null;
    }
}

export function isSameCanonicalPath(left: string | null, right: string | null): boolean {
    if (!left || !right) {
        return false;
    }
    return process.platform === 'win32' ? left.toLowerCase() === right.toLowerCase() : left === right;
}

function openNonBlockingReadFlags(): number {
    const nonBlock = typeof fsConstants.O_NONBLOCK === 'number' ? fsConstants.O_NONBLOCK : 0;
    return fsConstants.O_RDONLY | nonBlock;
}

function closeQuietly(fd: number) {
    try {
        closeSync(fd);
    } catch {
        // Best-effort close on unwind.
    }
}

/**
 * Inspects an existing output path without blocking on unread Unix FIFOs.
 * Returns `null` when the output does not yet exist; throws
 * `PdfImageCombineHostNativeError` if it exists and is not a regular file.
 */
export function inspectOutputIdentityNonBlocking(outputPath: string): IWorkerFileIdentity | null {
    let fd: number | null = null;
    try {
        fd = openSync(outputPath, openNonBlockingReadFlags());
        const st = fstatSync(fd, { bigint: true });
        if (!st.isFile()) {
            throw new PdfImageCombineHostNativeError('native-failure', `Output is not a regular file: ${outputPath}`);
        }
        return { dev: st.dev, ino: st.ino, canon: canonicalPathBestEffort(outputPath) };
    } catch (error) {
        if (error instanceof PdfImageCombineHostNativeError) {
            throw error;
        }
        const code = isErrnoException(error) ? error.code : undefined;
        if (code === 'ENOENT') {
            return null;
        }
        if (code === 'EACCES' || code === 'EPERM') {
            const st = statSync(outputPath, { bigint: true });
            if (!st.isFile()) {
                throw new PdfImageCombineHostNativeError('native-failure', `Output is not a regular file: ${outputPath}`);
            }
            return { dev: st.dev, ino: st.ino, canon: canonicalPathBestEffort(outputPath) };
        }
        throw new PdfImageCombineHostNativeError('io', getErrorMessage(error));
    } finally {
        if (fd !== null) {
            closeQuietly(fd);
        }
    }
}

function identitiesAlias(inputDev: bigint, inputIno: bigint, inputCanonical: string | null, target: IWorkerFileIdentity | null): boolean {
    if (!target) {
        return false;
    }
    if (inputIno !== 0n && target.ino !== 0n && inputDev === target.dev && inputIno === target.ino) {
        return true;
    }
    return isSameCanonicalPath(inputCanonical, target.canon);
}

export function writeExactSync(fd: number, source: Uint8Array, offset: number): void {
    let total = 0;
    while (total < source.byteLength) {
        const written = writeSync(fd, source, total, source.byteLength - total, offset + total);
        if (written <= 0) {
            const error = new Error('Short write while writing staged PDF output') as NodeJS.ErrnoException;
            error.code = 'EIO';
            throw error;
        }
        total += written;
    }
}

export function formatWriteErrnoMessage(error: unknown, phase: string): string {
    const code = (error as NodeJS.ErrnoException | undefined)?.code;
    if (code === 'ENOSPC' || code === 'EDQUOT') {
        return `No space left on device (${code}) while ${phase}`;
    }
    return getErrorMessage(error);
}

export interface IFileHostInputsOptions {
    sourcePaths: readonly string[];
    maxOpenInputFds: number;
    /** Inputs larger than this are refused at open; null leaves only the engine's own limits. */
    preflightMaxInputBytes: number | null;
    /** Checked at every open, so an input that is, or became, the output is refused. */
    outputPath: string | null;
    stagedIdentity: IWorkerFileIdentity | null;
}

/** Engine inputs as non-blocking regular-file descriptors, never one that aliases the output or its staged file (K4). */
export function fileHostInputs(options: IFileHostInputsOptions): IImageCombineHostInputs {
    return {
        count: options.sourcePaths.length,
        maxOpen: options.maxOpenInputFds,
        open(sourceIndex) {
            const inputPath = options.sourcePaths[sourceIndex]!;
            let outputIdentity: IWorkerFileIdentity | null = null;
            if (options.outputPath !== null) {
                try {
                    outputIdentity = inspectOutputIdentityNonBlocking(options.outputPath);
                } catch (error) {
                    if (error instanceof PdfImageCombineHostNativeError && error.code === 'native-failure') {
                        throw new ImageCombineHostRefusal('nativeFailure', error.message);
                    }
                    throw error;
                }
            }
            const fd = openSync(inputPath, openNonBlockingReadFlags());
            try {
                const st = fstatSync(fd, { bigint: true });
                if (!st.isFile()) {
                    throw new ImageCombineHostRefusal('nativeFailure', `Input is not a regular file: ${inputPath}`);
                }
                const inputCanonical = canonicalPathBestEffort(inputPath);
                if (
                    identitiesAlias(st.dev, st.ino, inputCanonical, outputIdentity) ||
                    identitiesAlias(st.dev, st.ino, inputCanonical, options.stagedIdentity)
                ) {
                    throw new ImageCombineHostRefusal('nativeFailure', `Output aliases an input file: ${inputPath}`);
                }
                if (options.preflightMaxInputBytes !== null && st.size > BigInt(options.preflightMaxInputBytes)) {
                    throw new ImageCombineHostRefusal('tooLarge', `Input file is too large to combine safely: ${inputPath}`);
                }
                const byteLength = Number(st.size);
                if (!Number.isSafeInteger(byteLength)) {
                    throw new ImageCombineHostRefusal('tooLarge', `Input file length exceeds safe 64-bit integer ceiling: ${inputPath}`);
                }
                return {
                    byteLength,
                    read: (into, offset) => readSync(fd, into, 0, into.byteLength, BigInt(offset)),
                    close: () => closeSync(fd),
                };
            } catch (error) {
                closeQuietly(fd);
                throw error;
            }
        },
    };
}

/**
 * The staged output file. A gap extends it as a sparse hole: `ftruncateSync` wraps `uv_fs_ftruncate` (int64_t),
 * and one zero byte at the end advances the length where truncation cannot.
 */
export function fileHostSink(
    fd: number,
    injectWriteError?: ((offset: number, length: number) => NodeJS.ErrnoException | null) | undefined,
): IImageCombineHostSink {
    const attempt = (phase: string, offset: number, length: number, action: () => void) => {
        try {
            const injected = injectWriteError?.(offset, length);
            if (injected) {
                throw injected;
            }
            action();
        } catch (error) {
            throw new Error(formatWriteErrnoMessage(error, phase), { cause: error });
        }
    };
    return {
        write: (bytes, offset) => attempt('writing staged PDF output', offset, bytes.byteLength, () => writeExactSync(fd, bytes, offset)),
        zeroFill: (offset, length) =>
            attempt('extending staged PDF output', offset, length, () => {
                try {
                    ftruncateSync(fd, offset + length);
                } catch {
                    writeExactSync(fd, new Uint8Array(1), offset + length - 1);
                }
            }),
    };
}
