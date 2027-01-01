import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import { encodeBase64, readScratchFileState, resetScratchDirectory, SCRATCH, scratchDirectory } from './acceptanceHelpers';

async function fixture(name: string) {
    const response = await fetch(`/fixtures/${name}`);
    if (!response.ok) {
        throw new Error(`Missing fixture ${name}`);
    }
    return new Uint8Array(await response.arrayBuffer());
}

async function storeFile(name: string) {
    return (await (await scratchDirectory()).getFileHandle(name)).getFile();
}

Reflect.set(globalThis, '__evbImageCombineHostAcceptance', {
    reset: resetScratchDirectory,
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
                output: await readScratchFileState(output),
                base64: encodeBase64(new Uint8Array(await file.arrayBuffer())),
            };
        } catch (error) {
            return { error: error instanceof Error ? error.name : String(error), output: await readScratchFileState(output) };
        }
    },
    async combineFixturesInMemory(names: string[], imagePageWidthPoints?: number) {
        const inputs = await Promise.all(names.map(async (name) => new Blob([await fixture(name)])));
        const { output } = await runBrowserEngine(
            { kind: 'images-to-pdf', options: { names, ...(imagePageWidthPoints ? { imagePageWidthPoints } : {}) } },
            inputs,
        );
        return { base64: encodeBase64(new Uint8Array(await output!.arrayBuffer())) };
    },
});
