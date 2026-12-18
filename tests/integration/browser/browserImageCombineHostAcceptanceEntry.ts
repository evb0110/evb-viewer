import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';

const SCRATCH = 'scratch';

async function scratchDirectory() {
    return (await navigator.storage.getDirectory()).getDirectoryHandle(SCRATCH, { create: true });
}

async function fixture(name: string) {
    const response = await fetch(`/fixtures/${name}`);
    if (!response.ok) {
        throw new Error(`Missing fixture ${name}`);
    }
    return new Uint8Array(await response.arrayBuffer());
}

function toBase64(bytes: Uint8Array) {
    let binary = '';
    for (let offset = 0; offset < bytes.byteLength; offset += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    return btoa(binary);
}

async function storeFile(name: string) {
    return (await (await scratchDirectory()).getFileHandle(name)).getFile();
}

/** Whether another context may open the file: a held sync access handle refuses a writable. */
async function isUnlocked(name: string) {
    const handle = await (await scratchDirectory()).getFileHandle(name);
    try {
        const writable = await handle.createWritable({ keepExistingData: true });
        await writable.abort();
        return true;
    } catch (error) {
        return `${(error as Error).name}: ${(error as Error).message}`;
    }
}

/** The store file's size and whether it is free, or null for a file the combine never created. */
async function storeFileState(name: string) {
    const exists = await (
        await scratchDirectory()
    )
        .getFileHandle(name)
        .then(() => true)
        .catch(() => false);
    return exists ? { size: (await storeFile(name)).size, unlocked: await isUnlocked(name) } : null;
}

Reflect.set(globalThis, '__evbImageCombineHostAcceptance', {
    async reset() {
        await (await navigator.storage.getDirectory()).removeEntry(SCRATCH, { recursive: true }).catch(() => undefined);
        await scratchDirectory();
    },
    async combineFixtures(names: string[], output: string) {
        const inputs = await Promise.all(names.map(async (name) => new Blob([await fixture(name)])));
        const progress: Array<[number, number]> = [];
        try {
            const result = await runBrowserEngine({ kind: 'images-to-pdf', options: { names } }, inputs, {
                outputPath: `${SCRATCH}/${output}`,
                onProgress: (done, total) => progress.push([done, total]),
            });
            const file = await storeFile(output);
            return {
                pageCount: result.report.pageCount,
                progress,
                output: await storeFileState(output),
                base64: toBase64(new Uint8Array(await file.arrayBuffer())),
            };
        } catch (error) {
            return { error: error instanceof Error ? error.name : String(error), output: await storeFileState(output) };
        }
    },
    async combineFixturesInMemory(names: string[], imagePageWidthPoints?: number) {
        const inputs = await Promise.all(names.map(async (name) => new Blob([await fixture(name)])));
        const { output } = await runBrowserEngine(
            { kind: 'images-to-pdf', options: { names, ...(imagePageWidthPoints ? { imagePageWidthPoints } : {}) } },
            inputs,
        );
        return { base64: toBase64(new Uint8Array(await output!.arrayBuffer())) };
    },
});
