import { browserDocumentStore } from '@app/platform/browserDocumentStore';

export const SCRATCH = 'scratch';

export function encodeBase64(bytes: Uint8Array) {
    let binary = '';
    for (let offset = 0; offset < bytes.byteLength; offset += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    return binary.length === 0 ? '' : btoa(binary);
}

export async function opfsFile(name: string) {
    return (await navigator.storage.getDirectory()).getFileHandle(name, { create: true });
}

/** A working copy of the OPFS file `name`, opened through its handle as a picked file is: no copy is made. */
export async function openOpfsWorkingCopy(name: string) {
    const handle = await opfsFile(name);
    const source = await browserDocumentStore.registerFile(await handle.getFile(), { saveHandle: handle });
    return browserDocumentStore.cloneAsWorkingCopy(source);
}

export async function runInlineWorker<TMessage, TResult>(workerMain: () => void, message: TMessage): Promise<TResult> {
    const url = URL.createObjectURL(new Blob([`(${workerMain.toString()})()`], { type: 'text/javascript' }));
    const worker = new Worker(url);
    try {
        return await new Promise<TResult>((resolve, reject) => {
            worker.onmessage = (event) => resolve(event.data as TResult);
            worker.onerror = (event) => reject(new Error(event.message));
            worker.postMessage(message);
        });
    } finally {
        worker.terminate();
        URL.revokeObjectURL(url);
    }
}

export async function scratchDirectory() {
    return (await navigator.storage.getDirectory()).getDirectoryHandle(SCRATCH, { create: true });
}

export async function resetScratchDirectory() {
    try {
        await (await navigator.storage.getDirectory()).removeEntry(SCRATCH, { recursive: true });
    } catch (error) {
        if (!(error instanceof DOMException && error.name === 'NotFoundError')) {
            throw error;
        }
    }
    await scratchDirectory();
}

/** Whether another context may open the file: a held sync access handle refuses a writable. */
async function isHandleUnlocked(handle: FileSystemFileHandle): Promise<true | string> {
    try {
        const writable = await handle.createWritable({ keepExistingData: true });
        await writable.abort();
        return true;
    } catch (error) {
        return error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    }
}

/** The scratch file's size and whether it is free, or null when the file was never created. */
export async function readScratchFileState(name: string) {
    const dir = await scratchDirectory();
    let handle: FileSystemFileHandle;
    try {
        handle = await dir.getFileHandle(name);
    } catch (error) {
        if (error instanceof DOMException && error.name === 'NotFoundError') {
            return null;
        }
        throw error;
    }
    const file = await handle.getFile();
    return { size: file.size, unlocked: await isHandleUnlocked(handle) };
}

export async function stageDjvuFixture(fixturePath: string, storedName: string) {
    const response = await fetch(fixturePath);
    if (!response.ok) {
        throw new Error(`Failed to load browser DjVu fixture ${fixturePath}: ${response.status}`);
    }
    return browserDocumentStore.createStoredDocument(storedName, new Uint8Array(await response.arrayBuffer()), {
        mimeType: 'image/vnd.djvu',
        kind: 'source',
        retention: 'transient',
        saveKind: 'generic',
    });
}
