// fallow-ignore-file unused-file -- bundled by browserScanCleanupLosslessAcceptance.test.ts.

import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import type { IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { scanCleanupLosslessFixture } from '@tests/helpers/scanCleanupLosslessFixture';

const SCRATCH = 'scratch';

export interface ILosslessScenarioInput {
    fixture: 'small' | 'navigation' | 'padded' | 'multipage';
    outputName: string | null;
    settings?: Partial<IScanCleanupOptions>;
    abortAfterProgress?: number;
}

function defaultLosslessSettings(overrides?: Partial<IScanCleanupOptions>): IScanCleanupOptions {
    return {
        preserveOriginalQuality: true,
        layoutMode: 'auto',
        outputMode: 'auto',
        readingOrder: 'ltr',
        thickness: 0,
        crop: false,
        matchPageSize: false,
        pageAlignment: 'top-center',
        marginsMm: { leftMm: 0, topMm: 0, rightMm: 0, bottomMm: 0 },
        despeckle: false,
        skipBlankPages: false,
        pageOverrides: {},
        ...overrides,
    };
}

function toBase64(bytes: Uint8Array) {
    let binary = '';
    for (let offset = 0; offset < bytes.byteLength; offset += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    return binary.length === 0 ? '' : btoa(binary);
}

async function scratchDirectory() {
    return (await navigator.storage.getDirectory()).getDirectoryHandle(SCRATCH, { create: true });
}

async function isUnlocked(name: string): Promise<true | string> {
    const handle = await (await scratchDirectory()).getFileHandle(name);
    try {
        const writable = await handle.createWritable({ keepExistingData: true });
        await writable.abort();
        return true;
    } catch (error) {
        return error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    }
}

async function storeFileState(name: string) {
    const dir = await scratchDirectory();
    try {
        const handle = await dir.getFileHandle(name);
        const file = await handle.getFile();
        return { size: file.size, unlocked: await isUnlocked(name) };
    } catch {
        return null;
    }
}

async function loadFixtureBlob(fixture: ILosslessScenarioInput['fixture']) {
    if (fixture === 'small') {
        const built = scanCleanupLosslessFixture();
        return new Blob(
            built.segments.map(({ bytes }) => bytes),
            { type: 'application/pdf' },
        );
    }
    const response = await fetch(`/fixtures/${fixture}.pdf`);
    if (!response.ok) {
        throw new Error(`Missing fixture ${fixture}.pdf (${String(response.status)})`);
    }
    return response.blob();
}

const scenarios = {
    async reset() {
        await (await navigator.storage.getDirectory()).removeEntry(SCRATCH, { recursive: true }).catch(() => undefined);
        await scratchDirectory();
    },

    async estimate() {
        return navigator.storage.estimate();
    },

    async convert(input: ILosslessScenarioInput) {
        const source = await loadFixtureBlob(input.fixture);
        const wholeMainThreadReads: number[] = [];
        const originalArrayBuffer = Blob.prototype.arrayBuffer;
        Blob.prototype.arrayBuffer = function (this: Blob) {
            if (this === source) {
                wholeMainThreadReads.push(this.size);
                return Promise.reject(new Error('The lossless source Blob must be read by range in the engine worker'));
            }
            return originalArrayBuffer.call(this);
        };

        const controller = new AbortController();
        const progress: Array<[number, number]> = [];
        try {
            const outputPath = input.outputName === null ? undefined : `${SCRATCH}/${input.outputName}`;
            const { output, report } = await runBrowserEngine<'scan-convert'>(
                {
                    kind: 'scan-convert',
                    options: {
                        settings: defaultLosslessSettings(input.settings),
                    },
                },
                [source],
                {
                    ...(outputPath === undefined ? {} : { outputPath }),
                    signal: controller.signal,
                    onProgress: (completed, total) => {
                        progress.push([completed, total]);
                        if (input.abortAfterProgress !== undefined && completed >= input.abortAfterProgress) {
                            controller.abort(new DOMException('Canceled lossless scan cleanup', 'AbortError'));
                        }
                    },
                },
            );
            const outputBlob =
                input.outputName !== null ? await (await (await scratchDirectory()).getFileHandle(input.outputName)).getFile() : output;
            if (!outputBlob) {
                throw new Error('Scan cleanup produced no output PDF');
            }
            const bytes = new Uint8Array(await originalArrayBuffer.call(outputBlob));
            return {
                size: bytes.byteLength,
                base64: toBase64(bytes),
                summary: report.summary ?? null,
                resolvedPlanSha256: report.resolvedPlanSha256 ?? null,
                progress,
                wholeMainThreadReads,
                outputFile: input.outputName === null ? null : await storeFileState(input.outputName),
            };
        } catch (error) {
            return {
                error:
                    error instanceof Error || error instanceof DOMException
                        ? { name: error.name, message: error.message }
                        : { name: 'Error', message: String(error) },
                progress,
                wholeMainThreadReads,
                outputFile: input.outputName === null ? null : await storeFileState(input.outputName),
            };
        } finally {
            Blob.prototype.arrayBuffer = originalArrayBuffer;
        }
    },
};

Reflect.set(globalThis, '__runScanCleanupLossless', scenarios);
