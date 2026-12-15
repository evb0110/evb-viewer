import { dirname, join } from 'node:path';
import type { TScanCleanupProgress, TScanCleanupSummary } from '@contracts/scan-cleanup/electronApiScanCleanup';
import type { IScanCleanupRuntimePolicy } from '@contracts/resourcePolicies';
import { getPdfPageCount } from '@electron/pdf/pdfPageCount';
import {
    createPdfJobDecryptScope,
    detectSourceDpiDetails,
    runWithOwnedDecryptScope,
    type IPdfJobDecryptScope,
} from '@electron/pdf/sourceDpiDetection';
import { extractPdfMrcLayers, extractPdfMrcLayersBatch } from '@evb/scan-cleanup/adapters/extractPdfMrcLayers';
import type { TWorkerLog } from '@electron/features/ocr/publicNative';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import { runNativeToolCommand } from '@electron/native-tools/runNativeToolCommand';
import { runScanCleanupQpdf } from '@electron/features/scan-cleanup/runScanCleanupQpdf';
import {
    resolvePdfImageCombineLeaseResources,
    resolvePdfImageCombineResidentBytes,
    resolvePdfImageCombineThreads,
    runWithAdmittedExecutionTimeout,
} from '@electron/native-tools/pdfImageCombineBudget';
import {
    chainJobBrokerRunContext,
    JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
    MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES,
    mainJobBroker,
    mergeTerminationProofSinks,
    resolveBatchLeaseCeiling,
    type IJobBrokerRequest,
    type IJobBrokerRunContext,
    type IJobResourceVector,
    type JobBroker,
    type TTerminationProofSink,
} from '@electron/resources/jobBroker';
import { readSystemMemoryInfo } from '@electron/resources/systemMemoryInfo';
import { getUnprovenNativeTerminationDetail, markUnprovenNativeTermination } from '@electron/utils/nativeTerminationProof';
import { runPdfImageCombineHostInWorker } from '@electron/native-tools/pdfImageCombineHostClient';
import { getPdfImageCombineHostWasmIdentity } from '@node-runtime/pdfImageCombineHostWasmRunner';
import { sha256ScanCleanupFile } from '@evb/scan-cleanup/core/sha256ScanCleanupFile';
import {
    resolveScanCleanupLiveBulkHeadroomBytes,
    resolveScanCleanupRasterSlotResidentBytes as resolveScanCleanupPreviewRasterSlotResidentBytes,
} from '@electron/features/scan-cleanup/scanCleanupRasterAdmission';
import {
    createScanCleanupHostRenderers,
    createScanCleanupOp47SessionPool,
    resolveScanCleanupHostRasterProducerIdentity,
    type IScanCleanupOp47SessionPool,
} from '@electron/features/scan-cleanup/scanCleanupHostRaster';
import {
    createScanCleanupSharedHostJobPool,
    type IScanCleanupSharedHostJobPool,
} from '@electron/features/scan-cleanup/scanCleanupSharedHostJobPool';
import {
    releaseScanCleanupEngineLeaseWorkers,
    resolveScanCleanupSingleWasmPath,
    resolveScanCleanupThreadsWasmPath,
    runScanCleanupEngineManifest,
    withScanCleanupEngineSession,
} from '@electron/features/scan-cleanup/public/scanCleanupEngine';
import { requirePublishedRaster } from '@electron/features/scan-cleanup/worker/runScanCleanupSidecar';
import { readAvailableScratchBytes } from '@evb/scan-cleanup/core/resolveRasterHandoff';
import { createPdfPageSizeStore } from '@evb/scan-cleanup/core/pdfPageSizes';
import { attachScanCleanupPageOverrideDefaults } from '@contracts/scan-cleanup/scanCleanupPageOverrides';
import { runtimeConfig } from '@electron/runtimeConfig';
import { isScanCleanupRunReportFile } from '@evb/scan-cleanup/core/preserveScanCleanupJsonEvidence';
import {
    SCAN_CLEANUP_HOST_RASTER_SENTINEL,
    type TScanCleanupRunCommand,
    type TScanCleanupRunPageOps,
    type TScanCleanupRunQpdf,
} from '@evb/scan-cleanup/core/types';
import {
    runScanCleanupConversion,
    type IRunScanCleanupPipelineDependencies,
    type IRunScanCleanupPipelineRequest,
    type IScanCleanupWorkerPaths,
} from '@evb/scan-cleanup/core/runScanCleanupConversion';

const SCAN_CLEANUP_RUN_REPORT_DIRECTORY = 'report';
const SCAN_CLEANUP_HOST_RASTER_MIN_CONVERSION_BYTES = 448 * 1024 * 1024;

const defaultHostRenderers = createScanCleanupHostRenderers();

const defaultDetectSourceDpi: IRunScanCleanupPipelineDependencies['detectSourceDpi'] = (
    pdfPath,
    log,
    signal,
    pages,
    onProgress,
    runPageOps,
    detectOptions,
) => detectSourceDpiDetails(pdfPath, log, signal, pages, onProgress, runPageOps, undefined, detectOptions);

const defaultDependencies: IRunScanCleanupPipelineDependencies = {
    evidenceDirectory: runtimeConfig.test.scanCleanupEvidenceDirectory,
    getPageCount: getPdfPageCount,
    getPageSizeStore: (pdfPath, options) => createPdfPageSizeStore(pdfPath, options),
    detectSourceDpi: defaultDetectSourceDpi,
    renderPage: defaultHostRenderers.renderPage,
    renderPagePpm: defaultHostRenderers.renderPagePpm,
    renderScanPage: defaultHostRenderers.renderScanPage,
    probeScanPageGeometry: defaultHostRenderers.probePageGeometry,
    resolveExpectedRasterBackend: defaultHostRenderers.resolveExpectedRasterBackend,
    resolveRasterProducerIdentity: () => resolveScanCleanupHostRasterProducerIdentity(),
    runSidecar: runScanCleanupEngineManifest,
    runCommand: runNativeToolCommand,
    runPageOps: runDesktopPageOpsWasm,
    runQpdf: runScanCleanupQpdf,
    getAvailableScratchBytes: readAvailableScratchBytes,
    extractMrcLayers: extractPdfMrcLayers,
    extractMrcLayersBatch: extractPdfMrcLayersBatch,
    requirePublishedRaster,
};

export interface IScanCleanupConversionPhaseBroker {
    getCurrentBrokerRun: () => IJobBrokerRunContext | undefined;
    runWithCombineLease: <T>(
        outputPageCount: number,
        signal: AbortSignal,
        work: (combineBrokerRun: IJobBrokerRunContext) => Promise<T>,
    ) => Promise<T>;
}

const DEFAULT_SCAN_CLEANUP_MRC_WRAP_TIMEOUT_MS = 10 * 60 * 1000;

/**
 * Sizes the multi-page `evb-pdf-image-combine` phase lease within broker
 * capacity, host core budget (`logicalCpus - 1` floor 1), and the host-Wasm
 * runner's 4-worker ceiling, reserving single-job headroom via
 * `resolveBatchLeaseCeiling` so concurrent previews, OCR, saves, and opens are
 * not blocked behind combine.
 */
export function resolveScanCleanupCombineLeaseResources(
    capacity: IJobResourceVector,
    outputPageCount: number,
    logicalCpus: number,
    liveMemoryHeadroomBytes?: number,
): IJobResourceVector {
    const batchCeiling = resolveBatchLeaseCeiling(capacity);
    const ioCap = Math.min(4, batchCeiling.ioWeight);
    return resolvePdfImageCombineLeaseResources({
        capacity,
        pageCount: outputPageCount,
        logicalCpus,
        reserveCpuTokens: MAIN_JOB_BROKER_MAX_SINGLE_JOB_RESOURCES.cpuTokens,
        reserveResidentBytes: resolveScanCleanupPreviewRasterSlotResidentBytes(),
        ...(liveMemoryHeadroomBytes === undefined ? {} : { liveMemoryHeadroomBytes }),
        ioWeight: ioCap,
    }).resources;
}

interface IHeldBrokerPhase {
    brokerRun: IJobBrokerRunContext;
    release: () => Promise<void>;
}

async function acquireBrokerPhase(
    broker: JobBroker,
    request: IJobBrokerRequest,
    withSession?: (brokerRun: IJobBrokerRunContext, hold: (scopedBrokerRun: IJobBrokerRunContext) => Promise<void>) => Promise<void>,
): Promise<IHeldBrokerPhase> {
    let resolveAcquired!: (brokerRun: IJobBrokerRunContext) => void;
    let rejectAcquired!: (error: unknown) => void;
    let acquiredSettled = false;
    const acquired = new Promise<IJobBrokerRunContext>((resolve, reject) => {
        resolveAcquired = (brokerRun) => {
            acquiredSettled = true;
            resolve(brokerRun);
        };
        rejectAcquired = (error) => {
            acquiredSettled = true;
            reject(error);
        };
    });
    let releaseWork!: () => void;
    const workDone = new Promise<void>((resolve) => {
        releaseWork = resolve;
    });
    let teardownError: unknown;
    let hasTeardownError = false;
    const runPromise = broker.run(request, async (brokerRun) => {
        const hold = async (effectiveBrokerRun: IJobBrokerRunContext) => {
            resolveAcquired(effectiveBrokerRun);
            await workDone;
        };
        if (withSession !== undefined) {
            await withSession(brokerRun, hold);
        } else {
            await hold(brokerRun);
        }
    });
    const settledRun = runPromise.then(
        () => undefined,
        (error: unknown) => {
            if (!acquiredSettled) {
                rejectAcquired(error);
            } else {
                teardownError = error;
                hasTeardownError = true;
            }
            return undefined;
        },
    );
    const brokerRun = await acquired;
    let released = false;
    return {
        brokerRun,
        release: async () => {
            if (!released) {
                released = true;
                releaseWork();
            }
            await settledRun;
            if (hasTeardownError) {
                throw teardownError;
            }
        },
    };
}

/**
 * Owns sequential, non-overlapping broker phases for a Scan Cleanup conversion:
 * the per-page conversion lease is released to completion at the phase boundary
 * before a combine-sized lease is acquired for multi-page `evb-pdf-image-combine`,
 * and re-acquired only after the combine lease settles. Never nests two leases.
 */
export async function runWithScanCleanupConversionPhaseBroker<T>(
    input: {
        broker: JobBroker;
        ownerId: string;
        resolveConversionResources: (liveMemoryHeadroomBytes: number | undefined) => IJobResourceVector;
        logicalCpus: number;
        signal: AbortSignal;
    },
    work: (phaseBroker: IScanCleanupConversionPhaseBroker) => Promise<T>,
): Promise<T> {
    const { broker, ownerId, resolveConversionResources, logicalCpus, signal } = input;
    const brokerCapacityBytes = broker.getSnapshot().capacity.estimatedResidentBytes;
    // A long combine may outlive the memory sample used to start conversion.
    // Hold one `withScanCleanupEngineSession` across the entire conversion phase
    // so WASM render workers stay warm across streaming chunks instead of
    // respawning per chunk; `release()` exits the session with K1 exit proofs.
    const acquireConversionPhase = () => {
        const resources = resolveConversionResources(resolveScanCleanupLiveBulkHeadroomBytes(readSystemMemoryInfo()));
        return acquireBrokerPhase(
            broker,
            {
                ownerId,
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                resources: {
                    ...resources,
                    estimatedResidentBytes: Math.min(
                        brokerCapacityBytes,
                        Math.max(resources.estimatedResidentBytes, SCAN_CLEANUP_HOST_RASTER_MIN_CONVERSION_BYTES),
                    ),
                },
                perOwnerLimit: 1,
                signal,
            },
            (brokerRun, hold) => withScanCleanupEngineSession(brokerRun, hold),
        );
    };
    let activeConversionPhase: IHeldBrokerPhase | null = await acquireConversionPhase();
    const phaseBroker: IScanCleanupConversionPhaseBroker = {
        getCurrentBrokerRun: () => activeConversionPhase?.brokerRun,
        runWithCombineLease: async (outputPageCount, combineSignal, combineWork) => {
            const effectiveSignal = combineSignal === signal ? signal : AbortSignal.any([signal, combineSignal]);
            effectiveSignal.throwIfAborted();
            const previousPhase = activeConversionPhase;
            activeConversionPhase = null;
            if (previousPhase !== null) {
                try {
                    await releaseScanCleanupEngineLeaseWorkers(previousPhase.brokerRun);
                } finally {
                    await previousPhase.release();
                }
                // Ask the broker directly whether the settled phase lease is
                // still active (retained for any pending or unproven proof
                // recorded via `onTerminationProof` or `leaseTerminationProof`).
                // Enqueueing a same-owner combine lease while it is retained
                // would block behind `perOwnerLimit: 1`.
                if (broker.isActive(previousPhase.brokerRun.lease)) {
                    throw markUnprovenNativeTermination(
                        new Error('Scan cleanup conversion phase retained its broker lease after unproven native termination'),
                        'conversion phase lease retained after unproven native termination',
                    );
                }
            }
            effectiveSignal.throwIfAborted();
            const liveMemoryHeadroomBytes = resolveScanCleanupLiveBulkHeadroomBytes(readSystemMemoryInfo());
            const combinePhase = await acquireBrokerPhase(broker, {
                ownerId,
                kind: 'scan-cleanup',
                priority: 'user',
                memoryAdmissionTimeoutMs: JOB_BROKER_LOW_MEMORY_ADMISSION_TIMEOUT_MS,
                resources: resolveScanCleanupCombineLeaseResources(
                    broker.getSnapshot().capacity,
                    outputPageCount,
                    logicalCpus,
                    liveMemoryHeadroomBytes,
                ),
                perOwnerLimit: 1,
                signal: effectiveSignal,
            });
            let result: TResult;
            type TResult = Awaited<ReturnType<typeof combineWork>>;
            try {
                result = await combineWork(combinePhase.brokerRun);
            } finally {
                await combinePhase.release();
            }
            if (broker.isActive(combinePhase.brokerRun.lease)) {
                throw markUnprovenNativeTermination(
                    new Error('Scan cleanup combine phase retained its broker lease after unproven native termination'),
                    'combine phase lease retained after unproven native termination',
                );
            }
            effectiveSignal.throwIfAborted();
            activeConversionPhase = await acquireConversionPhase();
            return result;
        },
    };
    try {
        return await work(phaseBroker);
    } finally {
        const remainingPhase = activeConversionPhase;
        activeConversionPhase = null;
        if (remainingPhase !== null) {
            await remainingPhase.release();
        }
    }
}

interface IPortScope {
    getBrokerRun: () => IJobBrokerRunContext | undefined;
    onTerminationProof: TTerminationProofSink | undefined;
}

/** The phase lease a production port call runs under, with the job's and the caller's proof sinks chained. */
function scopeBrokerRun({ getBrokerRun, onTerminationProof }: IPortScope, innerProof: TTerminationProofSink | undefined) {
    return chainJobBrokerRunContext(chainJobBrokerRunContext(getBrokerRun(), onTerminationProof), innerProof);
}

/** The proof sink an injected port gets in place of the lease. */
function scopeProof({ getBrokerRun, onTerminationProof }: IPortScope, innerProof: TTerminationProofSink | undefined) {
    const mergedProof = mergeTerminationProofSinks(
        mergeTerminationProofSinks(getBrokerRun()?.onTerminationProof, onTerminationProof),
        innerProof,
    );
    return mergedProof === undefined ? {} : { onTerminationProof: mergedProof };
}

function createScopedRunCommand(base: TScanCleanupRunCommand, scope: IPortScope): TScanCleanupRunCommand {
    return (command, args, commandOptions) => {
        const { onTerminationProof: innerProof, ...restOptions } = commandOptions ?? {};
        const brokerRun = scopeBrokerRun(scope, innerProof);
        if (brokerRun !== undefined && base === runNativeToolCommand) {
            return runNativeToolCommand(command, args, { ...restOptions, brokerRun });
        }
        return base(command, args, { ...restOptions, ...scopeProof(scope, innerProof) });
    };
}

function createScopedRunPageOps(base: TScanCleanupRunPageOps, scope: IPortScope): TScanCleanupRunPageOps {
    return (wasmPath, request, commandOptions) => {
        const { onTerminationProof: innerProof, ...restOptions } = commandOptions ?? {};
        const brokerRun = scopeBrokerRun(scope, innerProof);
        if (brokerRun !== undefined && base === runDesktopPageOpsWasm) {
            return runDesktopPageOpsWasm(wasmPath, request, { ...restOptions, brokerRun });
        }
        return base(wasmPath, request, { ...restOptions, ...scopeProof(scope, innerProof) });
    };
}

function createScopedRunQpdf(base: TScanCleanupRunQpdf, scope: IPortScope): TScanCleanupRunQpdf {
    return (qpdfBinary, command, commandOptions) => {
        const { onTerminationProof: innerProof, ...restOptions } = commandOptions ?? {};
        const brokerRun = scopeBrokerRun(scope, innerProof);
        if (brokerRun !== undefined && base === runScanCleanupQpdf) {
            return runScanCleanupQpdf(qpdfBinary, command, { ...restOptions, brokerRun });
        }
        return base(qpdfBinary, command, { ...restOptions, ...scopeProof(scope, innerProof) });
    };
}

function withTrackedProof<TOptions extends { onTerminationProof?: TTerminationProofSink }>(
    options: TOptions | undefined,
    trackProof: TTerminationProofSink,
) {
    const innerProof = options?.onTerminationProof;
    return {
        ...options,
        onTerminationProof: (proof: Promise<boolean>) => {
            trackProof(proof);
            innerProof?.(proof);
        },
    };
}

function scopeDependenciesToLease(
    dependencies: IRunScanCleanupPipelineDependencies,
    brokerRun: IJobBrokerRunContext | undefined,
    phaseBroker: IScanCleanupConversionPhaseBroker | undefined,
    onTerminationProof: TTerminationProofSink | undefined,
    decryptScope: IPdfJobDecryptScope,
    onCombineBrokerRunChange?: (combineBrokerRun: IJobBrokerRunContext | undefined) => void,
    rasterPools?: {
        op47SessionPool?: IScanCleanupOp47SessionPool | undefined;
        sharedHostJobPool?: IScanCleanupSharedHostJobPool | undefined;
        disposeBeforeCombine?: () => Promise<void>;
    },
): IRunScanCleanupPipelineDependencies {
    const getBrokerRun = phaseBroker !== undefined ? () => phaseBroker.getCurrentBrokerRun() : () => brokerRun;
    const hasBrokerContext = phaseBroker !== undefined || brokerRun !== undefined;
    const wrapRunCommandWithProof =
        (base: TScanCleanupRunCommand, trackProof: TTerminationProofSink): TScanCleanupRunCommand =>
        (command, args, commandOptions) =>
            base(command, args, withTrackedProof(commandOptions, trackProof));
    const wrapRunPageOpsWithProof =
        (base: TScanCleanupRunPageOps, trackProof: TTerminationProofSink): TScanCleanupRunPageOps =>
        (wasmPath, request, commandOptions) =>
            base(wasmPath, request, withTrackedProof(commandOptions, trackProof));
    const scope: IPortScope = { getBrokerRun, onTerminationProof };
    const scoped = hasBrokerContext || onTerminationProof !== undefined;
    const runCommand = scoped ? createScopedRunCommand(dependencies.runCommand, scope) : dependencies.runCommand;
    const runPageOps = scoped ? createScopedRunPageOps(dependencies.runPageOps, scope) : dependencies.runPageOps;
    const runQpdf = scoped ? createScopedRunQpdf(dependencies.runQpdf, scope) : dependencies.runQpdf;
    const usesDefaultHostRenderers =
        (hasBrokerContext || onTerminationProof !== undefined) &&
        (dependencies.renderPage === defaultHostRenderers.renderPage ||
            dependencies.renderPagePpm === defaultHostRenderers.renderPagePpm ||
            dependencies.renderScanPage === defaultHostRenderers.renderScanPage);
    const scopedRenderers = usesDefaultHostRenderers
        ? createScanCleanupHostRenderers({
              getBrokerRun,
              ...(onTerminationProof === undefined ? {} : { onTerminationProof }),
              ...(rasterPools?.op47SessionPool === undefined ? {} : { op47SessionPool: rasterPools.op47SessionPool }),
              ...(rasterPools?.sharedHostJobPool === undefined ? {} : { openRasterJob: rasterPools.sharedHostJobPool.openRasterJob }),
          })
        : null;
    const runWithCombineLease: IRunScanCleanupPipelineDependencies['runWithCombineLease'] =
        dependencies.runWithCombineLease ??
        (phaseBroker === undefined
            ? undefined
            : async (outputPageCount, combineSignal, work) => {
                  await rasterPools?.disposeBeforeCombine?.();
                  return phaseBroker.runWithCombineLease(outputPageCount, combineSignal, async (combineBrokerRun) => {
                      onCombineBrokerRunChange?.(combineBrokerRun);
                      try {
                          return await work(
                              createScopedRunCommand(dependencies.runCommand, { getBrokerRun: () => combineBrokerRun, onTerminationProof }),
                          );
                      } finally {
                          onCombineBrokerRunChange?.(undefined);
                      }
                  });
              });
    return {
        ...dependencies,
        runCommand,
        runPageOps,
        runQpdf,
        ...(runWithCombineLease === undefined ? {} : { runWithCombineLease }),
        getPageCount:
            (hasBrokerContext || onTerminationProof !== undefined) && dependencies.getPageCount === getPdfPageCount
                ? (pdfPath, pageCountOptions) => {
                      const proofSink = mergeTerminationProofSinks(getBrokerRun()?.onTerminationProof, onTerminationProof);
                      return getPdfPageCount(pdfPath, {
                          ...pageCountOptions,
                          ...(proofSink === undefined ? {} : { onTerminationProof: proofSink }),
                      });
                  }
                : dependencies.getPageCount,
        detectSourceDpi:
            dependencies.detectSourceDpi === defaultDetectSourceDpi || dependencies.detectSourceDpi === detectSourceDpiDetails
                ? (pdfPath, log, signal, pages, onProgress, _runPageOps, detectOptions) =>
                      detectSourceDpiDetails(pdfPath, log, signal, pages, onProgress, runPageOps, undefined, {
                          ...detectOptions,
                          ...(pdfPath === decryptScope.sourcePath ? { decryptScope } : {}),
                      })
                : dependencies.detectSourceDpi,
        ...(dependencies.extractMrcLayersBatch === extractPdfMrcLayersBatch
            ? {
                  extractMrcLayersBatch: async (input) => {
                      if (input.pdfPath !== decryptScope.sourcePath) {
                          return extractPdfMrcLayersBatch(input);
                      }
                      const outcome = await decryptScope.run(
                          (effectivePdfPath, trackProof) =>
                              extractPdfMrcLayersBatch({
                                  ...input,
                                  pdfPath: effectivePdfPath,
                                  runPageOps: wrapRunPageOpsWithProof(input.runPageOps, trackProof),
                                  runCommand: wrapRunCommandWithProof(input.runCommand, trackProof),
                              }),
                          {
                              ...(input.signal === undefined ? {} : { signal: input.signal }),
                              ...(getBrokerRun() === undefined ? {} : { brokerRun: getBrokerRun() }),
                          },
                      );
                      return outcome.ok ? outcome.value : new Map();
                  },
              }
            : {}),
        ...(dependencies.extractMrcLayers === extractPdfMrcLayers
            ? {
                  extractMrcLayers: async (input) => {
                      if (input.pdfPath !== decryptScope.sourcePath) {
                          return extractPdfMrcLayers(input);
                      }
                      const outcome = await decryptScope.run(
                          (effectivePdfPath, trackProof) =>
                              extractPdfMrcLayers({
                                  ...input,
                                  pdfPath: effectivePdfPath,
                                  runPageOps: wrapRunPageOpsWithProof(input.runPageOps, trackProof),
                              }),
                          {
                              ...(input.signal === undefined ? {} : { signal: input.signal }),
                              ...(getBrokerRun() === undefined ? {} : { brokerRun: getBrokerRun() }),
                          },
                      );
                      return outcome.ok ? outcome.value : null;
                  },
              }
            : {}),
        renderPage:
            dependencies.renderPage === defaultHostRenderers.renderPage && scopedRenderers
                ? scopedRenderers.renderPage
                : dependencies.renderPage,
        renderPagePpm:
            dependencies.renderPagePpm === defaultHostRenderers.renderPagePpm && scopedRenderers
                ? scopedRenderers.renderPagePpm
                : dependencies.renderPagePpm,
        ...(dependencies.renderScanPage === defaultHostRenderers.renderScanPage && scopedRenderers
            ? { renderScanPage: scopedRenderers.renderScanPage }
            : dependencies.renderScanPage === undefined
              ? {}
              : { renderScanPage: dependencies.renderScanPage }),
        ...(dependencies.probeScanPageGeometry === defaultHostRenderers.probePageGeometry && scopedRenderers
            ? { probeScanPageGeometry: scopedRenderers.probePageGeometry }
            : dependencies.probeScanPageGeometry === undefined
              ? {}
              : { probeScanPageGeometry: dependencies.probeScanPageGeometry }),
        ...(dependencies.resolveExpectedRasterBackend === defaultHostRenderers.resolveExpectedRasterBackend && scopedRenderers
            ? { resolveExpectedRasterBackend: scopedRenderers.resolveExpectedRasterBackend }
            : dependencies.resolveExpectedRasterBackend === undefined
              ? {}
              : { resolveExpectedRasterBackend: dependencies.resolveExpectedRasterBackend }),
        runSidecar:
            (hasBrokerContext || onTerminationProof !== undefined) && dependencies.runSidecar === runScanCleanupEngineManifest
                ? (binary, manifestPath, sidecarSignal, log, onProgress, sidecarOptions) => {
                      const { onTerminationProof: innerProof, ...restSidecarOptions } = sidecarOptions ?? {};
                      const currentBrokerRun = getBrokerRun();
                      const outerProofSink = mergeTerminationProofSinks(currentBrokerRun?.onTerminationProof, onTerminationProof);
                      const baseBrokerRun = chainJobBrokerRunContext(currentBrokerRun, onTerminationProof);
                      const scopedBrokerRun = chainJobBrokerRunContext(baseBrokerRun, innerProof);
                      const mergedProof =
                          scopedBrokerRun === undefined ? mergeTerminationProofSinks(outerProofSink, innerProof) : undefined;
                      return runScanCleanupEngineManifest(binary, manifestPath, sidecarSignal, log, onProgress, {
                          ...restSidecarOptions,
                          ...(scopedBrokerRun !== undefined
                              ? { brokerRun: scopedBrokerRun }
                              : mergedProof === undefined
                                ? {}
                                : { onTerminationProof: mergedProof }),
                      });
                  }
                : dependencies.runSidecar,
    };
}

function createHostWasmCombineCompactManifest(
    getBrokerRun: () => IJobBrokerRunContext | undefined,
    onTerminationProof: TTerminationProofSink | undefined,
): NonNullable<IRunScanCleanupPipelineDependencies['combineCompactManifest']> {
    return async (input) => {
        input.signal.throwIfAborted();
        const currentBrokerRun = getBrokerRun();
        const executeCombine = (activeBrokerRun: IJobBrokerRunContext, proofSink: TTerminationProofSink | undefined) =>
            runWithAdmittedExecutionTimeout(
                {
                    timeoutMs: input.timeoutMs,
                    label: 'evb-pdf-image-combine-host(scan-cleanup)',
                    signal: input.signal,
                },
                async (executionSignal) => {
                    const maxWorkers = input.outputPageCount <= 4 ? 1 : resolvePdfImageCombineThreads(activeBrokerRun.lease.resources);
                    await runPdfImageCombineHostInWorker({
                        wasmPath: input.wasmPath,
                        compactManifestPath: input.manifestPath,
                        outputPath: input.outputPath,
                        maxPages: input.outputPageCount,
                        maxOutputBytes: input.maxOutputBytes,
                        allowLargeOutput: true,
                        maxWorkers,
                        onProgress: (progress) => input.onProgress(progress.processed, progress.total),
                        signal: executionSignal,
                        ...(proofSink === undefined ? {} : { onTerminationProof: proofSink }),
                    });
                },
            );
        if (currentBrokerRun !== undefined && currentBrokerRun.broker.isActive(currentBrokerRun.lease)) {
            await executeCombine(currentBrokerRun, mergeTerminationProofSinks(currentBrokerRun.onTerminationProof, onTerminationProof));
        } else {
            await mainJobBroker.run(
                {
                    ownerId: `scan-cleanup-combine:${input.outputPath}`,
                    kind: 'scan-cleanup-combine',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: resolvePdfImageCombineResidentBytes(mainJobBroker.getSnapshot().capacity),
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                    signal: input.signal,
                },
                (leafBrokerRun) =>
                    executeCombine(leafBrokerRun, mergeTerminationProofSinks(leafBrokerRun.onTerminationProof, onTerminationProof)),
            );
        }
    };
}

function createHostWasmCombineImagesToPdf(
    getBrokerRun: () => IJobBrokerRunContext | undefined,
    onTerminationProof: TTerminationProofSink | undefined,
    wasmPath: string,
): NonNullable<IRunScanCleanupPipelineDependencies['combineImagesToPdf']> {
    return async (input) => {
        input.signal?.throwIfAborted();
        const currentBrokerRun = getBrokerRun();
        const timeoutMs =
            typeof input.timeoutMs === 'number' && Number.isFinite(input.timeoutMs) && input.timeoutMs > 0
                ? Math.trunc(input.timeoutMs)
                : DEFAULT_SCAN_CLEANUP_MRC_WRAP_TIMEOUT_MS;
        const executeWrap = (proofSink: TTerminationProofSink | undefined) =>
            runWithAdmittedExecutionTimeout(
                {
                    timeoutMs,
                    label: input.commandLabel,
                    signal: input.signal,
                },
                async (executionSignal) => {
                    await runPdfImageCombineHostInWorker({
                        wasmPath,
                        inputPaths: input.inputPaths,
                        outputPath: input.outputPath,
                        defaultDpi: input.dpi,
                        allowLargeOutput: true,
                        maxWorkers: 1,
                        signal: executionSignal,
                        ...(proofSink === undefined ? {} : { onTerminationProof: proofSink }),
                    });
                },
            );
        if (currentBrokerRun !== undefined && currentBrokerRun.broker.isActive(currentBrokerRun.lease)) {
            await executeWrap(mergeTerminationProofSinks(currentBrokerRun.onTerminationProof, onTerminationProof));
        } else {
            await mainJobBroker.run(
                {
                    ownerId: `scan-cleanup-mrc-wrap:${input.outputPath}`,
                    kind: 'scan-cleanup-mrc-wrap',
                    priority: 'user',
                    memoryAdmissionTimeoutMs: null,
                    resources: {
                        cpuTokens: 1,
                        estimatedResidentBytes: resolvePdfImageCombineResidentBytes(mainJobBroker.getSnapshot().capacity),
                        nativeProcesses: 1,
                        ioWeight: 1,
                    },
                    ...(input.signal === undefined ? {} : { signal: input.signal }),
                },
                (leafBrokerRun) => executeWrap(mergeTerminationProofSinks(leafBrokerRun.onTerminationProof, onTerminationProof)),
            );
        }
    };
}

function createHostWasmAwareHashNativeBinary(hostWasmPath: string): (filePath: string) => Promise<string> {
    return async (filePath) => {
        if (filePath === hostWasmPath) {
            const identity = getPdfImageCombineHostWasmIdentity({ overridePath: filePath });
            if (identity !== null) {
                return identity;
            }
        }
        return sha256ScanCleanupFile(filePath);
    };
}

export async function runScanCleanupPipeline(
    request: IRunScanCleanupPipelineRequest,
    paths: IScanCleanupWorkerPaths,
    signal: AbortSignal,
    onProgress: (progress: TScanCleanupProgress) => void,
    policy: IScanCleanupRuntimePolicy,
    log: TWorkerLog = () => undefined,
    dependencies: IRunScanCleanupPipelineDependencies = defaultDependencies,
    options?: {
        onCheckpointReadyForCleanup?: (entryDir: string) => void;
        brokerRun?: IJobBrokerRunContext;
        phaseBroker?: IScanCleanupConversionPhaseBroker;
        onTerminationProof?: TTerminationProofSink;
    },
): Promise<TScanCleanupSummary> {
    attachScanCleanupPageOverrideDefaults(request.options.pageOverrides, request.options.pageOverrideDefaults, request.options.marginsMm);
    let activeCombineBrokerRun: IJobBrokerRunContext | undefined;
    const getBrokerRun = () =>
        activeCombineBrokerRun ?? (options?.phaseBroker !== undefined ? options.phaseBroker.getCurrentBrokerRun() : options?.brokerRun);
    const isHostWasmCombine = paths.pdfImageCombineBinary.toLowerCase().endsWith('.wasm');
    const decryptScope = createPdfJobDecryptScope({
        sourcePath: request.sourcePdfPath,
        ...(request.sourceWitness === undefined ? {} : { sourceWitness: request.sourceWitness }),
        scratchRoot: paths.scratchDir ?? paths.tempDir,
        ownerId: `scan-cleanup-conversion:${request.outputPdfPath}`,
        getBrokerRun,
        ...(paths.pdfPageOpsBinary === undefined ? {} : { pageOpsBinaryPath: paths.pdfPageOpsBinary }),
        log,
    });
    const usesDefaultHostRenderersForPooling =
        (options?.phaseBroker !== undefined || options?.brokerRun !== undefined || options?.onTerminationProof !== undefined) &&
        (dependencies.renderPage === defaultHostRenderers.renderPage ||
            dependencies.renderPagePpm === defaultHostRenderers.renderPagePpm ||
            dependencies.renderScanPage === defaultHostRenderers.renderScanPage);
    const op47SessionPool = usesDefaultHostRenderersForPooling ? createScanCleanupOp47SessionPool() : undefined;
    const serializeStages = (policy as IScanCleanupRuntimePolicy & { serializeStages?: boolean }).serializeStages === true;
    const sharedHostJobPool =
        usesDefaultHostRenderersForPooling && !serializeStages ? createScanCleanupSharedHostJobPool({ signal }) : undefined;
    const disposeRasterPools = async (reason: string) => {
        await op47SessionPool?.dispose({
            brokerRun: getBrokerRun(),
            onTerminationProof: options?.onTerminationProof,
        });
        await sharedHostJobPool?.dispose(reason);
    };
    const scopedDependencies = scopeDependenciesToLease(
        dependencies,
        options?.brokerRun,
        options?.phaseBroker,
        options?.onTerminationProof,
        decryptScope,
        (combineBrokerRun) => {
            activeCombineBrokerRun = combineBrokerRun;
        },
        usesDefaultHostRenderersForPooling
            ? {
                  op47SessionPool,
                  sharedHostJobPool,
                  disposeBeforeCombine: () => disposeRasterPools('Scan cleanup conversion entering combine phase'),
              }
            : undefined,
    );
    const usesHostRaster = scopedDependencies.renderScanPage !== undefined;
    const resolvedSingleWasmPath = resolveScanCleanupSingleWasmPath();
    const resolvedThreadsWasmPath =
        paths.scanCleanupThreadsBinary !== undefined
            ? paths.scanCleanupThreadsBinary
            : resolvedSingleWasmPath !== null && paths.scanCleanupBinary === resolvedSingleWasmPath
              ? (resolveScanCleanupThreadsWasmPath() ?? undefined)
              : undefined;
    const effectivePaths: IScanCleanupWorkerPaths = {
        ...paths,
        allowSameVolumeOutputHandoff: paths.allowSameVolumeOutputHandoff ?? true,
        ...(resolvedThreadsWasmPath === undefined ? {} : { scanCleanupThreadsBinary: resolvedThreadsWasmPath }),
        ...(usesHostRaster
            ? {
                  rasterBackend: 'host' as const,
                  pdftoppmBinary: SCAN_CLEANUP_HOST_RASTER_SENTINEL,
              }
            : {}),
    };
    const resolvedDependencies: IRunScanCleanupPipelineDependencies = {
        ...scopedDependencies,
        ...(usesHostRaster && scopedDependencies.resolveRasterProducerIdentity === undefined
            ? {
                  resolveRasterProducerIdentity: () =>
                      resolveScanCleanupHostRasterProducerIdentity({
                          ...(effectivePaths.pdfPageOpsBinary === undefined ? {} : { pageOpsWasmPath: effectivePaths.pdfPageOpsBinary }),
                      }),
              }
            : {}),
        ...(isHostWasmCombine && scopedDependencies.combineCompactManifest === undefined
            ? { combineCompactManifest: createHostWasmCombineCompactManifest(getBrokerRun, options?.onTerminationProof) }
            : {}),
        ...(isHostWasmCombine && scopedDependencies.combineImagesToPdf === undefined
            ? {
                  combineImagesToPdf: createHostWasmCombineImagesToPdf(
                      getBrokerRun,
                      options?.onTerminationProof,
                      paths.pdfImageCombineBinary,
                  ),
              }
            : {}),
        ...(isHostWasmCombine && scopedDependencies.hashNativeBinary === undefined
            ? { hashNativeBinary: createHostWasmAwareHashNativeBinary(paths.pdfImageCombineBinary) }
            : {}),
        ...(scopedDependencies.evidenceDirectory === undefined
            ? {
                  evidenceDirectory: join(dirname(request.outputPdfPath), SCAN_CLEANUP_RUN_REPORT_DIRECTORY),
                  evidenceFileFilter: isScanCleanupRunReportFile,
              }
            : {}),
        ...(options?.onCheckpointReadyForCleanup === undefined ? {} : { onCheckpointReadyForCleanup: options.onCheckpointReadyForCleanup }),
    };
    // Without the developer evidence directory, the run's compact report stays
    // beside its generated PDF and shares that output's lifetime, so a support
    // question about a finished run can still be answered from disk.
    let conversionResult: TScanCleanupSummary | undefined;
    let conversionError: unknown;
    let hasConversionError = false;
    let disposeError: unknown;
    let hasDisposeError = false;
    try {
        conversionResult = await runWithOwnedDecryptScope(
            decryptScope,
            () => runScanCleanupConversion(request, effectivePaths, signal, onProgress, policy, log, resolvedDependencies),
            'Scan cleanup decrypt derived view disposal reported unproven termination',
        );
    } catch (error) {
        conversionError = error;
        hasConversionError = true;
    } finally {
        try {
            await disposeRasterPools('Scan cleanup conversion finished');
        } catch (error) {
            disposeError = error;
            hasDisposeError = true;
        }
    }
    if (hasConversionError) {
        if (hasDisposeError && getUnprovenNativeTerminationDetail(disposeError) !== undefined) {
            if (getUnprovenNativeTerminationDetail(conversionError) === undefined) {
                throw disposeError;
            }
        }
        throw conversionError;
    }
    if (hasDisposeError) {
        throw disposeError;
    }
    return conversionResult!;
}

export type {
    IRunScanCleanupPipelineDependencies,
    IRunScanCleanupPipelineRequest,
    IScanCleanupWorkerPaths,
} from '@evb/scan-cleanup/core/types';
