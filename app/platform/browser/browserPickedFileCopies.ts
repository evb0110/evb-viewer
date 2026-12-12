import { parseDocumentRef } from '@contracts/documentRef';
import { browserDocumentRefId } from '@app/platform/browser/browserDocumentRefs';
import { BrowserLogger } from '@app/utils/browserLogger';
import { getErrorMessage } from '@app/utils/error';

// Chrome on Android lets a site read a picked file only until every tab of the site closes, and offers no "allow on
// every visit". So Recent Files and restored tabs there show a private copy of each picked file, kept in the origin's
// storage, instead of asking again for a file this browser already opened. A copy is named by the size and modification
// time of the file it copies, the facts Save checks the file against, so a Save asks for the file and refuses a change
// made to it meanwhile. Copies outlive only their Recent Files entries, and every window holds a shared lock on each copy
// it reads, so no window removes a copy an open document still reads.
const COPIES_DIR = 'picked-file-copies';
const COPY_NAME = /^(\d+)-(\d+)-(.*)$/u;

const copyName = (file: File) => `${file.size}-${file.lastModified}-${encodeURIComponent(file.type)}`;
const copied = new Map<string, string>();
/** The copies this window may read, each under a lock it holds until it closes. */
const held = new Map<string, Promise<void>>();
const readingLock = (key: string) => `evb-picked-file-copy:${key}`;

function holdCopy(key: string) {
    let holding = held.get(key);
    if (!holding) {
        holding = new Promise<void>((granted) => {
            void (
                navigator.locks?.request(readingLock(key), { mode: 'shared' }, () => {
                    granted();
                    return new Promise<void>(() => {});
                }) ?? granted()
            );
        });
        held.set(key, holding);
    }
    return holding;
}

/** Runs `drop` on the copies of `key` unless a window reads them. */
async function unlessRead(key: string, drop: () => Promise<void>) {
    await (navigator.locks
        ? navigator.locks.request(readingLock(key), { mode: 'exclusive', ifAvailable: true }, (lock) => (lock ? drop() : undefined))
        : drop());
}

export function keepsPickedFileCopies() {
    return (
        typeof navigator !== 'undefined' &&
        /Android/u.test(navigator.userAgent) &&
        typeof navigator.storage?.getDirectory === 'function' &&
        typeof FileSystemFileHandle !== 'undefined' &&
        'createWritable' in FileSystemFileHandle.prototype
    );
}

async function copiesDirectory(create: boolean) {
    return (await navigator.storage.getDirectory()).getDirectoryHandle(COPIES_DIR, { create });
}

const entryHandles = (directory: FileSystemDirectoryHandle) =>
    (directory as FileSystemDirectoryHandle & { values(): AsyncIterable<FileSystemHandle> }).values();

async function* fileEntries(directory: FileSystemDirectoryHandle) {
    for await (const handle of entryHandles(directory)) {
        if (handle.kind === 'file') {
            yield handle as FileSystemFileHandle;
        }
    }
}

/** The copy of the file `key` names, as a File with that file's name, type and modification time; null without one. */
export async function readPickedFileCopy(key: string, name: string): Promise<File | null> {
    if (!keepsPickedFileCopies()) {
        return null;
    }
    // The lock comes first: a copy read without it could be removed while its document reads it.
    await holdCopy(key);
    let newest: { copy: File; written: number } | null = null;
    try {
        for await (const handle of fileEntries(await (await copiesDirectory(false)).getDirectoryHandle(key))) {
            const match = COPY_NAME.exec(handle.name);
            const stored = match ? await handle.getFile() : null;
            // The copy written last is the file as last read, whatever modification time it carries.
            if (match && stored?.size === Number(match[1]) && stored.lastModified >= (newest?.written ?? 0)) {
                const copy = new File([stored], name, { type: decodeURIComponent(match[3] ?? ''), lastModified: Number(match[2]) });
                newest = { copy, written: stored.lastModified };
            }
        }
    } catch {
        // No copy, or storage refused: the file itself is read instead.
    }
    return newest?.copy ?? null;
}

const refKey = (ref: string) => {
    try {
        return browserDocumentRefId(parseDocumentRef(ref) ?? '');
    } catch {
        return null;
    }
};

/** Drops the copies of the files `drops` picks, except those a window reads. */
async function dropCopies(drops: (key: string) => boolean) {
    const directory = await copiesDirectory(false).catch(() => null);
    for await (const { name: key } of directory ? entryHandles(directory) : []) {
        if (drops(key)) {
            await unlessRead(key, async () => {
                copied.delete(key);
                await directory!.removeEntry(key, { recursive: true }).catch(() => undefined);
            });
        }
    }
}

/** Keeps `file`, just read from the picked file `key` names, as that file's copy, in the background. */
export function keepPickedFileCopy(key: string, file: File) {
    const name = copyName(file);
    if (!keepsPickedFileCopies() || copied.get(key) === name) {
        return;
    }
    copied.set(key, name);
    // One copy of a file is written at a time, in the order its reads came, so the copy of the last read stays.
    const keep = async () => {
        const directory = await (await copiesDirectory(true)).getDirectoryHandle(key, { create: true });
        const target = await directory.getFileHandle(name, { create: true });
        if ((await target.getFile()).size !== file.size) {
            // The writable commits on close, so an interrupted copy leaves the earlier one.
            await file.stream().pipeTo(await target.createWritable());
        }
        await unlessRead(key, async () => {
            for await (const handle of fileEntries(directory)) {
                if (handle.name !== name) {
                    await directory.removeEntry(handle.name).catch(() => undefined);
                }
            }
        });
    };
    void (navigator.locks ? navigator.locks.request(`evb-picked-file-copy-write:${key}`, keep) : keep()).catch((error: unknown) => {
        if (copied.get(key) === name) {
            copied.delete(key);
        }
        BrowserLogger.warn('browser-publication', 'Could not keep a copy of a picked file', { key, error: getErrorMessage(error) });
    });
}

/** Drops the copies of the files `refs` name as they leave Recent Files, or every copy as it is cleared. */
export async function forgetPickedFileCopies(refs?: readonly string[]) {
    const keys = refs?.map(refKey);
    if (keepsPickedFileCopies()) {
        await dropCopies((key) => !keys || keys.includes(key));
    }
}
