// Bundled by pdfjsPackagedAsar.test.ts into `<Resources>/app.asar/dist-electron/`
// and run there by the repository's Electron binary as Node
// (ELECTRON_RUN_AS_NODE=1) from an empty or `/` working directory. The bundle
// aliases `electron` to a stub whose app reports `isPackaged: true`, so this
// process plays the packaged main process: the real PDF.js owner resolves the
// snapshot inside the real archive, and the real search code starts the
// unpacked pdf-text worker bundle.
import {readFile, writeFile} from 'node:fs/promises';
import {dirname} from 'node:path';
import {fileURLToPath} from 'node:url';
import {probePdfjsOcrPageBatches, streamPdfjsPageTexts} from '@electron/features/search/pdfPageTexts';
import {getBundledPdfjsSnapshot} from '@electron/pdf/pdfjsAssets';
import {getErrorMessage} from '@electron/utils/error';
import {resolveUnpackedWorkerPath, runResultWorkerTask} from '@electron/utils/workerTask';
import {WORKER_BUNDLES_BY_ID} from '@electron-worker-bundles/electronWorkerBundles.js';

interface IHarnessInput {
    resourcesPath: string;
    outputPath: string;
    textPdfPath?: string;
    cjkPdfPath?: string;
}

interface IHarnessPage {
    pageNumber: number;
    text: string;
}

async function readPages(pdfPath: string): Promise<IHarnessPage[]> {
    const pages: IHarnessPage[] = [];
    for await (const page of streamPdfjsPageTexts(pdfPath, {}, undefined, {purpose: 'catalog'})) {
        pages.push({pageNumber: page.pageNumber, text: page.text});
    }
    return pages;
}

async function captureWorkerError(workerPath: string, workerData: Record<string, unknown>) {
    try {
        await runResultWorkerTask({
            workerPath,
            workerData,
            invalidPayloadMessage: 'PDF text worker returned an invalid payload',
            createWorkerExitError: (code) => new Error(`PDF text worker exited with code ${code}`),
            // Page messages are progress; the result frame must reach the task.
            onProgressMessage: (message) => typeof message === 'object' && message !== null && 'type' in message && message.type === 'page',
        });
        return null;
    } catch (error) {
        return getErrorMessage(error);
    }
}

async function run() {
    const inputPath = process.argv[2];
    if (!inputPath) {
        throw new Error('Usage: pdfjs-packaged-asar-harness.mjs <input.json>');
    }
    const input = JSON.parse(await readFile(inputPath, 'utf8')) as IHarnessInput;
    // Electron sets this to its own Resources folder; the fixture archive stands in for the app's.
    Object.defineProperty(process, 'resourcesPath', {value: input.resourcesPath, configurable: true, writable: true});
    const bundleDir = dirname(fileURLToPath(import.meta.url));
    const report: Record<string, unknown> = {
        cwd: process.cwd(),
        bundleDir,
    };
    try {
        const snapshot = getBundledPdfjsSnapshot();
        report.snapshot = {...snapshot};
        // The same lookup search uses for its worker: the bundle sits inside app.asar.
        const workerPath = resolveUnpackedWorkerPath(bundleDir, WORKER_BUNDLES_BY_ID['pdf-text'].fileName);
        report.workerPath = workerPath;

        if (input.textPdfPath) {
            report.textPages = await readPages(input.textPdfPath);
            const warnings: string[] = [];
            const probe = await probePdfjsOcrPageBatches({
                pdfPath: input.textPdfPath,
                batches: [{firstPage: 1, lastPage: 1}],
                timeoutMs: 60_000,
                maxOutputBytes: 1024 * 1024,
                signal: new AbortController().signal,
                onWarning: (message) => warnings.push(message),
            });
            report.probe = {entries: [...probe.entries()], warnings};
            // Wiring errors the worker must reject rather than read around.
            report.packagedPdfDirAsRootError = await captureWorkerError(workerPath, {
                pdfPath: input.textPdfPath,
                pdfjsAssetRoot: snapshot.baseDir,
                purpose: 'catalog',
            });
            report.missingRootError = await captureWorkerError(workerPath, {
                pdfPath: input.textPdfPath,
                purpose: 'catalog',
            });
        }
        if (input.cjkPdfPath) {
            report.cjkPages = await readPages(input.cjkPdfPath);
        }
    } catch (error) {
        report.error = getErrorMessage(error);
    }
    await writeFile(input.outputPath, JSON.stringify(report));
}

await run();
