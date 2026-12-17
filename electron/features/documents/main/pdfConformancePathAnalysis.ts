import { join } from 'node:path';
import * as v from 'valibot';
import { createPdfConformanceProfile } from '@pdf-core/pdfConformanceHelpers';
import type { IPdfConformanceProfile } from '@contracts/pdfConformance';
import type { IPdfConformanceFactsWire } from '@contracts/pdfPageOpsWire.generated';
import { hasNativeErrorCode } from '@contracts/nativeErrors';
import { runDesktopEngine } from '@electron/engine';
import { getAppTempDir } from '@electron/utils/appTempDir';
import { usingManagedScratchScope } from '@electron/utils/managedScratchTemp';
import { abortErrorFromSignal, isAbortError } from '@electron/utils/abort';
import { getErrorMessage } from '@electron/utils/error';
import { getUnprovenNativeTerminationDetail } from '@electron/utils/nativeTerminationProof';
import type { IJobBrokerRunContext, TTerminationProofSink } from '@electron/resources/jobBroker';
import {
    PdfConformanceCapabilityError,
    type TPdfConformanceCapabilityErrorCode,
} from '@electron/features/documents/main/pdfConformanceCapabilityError';

const CONFORMANCE_FLAG_STRICT = 1 << 0;

const PDF_CONFORMANCE_FACTS_SCHEMA = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    hasAcroFormFields: v.nullable(v.boolean()),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']),
}) satisfies v.GenericSchema<unknown, IPdfConformanceFactsWire>;

export interface IPdfConformancePathAnalysisOptions {
    signal?: AbortSignal;
    cancelGroup?: string;
    timeoutMs?: number;
    markerEvidence?: 'full' | 'structural-only';
    strict?: boolean;
    brokerRun?: IJobBrokerRunContext;
    onTerminationProof?: TTerminationProofSink;
}

function throwIfAborted(signal?: AbortSignal) {
    if (signal?.aborted) {
        throw abortErrorFromSignal(signal);
    }
}

function capabilityError(code: TPdfConformanceCapabilityErrorCode, message: string, cause?: unknown): PdfConformanceCapabilityError {
    if (getUnprovenNativeTerminationDetail(cause) !== undefined) {
        throw cause;
    }
    return new PdfConformanceCapabilityError(code, message, {
        ...(cause === undefined ? {} : { cause }),
        operation: 'pdf-conformance-path-analysis',
    });
}

async function readPdfConformanceFactsFromPath(
    filePath: string,
    options: IPdfConformancePathAnalysisOptions = {},
): Promise<IPdfConformanceFactsWire> {
    throwIfAborted(options.signal);
    const runConformanceCommand = async (targetPath: string) => {
        const { report } = await runDesktopEngine(
            {
                kind: 'pdf-operation',
                options: {
                    operation: 'conformance',
                    afterPage: options.strict ? CONFORMANCE_FLAG_STRICT : 0,
                },
            },
            [targetPath],
            { signal: options.signal },
        );
        return v.parse(PDF_CONFORMANCE_FACTS_SCHEMA, report.data);
    };

    let facts: IPdfConformanceFactsWire;
    try {
        try {
            facts = await runConformanceCommand(filePath);
        } catch (error) {
            if (options.strict || isAbortError(error) || !(hasNativeErrorCode(error) && error.code === 'corrupt-xref')) {
                throw error;
            }
            // Recover the xref without dropping unreachable metadata.
            facts = await usingManagedScratchScope('pdf-page-ops-', getAppTempDir(), async (scratchDir) => {
                const repairedPath = join(scratchDir, 'repaired.pdf');
                await runDesktopEngine({ kind: 'pdf-structure', options: { kind: 'conformance-repair' } }, [filePath], {
                    outputPath: repairedPath,
                    signal: options.signal,
                });
                return runConformanceCommand(repairedPath);
            });
        }
    } catch (error) {
        if (isAbortError(error)) {
            throw error;
        }
        const message = getErrorMessage(error);
        const code =
            (hasNativeErrorCode(error) && error.code === 'too-large') ||
            /stdout exceeded|truncated|timed out|too.large|resource.limit/iu.test(message)
                ? 'structural-output-too-large'
                : 'native-failure';
        throw capabilityError(code, `Native PDF conformance structure was unavailable for "${filePath}": ${message}`, error);
    }
    throwIfAborted(options.signal);
    return facts;
}

export async function analyzePdfConformancePath(
    filePath: string,
    options: IPdfConformancePathAnalysisOptions = {},
): Promise<IPdfConformanceProfile> {
    return createPdfConformanceProfile(await readPdfConformanceFactsFromPath(filePath, options));
}
