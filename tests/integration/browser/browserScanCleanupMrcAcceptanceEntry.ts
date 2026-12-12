// fallow-ignore-file unused-file -- bundled by browserScanCleanupMrcAcceptance.test.ts.

import {
    extractBrowserBatchMrcLayers,
    extractBrowserPreviewMrcLayers,
    planBrowserMrcLayerExtraction,
} from '@app/platform/browser-api/browserScanCleanupMrcLayers';
import { runBrowserPageOpsWorkerRequest } from '@app/platform/browser-api/browserPageOpsWorkerClient';
import {
    runBrowserScanCleanupWorkerRequest,
    type TBrowserScanCleanupEngineRole,
} from '@app/platform/browser-api/browserScanCleanupWorkerClient';
import type { IBrowserScanCleanupSource } from '@app/platform/browser-api/browserScanCleanupJob';
import type { TScanCleanupWasmOutcome } from '@contracts/scan-cleanup/browserScanCleanupWorker';
import { resolveScanCleanupInkCalibration } from '@contracts/scan-cleanup/scanCleanupInkCalibration';
import type { IPdfPageSize } from '@evb/scan-cleanup/core/types';

/*
 * Browser Scan Cleanup's compact MRC reads and ink calibration through the
 * app's real worker clients: the page-ops worker reads the revision Blob by
 * `FileReaderSync` ranges (ops 46, 47, 49) and the cleanup worker runs ops 4
 * and 5 on whichever build this page selects (Host A, or Host B when the page
 * is cross-origin isolated).
 */

const SESSION_ID = 9;
const POINTS = 72;

async function sha256(bytes: Uint8Array) {
    const digest = new Uint8Array(await crypto.subtle.digest('SHA-256', new Uint8Array(bytes)));
    return Array.from(digest, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

function unwrap<TResult>(outcome: TScanCleanupWasmOutcome<TResult>): TResult {
    if (outcome.status === 'failed') {
        throw new Error(`${outcome.error.code}: ${outcome.error.message}`);
    }
    return outcome.result;
}

function alignedPageSize(pageNumber: number): IPdfPageSize {
    return {
        pageNumber,
        xPoints: 0,
        yPoints: 0,
        widthPoints: POINTS,
        heightPoints: POINTS,
        rotation: 0,
    };
}

async function run(pageCount: number) {
    const blob = new Blob([await (await fetch('/fixture.pdf')).arrayBuffer()], { type: 'application/pdf' });
    const source = {
        ref: '/fixture.pdf',
        revision: 'rev-acceptance',
        source: blob,
        sessionId: SESSION_ID,
    } as unknown as IBrowserScanCleanupSource;
    const signal = new AbortController().signal;
    const pageNumbers = Array.from({ length: pageCount }, (_, index) => index + 1);
    const plans = await planBrowserMrcLayerExtraction(source, pageNumbers, { signal, admissionPriority: 'batch' });
    const layers = new Map<number, NonNullable<Awaited<ReturnType<typeof extractBrowserBatchMrcLayers>>>>();
    const digests: Record<string, { selection: string; background: string; foreground: string }> = {};
    for (const plan of plans.values()) {
        const read = await extractBrowserBatchMrcLayers(source, plan, { signal, admissionPriority: 'batch' });
        if (read !== null) {
            layers.set(plan.pageNumber, read);
            digests[String(plan.pageNumber)] = {
                selection: await sha256(read.trustedMrc.selection),
                background: await sha256(read.trustedMrc.background),
                foreground: await sha256(read.foreground),
            };
        }
    }
    const preview = await extractBrowserPreviewMrcLayers(source, alignedPageSize(1), signal);

    const identities: Array<{ sha256: string; role: TBrowserScanCleanupEngineRole }> = [];
    const onIdentity = (engineSha256: string, role: TBrowserScanCleanupEngineRole) => identities.push({ sha256: engineSha256, role });
    const accepted = [...layers.keys()].sort((left, right) => left - right);
    const limits = { maxPixels: 160_000_000, maxDimensionPx: 40_000 };
    const trustedMrcOf = (pageNumber: number) => ({
        selectionKey: `${String(pageNumber)}:selection`,
        backgroundKey: `${String(pageNumber)}:background`,
        loadTrustedMrc: () => {
            const read = layers.get(pageNumber)!;
            return {
                selection: new Uint8Array(read.trustedMrc.selection),
                selectionEncoding: read.trustedMrc.selectionEncoding,
                background: new Uint8Array(read.trustedMrc.background),
            };
        },
    });
    const startedAt = performance.now();
    const calibration = await resolveScanCleanupInkCalibration({
        pages: accepted.map((pageNumber) => ({
            sourcePageIndex: pageNumber - 1,
            outputMode: 'bw',
            sourceHasBilevelLayer: true,
            thickness: 0,
            ...limits,
            trustedMrc: trustedMrcOf(pageNumber),
        })),
        inkCalibrationPages: accepted.map((pageNumber) => ({ sourcePageIndex: pageNumber - 1, ...limits, ...trustedMrcOf(pageNumber) })),
        engine: {
            sampleInk: async (request, laneSignal) =>
                unwrap(await runBrowserScanCleanupWorkerRequest('sample-ink', request, laneSignal ?? signal, onIdentity, 2)).sample,
            reduceInkPrior: async (request, laneSignal) =>
                unwrap(await runBrowserScanCleanupWorkerRequest('reduce-ink-prior', request, laneSignal ?? signal, onIdentity, 1))
                    .documentInkPrior,
        },
        concurrency: 2,
        signal,
    });
    const calibrationMs = Math.round(performance.now() - startedAt);
    await runBrowserPageOpsWorkerRequest(
        'inspectScanCleanupPdf',
        { data: new Uint8Array(0), pages: [], closeSession: SESSION_ID },
        { dedicated: true, requireWorker: true },
    );
    return {
        crossOriginIsolated: globalThis.crossOriginIsolated === true,
        planned: [...plans.keys()].sort((left, right) => left - right),
        accepted,
        digests,
        preview:
            preview === null
                ? null
                : {
                      selectionEncoding: preview.trustedMrc.selectionEncoding,
                      foreground: await sha256(preview.foreground),
                      backgroundDpi: preview.backgroundDpi,
                      foregroundDpi: preview.foregroundDpi,
                  },
        roles: [...new Set(identities.map((identity) => identity.role))],
        engineSha256s: [...new Set(identities.map((identity) => identity.sha256))],
        priorStatus: calibration.resolvedDocumentInkPrior?.status ?? null,
        pageInkConsistencies: calibration.pageInkConsistencies,
        calibrationMs,
    };
}

Reflect.set(globalThis, '__evbRunScanCleanupMrcAcceptance', run);
