// fallow-ignore-file unused-file -- bundled by browserScanCleanupLosslessAcceptance.test.ts.

import { createBrowserScanCleanupScratch } from '@app/platform/browser-api/browserScanCleanupScratch';
import { loadBrowserPdfDocument } from '@app/platform/browser-api/loadBrowserPdfDocument';
import { runBrowserScanCleanupConversion } from '@app/platform/browser-api/runBrowserScanCleanupConversion';
import { opfsFileHandle } from '@app/platform/browser/opfsFileHandle';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import type { IBrowserScanCleanupSource } from '@app/platform/browser-api/browserScanCleanupJob';
import type { IBrowserPageOpsWorkerResultMap } from '@contracts/browserPageOpsWorker';
import { reduceScanCleanupRasterRows } from '@evb/scan-cleanup/core/sourceRasterFacts';
import { SCAN_CLEANUP_OVERLAY, scanCleanupLosslessFixture } from '@tests/helpers/scanCleanupLosslessFixture';

type TScenario = 'split-small' | 'split-large' | 'overlay' | 'noop' | 'quota' | 'cancel' | 'too-large' | 'memory';

async function documents() {
    const root = await navigator.storage.getDirectory();
    try {
        const dir = await root.getDirectoryHandle('documents');
        return Array.fromAsync((dir as unknown as { keys(): AsyncIterable<string> }).keys());
    } catch (error) {
        if (error instanceof DOMException && error.name === 'NotFoundError') {
            return [];
        }
        throw error;
    }
}

async function run(scenario: TScenario) {
    const initialDocuments = await documents();
    if (scenario === 'memory') {
        Object.defineProperty(navigator.storage, 'getDirectory', { value: undefined, configurable: true });
    }
    const keepsFiles = await browserDocumentStore.keepsFiles();
    const large = scenario === 'split-large' || scenario === 'overlay' || scenario === 'noop';
    const splitting = scenario.startsWith('split') || scenario === 'memory';
    const makeLosslessRequest = splitting || scenario === 'cancel' || scenario === 'quota';
    const fixture = scanCleanupLosslessFixture();
    const source =
        large || scenario === 'too-large'
            ? document.querySelector<HTMLInputElement>('#fixture')!.files![0]!
            : new Blob(
                  fixture.segments.map(({ bytes }) => bytes),
                  { type: 'application/pdf' },
              );
    let sourcePdf: Awaited<ReturnType<typeof loadBrowserPdfDocument>> | undefined;
    const blank = scanCleanupLosslessFixture({ withText: false });
    const target = new Blob(
        blank.segments.map(({ bytes }) => bytes),
        { type: 'application/pdf' },
    );
    const controller = new AbortController();
    const faults = new BroadcastChannel('scan-cleanup-test-sink');
    const faultEvents: unknown[] = [];
    faults.onmessage = ({ data }) => {
        faultEvents.push(data);
        if (scenario === 'cancel') {
            controller.abort(new DOMException('Canceled with the OPFS sink locked', 'AbortError'));
        }
    };

    const targetSizes = new Set([source.size, target.size]);
    const originalArrayBuffer = Blob.prototype.arrayBuffer;
    const wholeReads: number[] = [];
    Blob.prototype.arrayBuffer = function () {
        if (targetSizes.has(this.size)) {
            wholeReads.push(this.size);
            return Promise.reject(new Error('The source must be read by range'));
        }
        return originalArrayBuffer.call(this);
    };
    const writerResults: Array<IBrowserPageOpsWorkerResultMap['splitPagesFile']> = [];
    let scratchPath: string | null = null;
    let terminatedWriters = 0;
    const workers = globalThis.Worker;
    globalThis.Worker = class extends workers {
        private isWriter = false;
        public constructor(url: string | URL, options?: WorkerOptions) {
            const instrumented = new URL(url, location.href);
            const pageOps = instrumented.pathname.endsWith('/browserPageOps.worker.ts');
            if (pageOps && (scenario === 'cancel' || scenario === 'quota')) {
                instrumented.searchParams.set('fault', scenario);
            }
            super(instrumented, options);
            if (pageOps) {
                this.addEventListener('message', ({ data }) => {
                    if (data.type === 'splitPagesFile' || data.type === 'overlayTextFile') {
                        const result = data.data;
                        if (result) {
                            const { data: _bytes, ...report } = result;
                            writerResults.push(report);
                        }
                    }
                });
            }
        }

        public override postMessage(message: unknown, options?: Transferable[] | StructuredSerializeOptions) {
            const request = message as { type?: string; payload?: { output: string | null } };
            if (request.type === 'splitPagesFile' || request.type === 'overlayTextFile') {
                this.isWriter = true;
                scratchPath = request.payload!.output;
            }
            if (Array.isArray(options)) {
                super.postMessage(message, options);
            } else {
                super.postMessage(message, options);
            }
        }

        public override terminate() {
            terminatedWriters += Number(this.isWriter);
            super.terminate();
        }
    };

    const scratch = createBrowserScanCleanupScratch();
    let release = scratch.release;
    let wholeSourceReads = 0;
    try {
        let pdf: Blob;
        if (makeLosslessRequest) {
            // Opening the document creates the same page-ops worker that later
            // owns the output sink. Instrument it before the first range read.
            sourcePdf = await loadBrowserPdfDocument(source);
            const scanSource: IBrowserScanCleanupSource = {
                ref: '/source.pdf',
                revision: 'fixture',
                source,
                pageSizes: [{ pageNumber: 1, xPoints: 0, yPoints: 0, widthPoints: 240, heightPoints: 160, rotation: 0 }],
                pageOpsEngineSha256: null,
                incompleteRasterPages: new Set(),
                rasterFacts: reduceScanCleanupRasterRows([]),
                annotatedPages: new Set(),
                pdf: sourcePdf,
            };
            const result = await runBrowserScanCleanupConversion({
                request: {
                    sourcePdfPath: scanSource.ref,
                    outputPdfPath: '',
                    options: {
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
                    },
                },
                source: scanSource,
                readSource: async () => {
                    wholeSourceReads += 1;
                    throw new Error('The source must be read by range');
                },
                signal: controller.signal,
                onProgress: () => undefined,
            });
            pdf = result.pdf;
            release = result.release;
        } else {
            const pages = SCAN_CLEANUP_OVERLAY.pages.map((page) => (scenario === 'noop' ? { ...page, linkOnly: true } : page));
            pdf = (await scratch.overlayText(target, source, { pages }, { signal: controller.signal })).pdf;
        }
        const lastWrite = writerResults.at(-1);
        const appendedTo = lastWrite?.status === 'written' ? lastWrite.appendedTo : 0;
        // Keep the test itself range-backed for a large output. Return just the suffix and probes of the retained base.
        const tail = [...new Uint8Array(await originalArrayBuffer.call(pdf.slice(appendedTo)))];
        const start = await pdf.slice(0, 16).text();
        const baseEnd = appendedTo > 0 ? await pdf.slice(appendedTo - 18, appendedTo).text() : null;
        const base = makeLosslessRequest ? source : target;
        const prefixMatches =
            appendedTo === 0 ||
            (start === (await base.slice(0, 16).text()) && baseEnd === (await base.slice(appendedTo - 18, appendedTo).text()));
        const scratchDuring = browserDocumentStore.openEntries().length;
        const scratchBytes = scratchPath === null ? null : (await (await opfsFileHandle(scratchPath)).getFile()).size;
        const targetPrefix = makeLosslessRequest ? null : [...new Uint8Array(await originalArrayBuffer.call(pdf.slice(0, target.size)))];
        await release();
        return {
            start,
            baseEnd,
            tail,
            size: pdf.size,
            sourceSize: source.size,
            targetSize: target.size,
            scratchDuring,
            scratchBytes,
            prefixMatches,
            targetPrefix,
        };
    } catch (error) {
        if (!(error instanceof Error)) {
            throw error;
        }
        return { error: { name: error.name, message: error.message, code: Reflect.get(error, 'code') } };
    } finally {
        await release();
        await sourcePdf?.loadingTask.destroy();
        globalThis.Worker = workers;
        Blob.prototype.arrayBuffer = originalArrayBuffer;
        faults.close();
        if (scenario === 'memory') {
            Reflect.deleteProperty(navigator.storage, 'getDirectory');
        }
        Reflect.set(globalThis, '__scanCleanupEvidence', {
            initialDocuments,
            afterDocuments: await documents(),
            openEntries: browserDocumentStore.openEntries().length,
            keepsFiles,
            wholeReads,
            wholeSourceReads,
            writerResults,
            terminatedWriters,
            faultEvents,
        });
    }
}
Reflect.set(globalThis, '__runScanCleanupLossless', run);
