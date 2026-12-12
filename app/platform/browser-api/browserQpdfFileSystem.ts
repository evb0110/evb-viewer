import { isStorageQuotaError } from '@app/utils/storageQuotaError';
import type { WasmJobCollector } from '@wasm-runtime/wasmJobTelemetry';
import {
    mountQpdfPositionalFileSystem,
    QPDF_FS_ERRNO,
    QpdfFsHostError,
    type IQpdfEmscriptenFs,
    type IQpdfFileStream,
    type IQpdfPositionalMount,
    type IWasmSeekableStage,
} from '@pdf-core/qpdfPositionalFileSystem';

export type { IQpdfFileStream };

/** The part of the Emscripten module's file system a qpdf command uses (`scripts/build-qpdf-wasm.sh`). */
export interface IQpdfFileSystem extends IQpdfEmscriptenFs {
    writeFile(path: string, data: Uint8Array, options?: { canOwn: boolean }): void;
    readFile(path: string): Uint8Array;
    write(stream: IQpdfFileStream, buffer: Uint8Array, offset: number, length: number, position?: number, canOwn?: boolean): number;
    symlink(target: string, path: string): void;
}

/** The calls the output stage makes on an origin private file system `FileSystemSyncAccessHandle`. */
export interface IQpdfSyncAccessHandle {
    read(buffer: Uint8Array, options: { at: number }): number;
    write(buffer: Uint8Array, options: { at: number }): number;
    truncate(size: number): void;
    flush(): void;
    close(): void;
}

/**
 * Mounts the store file behind `handle` at `mountpoint` as the one writable file `name`, the browser's
 * counterpart of desktop's staged host output (`@node-runtime/qpdfWasmRunner`): qpdf writes, seeks and reads
 * it by position through the shared positional mount, so the output never grows the engine's memory file
 * system, and its size is bounded only by the store. The stage owns `handle` from here: it starts the file
 * empty, and `commit` or `discard` closes it. A full store (`QuotaExceededError`, or a short write) fails
 * qpdf's write with `ENOSPC` and is kept as `storageError` so the command can report it as such rather than
 * as qpdf's own failure; the first other store failure is kept so commit never publishes a partial file.
 */
export function mountQpdfFileOutput(
    fs: IQpdfFileSystem,
    handle: IQpdfSyncAccessHandle,
    mountpoint: string,
    name: string,
    telemetry: WasmJobCollector | null = null,
) {
    let closed = false;
    let storageError: unknown = null;
    let ioError: unknown = null;
    const storeCall = <T>(call: () => T) => {
        try {
            return call();
        } catch (error) {
            if (isStorageQuotaError(error)) {
                storageError ??= error;
                throw new QpdfFsHostError(QPDF_FS_ERRNO.ENOSPC, 'The store file is full', { cause: error });
            }
            ioError ??= error;
            throw new QpdfFsHostError(QPDF_FS_ERRNO.EIO, 'The store file failed', { cause: error });
        }
    };
    const stage: IWasmSeekableStage = {
        length: 0,
        readAt(view, at) {
            let read = 0;
            try {
                read = storeCall(() => handle.read(view, { at }));
                return read;
            } finally {
                telemetry?.physicalRead(read);
                telemetry?.hostReadRange(-1, at, read);
            }
        },
        writeAt(view, at) {
            let written = 0;
            try {
                written = storeCall(() => handle.write(view, { at }));
            } finally {
                telemetry?.physicalWrite(written);
                telemetry?.hostWrite(written);
            }
            // Firefox reports a full store by storing fewer bytes than asked.
            if (written !== view.byteLength) {
                storageError ??= new DOMException(
                    `Stored ${written} of ${view.byteLength} bytes: the browser's storage is full`,
                    'QuotaExceededError',
                );
                throw new QpdfFsHostError(QPDF_FS_ERRNO.ENOSPC, 'The store file is full');
            }
        },
        truncate: (length) => storeCall(() => handle.truncate(length)),
    };
    const release = () => {
        try {
            handle.close();
        } catch {
            // The browser releases the handle with the worker.
        }
    };
    // Best effort: the file is the caller's scratch, and the handle closes next either way.
    const empty = () => {
        try {
            handle.truncate(0);
            handle.flush();
        } catch {
            // Nothing more to undo.
        }
    };
    let mount: IQpdfPositionalMount;
    try {
        // The store file may hold a stopped run's bytes; this run writes it from its start.
        handle.truncate(0);
        mount = mountQpdfPositionalFileSystem(fs, { mountpoint, entries: [{ name, stage }] });
    } catch (error) {
        closed = true;
        release();
        throw error;
    }
    return {
        /** The store refusal that failed a write, if one did. */
        storageError: () => storageError,
        /**
         * Flushes and closes the file, which now holds the output, and returns its length once both succeeded;
         * a prior store failure or a failed flush or close empties it and throws.
         */
        commit() {
            if (closed) {
                throw new Error('The qpdf store output is already closed');
            }
            closed = true;
            mount.unmount();
            if (ioError !== null) {
                empty();
                release();
                throw ioError;
            }
            try {
                handle.flush();
                handle.close();
            } catch (error) {
                empty();
                release();
                throw error;
            }
            return mount.lengthOf(name);
        },
        /** Empties and closes the file, so no partial output remains; does nothing after `commit`. */
        discard() {
            if (closed) {
                return;
            }
            closed = true;
            mount.unmount();
            empty();
            release();
        },
    };
}
