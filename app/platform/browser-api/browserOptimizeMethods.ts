import type {
    IDocumentsFileCapability,
    IPdfOptimizeOptions,
    TPreparedPdfOptimizeCandidateSave,
    TPreparedPdfOptimizeCopy,
} from '@contracts/electronApiDocuments';
import { isPdfOptimizePreset, PDF_OPTIMIZE_SETTINGS_OVERRIDES_SCHEMA } from '@contracts/electronApiDocuments';
import { captureOptimizeDraftSampleArgs, cancelRequestArgs } from '@contracts/documentsPlatformFeatureSchemas';
import type { TRequestId } from '@contracts/shared';
import { getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { buildPdfSaveTypes } from '@app/platform/browser-api/browserFileAccepts';
import { getOptimizedPdfName } from '@app/platform/browser-api/browserFileName';
import { pickSaveTarget } from '@app/platform/browser-api/browserFilePickerAdapter';
import * as v from 'valibot';

type TPickedSaveTarget = Awaited<ReturnType<typeof pickSaveTarget>>;
type TBrowserOptimizeMethods = Required<
    Pick<
        IDocumentsFileCapability,
        | 'optimizePdfAsCopy'
        | 'prepareOptimizePdfAsCopy'
        | 'inspectPdfForOptimization'
        | 'prepareOptimizedPdfCandidate'
        | 'saveOptimizedPdfCandidate'
        | 'prepareSaveOptimizedPdfCandidate'
        | 'discardOptimizedPdfCandidate'
        | 'cancelPdfOptimize'
        | 'renderOptimizedPdfPreviewPair'
        | 'capturePdfOptimizeDraftSample'
        | 'cancelPdfOptimizeDraftSample'
    >
>;

const draftCaptures = new Map<TRequestId, AbortController>();

/** The optimizer loads on first use; these methods are bound eagerly. */
function loadOptimizer() {
    return import('@app/platform/browser-api/optimizeBrowserPdfAsCopy');
}

/**
 * Opens the Optimize picker now, in the caller's task, so a click's user
 * activation reaches it: no await precedes the picker call.
 */
function pickOptimizeTarget(nameFrom: string) {
    return pickSaveTarget({
        suggestedName: getOptimizedPdfName(getBrowserDocumentFileName(nameFrom)),
        pickerTypes: buildPdfSaveTypes(),
    });
}

/** The preset and the reader's overrides, checked for kind; the optimizer bounds them. */
function readOptimizeOptions(options: unknown): IPdfOptimizeOptions {
    const request = options as Partial<IPdfOptimizeOptions> | undefined;
    if (!isPdfOptimizePreset(request?.preset)) {
        throw new Error('Invalid PDF optimize options');
    }
    if (request.settings === undefined) {
        return { preset: request.preset };
    }
    const settings = v.safeParse(PDF_OPTIMIZE_SETTINGS_OVERRIDES_SCHEMA, request.settings);
    if (!settings.success) {
        throw new Error('Invalid PDF optimize settings');
    }
    return {
        preset: request.preset,
        settings: settings.output,
    };
}

/** Optimize bound to the target it was picked for; it owns nothing else. */
function bindOptimizeTarget(target: TPickedSaveTarget): TPreparedPdfOptimizeCopy {
    return async (path, options, requestId, revisionOptions, signal) => {
        const optimizeOptions = readOptimizeOptions(options);
        const { optimizeBrowserPdfAsCopy } = await loadOptimizer();
        return optimizeBrowserPdfAsCopy(path, optimizeOptions, requestId, revisionOptions, {
            target,
            ...(signal ? { signal } : {}),
        });
    };
}

/** A candidate's save bound to the target picked in the Save Copy gesture. */
function bindOptimizedCandidateSave(target: TPickedSaveTarget): TPreparedPdfOptimizeCandidateSave {
    return async (path, candidateId, revisionOptions) => {
        const { saveBrowserOptimizedPdfCandidate } = await loadOptimizer();
        return saveBrowserOptimizedPdfCandidate(path, candidateId, revisionOptions, target);
    };
}

/**
 * The browser's Optimize PDF methods. The ones that pick a file open the
 * picker synchronously, inside the caller's gesture, before the optimizer
 * loads.
 */
export const browserOptimizeMethods: TBrowserOptimizeMethods = {
    optimizePdfAsCopy: (path, options, requestId, revisionOptions) =>
        pickOptimizeTarget(path).then((target) => bindOptimizeTarget(target)(path, options, requestId, revisionOptions)),
    prepareOptimizePdfAsCopy: (nameFrom) =>
        pickOptimizeTarget(nameFrom).then((target) => (target.canceled ? null : bindOptimizeTarget(target))),
    inspectPdfForOptimization: async (path, revisionOptions) =>
        (await loadOptimizer()).inspectBrowserPdfForOptimization(path, revisionOptions),
    prepareOptimizedPdfCandidate: async (path, options, requestId, revisionOptions) => {
        const optimizeOptions = readOptimizeOptions(options);
        return (await loadOptimizer()).prepareBrowserOptimizedPdfCandidate(path, optimizeOptions, requestId, revisionOptions);
    },
    saveOptimizedPdfCandidate: (path, candidateId, revisionOptions) =>
        pickOptimizeTarget(path).then((target) => bindOptimizedCandidateSave(target)(path, candidateId, revisionOptions)),
    prepareSaveOptimizedPdfCandidate: (nameFrom) =>
        pickOptimizeTarget(nameFrom).then((target) => (target.canceled ? null : bindOptimizedCandidateSave(target))),
    discardOptimizedPdfCandidate: async (candidateId) => (await loadOptimizer()).discardBrowserOptimizedPdfCandidate(candidateId),
    cancelPdfOptimize: async (requestId) => (await loadOptimizer()).cancelBrowserPdfOptimize(requestId),
    renderOptimizedPdfPreviewPair: async (path, candidateId, pageNumber) =>
        (await loadOptimizer()).renderBrowserOptimizedPdfPreviewPair(path, candidateId, pageNumber),
    capturePdfOptimizeDraftSample: async (...args) => {
        const [path, pageNumber, requestId, revisionToken] = v.parse(captureOptimizeDraftSampleArgs, args);
        if (draftCaptures.has(requestId)) {
            return null;
        }
        const controller = new AbortController();
        draftCaptures.set(requestId, controller);
        try {
            const { captureBrowserPdfOptimizeDraftSample } = await loadOptimizer();
            return await captureBrowserPdfOptimizeDraftSample(path, pageNumber, revisionToken, controller.signal);
        } catch (error) {
            if (controller.signal.aborted) {
                return null;
            }
            throw error;
        } finally {
            draftCaptures.delete(requestId);
        }
    },
    cancelPdfOptimizeDraftSample: async (...args) => {
        const [requestId] = v.parse(cancelRequestArgs, args);
        const controller = draftCaptures.get(requestId);
        controller?.abort();
        return { canceled: controller !== undefined };
    },
};
