import {
    combineBrowserImageFilesIntoStoreFile,
    runBrowserPdfCombineWorkerRequest,
} from '@app/platform/browser-api/browserPdfCombineWorkerClient';
import type {IBrowserPdfCombineFileInput} from '@contracts/browserPdfCombineWorker';

const SCRATCH = 'scratch';
const COMMENT_SEGMENT_BYTES = 65537;

async function scratchDirectory() {
    return (await navigator.storage.getDirectory()).getDirectoryHandle(SCRATCH, {create: true});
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
        const writable = await handle.createWritable({keepExistingData: true});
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
    return exists ? {size: (await storeFile(name)).size, unlocked: await isUnlocked(name)} : null;
}

/**
 * `count` JPEGs stored as store files, each the fixture after `segments` comment segments, as padded scans: the
 * combine reads them as it reads stored documents, by range from disk.
 */
async function storedPaddedJpegs(count: number, segments: number) {
    const jpeg = await fixture('tiny.jpg');
    const perWrite = 128;
    const block = new Uint8Array(COMMENT_SEGMENT_BYTES * perWrite).fill(0x41);
    for (let index = 0; index < perWrite; index += 1) {
        block.set([0xff, 0xfe, 0xff, 0xff], index * COMMENT_SEGMENT_BYTES);
    }
    const inputs: IBrowserPdfCombineFileInput[] = [];
    for (let index = 0; index < count; index += 1) {
        const name = `scan-${index + 1}.jpg`;
        const handle = await (await scratchDirectory()).getFileHandle(name, {create: true});
        const writable = await handle.createWritable();
        await writable.write(jpeg.subarray(0, 2));
        for (let written = 0; written < segments; written += perWrite) {
            await writable.write(block.subarray(0, Math.min(perWrite, segments - written) * COMMENT_SEGMENT_BYTES));
        }
        await writable.write(jpeg.subarray(2));
        await writable.close();
        inputs.push({fileName: name, blob: await handle.getFile()});
    }
    return inputs;
}

async function readText(file: Blob, at: number, length: number) {
    const bytes = new Uint8Array(await file.slice(at, at + length).arrayBuffer());
    let text = '';
    for (const byte of bytes) {
        text += String.fromCharCode(byte);
    }
    return text;
}

/** An object's text up to and including the `stream` keyword line, or up to `endobj` for an object without one. */
function objectHead(text: string) {
    const stream = text.indexOf('stream\n');
    const end = text.indexOf('endobj');
    if (stream >= 0 && (end < 0 || stream < end)) {
        return text.slice(0, stream + 'stream\n'.length);
    }
    return end >= 0 ? text.slice(0, end) : text;
}

/** Checks a classic cross-reference by reading the file only where it points. */
async function verifyCrossReference(file: File, imageBytes: number) {
    const tail = await readText(file, file.size - 4096, 4096);
    const startxref = Number(/startxref\n(\d+)\n%%EOF\n$/u.exec(tail)?.[1]);
    const xref = /xref\n0 (\d+)\n([\s\S]*?)trailer/u.exec(await readText(file, startxref, file.size - startxref));
    if (!xref) {
        throw new Error('No cross-reference table');
    }
    const offsets = xref[2]!
        .trim()
        .split('\n')
        .map((line) => line.trim().split(' '))
        .filter(([, , kind]) => kind === 'n')
        .map(([offset]) => Number(offset));
    let objectsAtOffsets = 0;
    const images: Array<{length: number; startsWithSoi: boolean; endsWithEoi: boolean}> = [];
    for (const [index, offset] of offsets.entries()) {
        const head = await readText(file, offset, 512);
        if (head.startsWith(`${index + 1} 0 obj`)) {
            objectsAtOffsets += 1;
        }
        const own = objectHead(head);
        if (own.includes('/Filter /DCTDecode')) {
            const length = Number(/\/Length (\d+)/u.exec(own)?.[1]);
            const dataStart = offset + own.length;
            images.push({
                length,
                startsWithSoi: (await readText(file, dataStart, 2)) === '\xff\xd8',
                endsWithEoi: (await readText(file, dataStart + length - 2, 12)) === '\xff\xd9\nendstream',
            });
        }
    }
    return {
        startxref,
        objects: offsets.length,
        objectsAtOffsets,
        objectsPast2GiB: offsets.filter((offset) => offset > 0x7fff_ffff).length,
        pageCount: Number(/\/Count (\d+)/u.exec(tail)?.[1]),
        images,
        imagesMatchInputs:
            images.length > 0 && images.every((image) => image.length === imageBytes && image.startsWithSoi && image.endsWithEoi),
    };
}

Reflect.set(globalThis, '__evbImageCombineHostAcceptance', {
    async reset() {
        await (await navigator.storage.getDirectory()).removeEntry(SCRATCH, {recursive: true}).catch(() => undefined);
        await scratchDirectory();
    },

    /** Combines served fixtures into a store file and returns its receipt, progress, engine and bytes. */
    async combineFixtures(names: string[], output: string) {
        const inputs: IBrowserPdfCombineFileInput[] = [];
        for (const name of names) {
            inputs.push({fileName: name, blob: new Blob([await fixture(name)])});
        }
        const progress: Array<[number, number]> = [];
        let engineSha256: string | null = null;
        const result = await runBrowserPdfCombineWorkerRequest('combineImageFiles', {inputs, output: `${SCRATCH}/${output}`}, undefined, {
            onProgress: (processed, total) => progress.push([processed, total]),
            onEngineIdentity: (sha256) => {
                engineSha256 = sha256;
            },
        });
        const receipt = result.data;
        return {
            receipt,
            progress,
            engineSha256,
            output: await storeFileState(output),
            base64: receipt.status === 'written' ? toBase64(new Uint8Array(await (await storeFile(output)).arrayBuffer())) : null,
        };
    },

    /** The in-memory combine of the same fixtures, which needs no host. */
    async combineFixturesInMemory(names: string[]) {
        const inputs = [];
        for (const name of names) {
            inputs.push({fileName: name, data: await fixture(name)});
        }
        let engineSha256: string | null = null;
        const result = await runBrowserPdfCombineWorkerRequest('combinePdfs', {inputs}, undefined, {
            onEngineIdentity: (sha256) => {
                engineSha256 = sha256;
            },
        });
        return {engineSha256, base64: toBase64(result.data)};
    },

    /** Combines `count` padded JPEGs into one store file and checks it where its cross-reference points. */
    async combineAggregate(count: number, segments: number) {
        const startedAt = performance.now();
        const inputs = await storedPaddedJpegs(count, segments);
        const builtAt = performance.now();
        const progress: Array<[number, number]> = [];
        const progressAt: number[] = [];
        const receipt = await combineBrowserImageFilesIntoStoreFile(inputs, `${SCRATCH}/aggregate.pdf`, {
            onProgress: (processed, total) => {
                progress.push([processed, total]);
                progressAt.push(Date.now());
            },
        });
        const combinedAt = performance.now();
        const toEpoch = (at: number) => Math.round(performance.timeOrigin + at);
        const file = await storeFile('aggregate.pdf');
        const verified = await verifyCrossReference(file, inputs[0]!.blob.size);
        const result = {
            inputBytes: inputs.reduce((total, input) => total + input.blob.size, 0),
            receipt,
            progress,
            fileSize: file.size,
            unlocked: await isUnlocked('aggregate.pdf'),
            storeInputsMs: Math.round(builtAt - startedAt),
            combineMs: Math.round(combinedAt - builtAt),
            phases: {started: toEpoch(startedAt), inputsStored: toEpoch(builtAt), combined: toEpoch(combinedAt)},
            progressAt,
            ...verified,
        };
        await (await navigator.storage.getDirectory()).removeEntry(SCRATCH, {recursive: true});
        return result;
    },

    /** Starts a large combine, cancels it once a page is done, and reports whether the store file is free. */
    async cancelAggregate(count: number, segments: number) {
        const inputs = await storedPaddedJpegs(count, segments);
        const controller = new AbortController();
        let firstProgressAt = 0;
        const run = combineBrowserImageFilesIntoStoreFile(inputs, `${SCRATCH}/canceled.pdf`, {
            signal: controller.signal,
            onProgress: (processed) => {
                if (processed >= 1 && firstProgressAt === 0) {
                    firstProgressAt = performance.now();
                    controller.abort();
                }
            },
        });
        const outcome = await run.then(
            (receipt) => ({settled: 'resolved', receipt}),
            (error: Error) => ({settled: 'rejected', name: error.name}),
        );
        const canceledAt = performance.now();
        // The browser releases the handle once the ended worker is gone.
        let unlocked: true | string = 'not checked';
        for (let attempt = 0; attempt < 150; attempt += 1) {
            unlocked = await isUnlocked('canceled.pdf');
            if (unlocked === true) {
                break;
            }
            await new Promise((resolve) => setTimeout(resolve, 100));
        }
        const result = {
            ...outcome,
            unlocked,
            releaseMs: Math.round(performance.now() - canceledAt),
            sizeAfterCancel: (await storeFile('canceled.pdf')).size,
        };
        const root = await navigator.storage.getDirectory();
        for (let attempt = 0; attempt < 50; attempt += 1) {
            try {
                await root.removeEntry(SCRATCH, {recursive: true});
                break;
            } catch (error) {
                if (!(error instanceof DOMException && error.name === 'NoModificationAllowedError') || attempt === 49) {
                    throw error;
                }
                await new Promise((resolve) => setTimeout(resolve, 100));
            }
        }
        return result;
    },

    /** Wall times of one cold and `warm` warm combines of the fixtures, on the host engine and in memory. */
    async timeCombines(names: string[], warm: number) {
        const files: IBrowserPdfCombineFileInput[] = [];
        const bytes: Array<{fileName: string; data: Uint8Array<ArrayBuffer>}> = [];
        for (const name of names) {
            const data = await fixture(name);
            files.push({fileName: name, blob: new Blob([data])});
            bytes.push({fileName: name, data});
        }
        const time = async (run: () => Promise<unknown>) => {
            const startedAt = performance.now();
            await run();
            return Math.round((performance.now() - startedAt) * 10) / 10;
        };
        const host: number[] = [];
        const inMemory: number[] = [];
        for (let index = 0; index <= warm; index += 1) {
            host.push(
                await time(async () => {
                    const receipt = await combineBrowserImageFilesIntoStoreFile(files, `${SCRATCH}/timed.pdf`);
                    if (receipt.status !== 'written') {
                        throw new Error(`Host combine ${receipt.status}`);
                    }
                }),
            );
        }
        for (let index = 0; index <= warm; index += 1) {
            inMemory.push(
                await time(() =>
                    runBrowserPdfCombineWorkerRequest('combinePdfs', {
                        inputs: bytes.map((input) => ({...input, data: input.data.slice()})),
                    }),
                ),
            );
        }
        return {host, inMemory};
    },

    async isUnlocked(name: string) {
        return isUnlocked(name);
    },
});
