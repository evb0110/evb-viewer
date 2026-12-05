import {join} from 'node:path';
import {createPdfConformanceProfile} from '@pdf-core/pdfConformanceHelpers';
import type {IPdfConformanceProfile} from '@contracts/pdfConformance';
import type {IPdfConformanceFactsWire} from '@contracts/pdfPageOpsWire.generated';
import {hasNativeErrorCode} from '@contracts/nativeErrors';
import {resolveNativePageOpsPath} from '@electron/features/page-ops/public/nativePageOpsPath';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';
import {runNativeToolCommand} from '@electron/native-tools/runNativeToolCommand';
import {getAppTempDir} from '@electron/utils/appTempDir';
import {usingManagedScratchScope} from '@electron/utils/managedScratchTemp';
import {QPDF_SUCCESS_EXIT_CODES} from '@pdf-core/qpdfCommands';
import {abortErrorFromSignal, isAbortError} from '@electron/utils/abort';
import {getErrorMessage} from '@electron/utils/error';
import {getUnprovenNativeTerminationDetail} from '@electron/utils/nativeTerminationProof';
import type {IJobBrokerRunContext, TTerminationProofSink} from '@electron/resources/jobBroker';
import {
    PdfConformanceCapabilityError,
    type TPdfConformanceCapabilityErrorCode,
} from '@electron/features/documents/main/pdfConformanceCapabilityError';
import * as v from 'valibot';

const PDF_CONFORMANCE_STRUCTURAL_DIAGNOSTIC_MAX_BYTES = 1 * 1024 * 1024;
const PDF_CONFORMANCE_STRUCTURAL_TIMEOUT_MS = 10 * 60 * 1000;

const PDF_CONFORMANCE_NATIVE_COMMAND_LABEL = 'evb-pdf-page-ops(pdf-conformance)';
const PDF_CONFORMANCE_FACTS_MAX_BYTES = 64 * 1024;

const pdfConformanceFactsSchema = v.object({
    isSigned: v.boolean(),
    isEncrypted: v.boolean(),
    isTagged: v.boolean(),
    hasAcroForm: v.boolean(),
    hasXfa: v.boolean(),
    needsRendering: v.nullable(v.boolean()),
    pdfaLevel: v.nullable(v.string()),
    pdfaMetadataReason: v.picklist(['present', 'absent', 'no-claim', 'too-large', 'malformed']),
});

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
        ...(cause === undefined ? {} : {cause}),
        operation: 'pdf-conformance-path-analysis',
    });
}

async function readPdfConformanceFactsFromPath(
    filePath: string,
    options: IPdfConformancePathAnalysisOptions = {},
): Promise<IPdfConformanceFactsWire> {
    // Runs authoritative structural indexing and catalog `/Metadata` XMP parsing
    // inside evb-pdf-page-ops so only the compact facts record crosses into JS.
    throwIfAborted(options.signal);
    const nativePath = resolveNativePageOpsPath();
    if (!nativePath) {
        throw capabilityError('native-unavailable', 'The native PDF conformance structural reader is unavailable');
    }
    const runConformanceCommand = (targetPath: string) =>
        runNativeToolCommand(nativePath, ['pdf-conformance', '--input', targetPath, ...(options.strict ? ['--strict'] : [])], {
            timeoutMs: options.timeoutMs ?? PDF_CONFORMANCE_STRUCTURAL_TIMEOUT_MS,
            maxStdoutBytes: PDF_CONFORMANCE_FACTS_MAX_BYTES,
            maxStderrBytes: PDF_CONFORMANCE_STRUCTURAL_DIAGNOSTIC_MAX_BYTES,
            rejectOnStdoutTruncation: true,
            allowedExitCodes: [0],
            commandLabel: PDF_CONFORMANCE_NATIVE_COMMAND_LABEL,
            ...(options.signal ? {signal: options.signal} : {}),
            ...(options.cancelGroup ? {cancelGroup: options.cancelGroup} : {}),
            ...(options.brokerRun ? {brokerRun: options.brokerRun} : {}),
            ...(options.onTerminationProof ? {onTerminationProof: options.onTerminationProof} : {}),
        });

    let stdout: string;
    try {
        try {
            ({stdout} = await runConformanceCommand(filePath));
        } catch (error) {
            if (options.strict || isAbortError(error) || !(hasNativeErrorCode(error) && error.code === 'corrupt-xref')) {
                throw error;
            }
            // Damaged cross-reference tables that the structural indexer refuses can still be
            // recovered by qpdf without decrypting or decompressing streams; structural facts
            // on the repaired file are authoritative.
            ({stdout} = await usingManagedScratchScope('pdf-page-ops-', getAppTempDir(), async (scratchDir) => {
                const repairedPath = join(scratchDir, 'repaired.pdf');
                await runDesktopQpdfWasm(
                    ['--warning-exit-0', '--preserve-unreferenced', '--stream-data=preserve', filePath, repairedPath],
                    {
                        timeoutMs: options.timeoutMs ?? PDF_CONFORMANCE_STRUCTURAL_TIMEOUT_MS,
                        maxStdoutBytes: PDF_CONFORMANCE_FACTS_MAX_BYTES,
                        maxStderrBytes: PDF_CONFORMANCE_STRUCTURAL_DIAGNOSTIC_MAX_BYTES,
                        allowedExitCodes: QPDF_SUCCESS_EXIT_CODES,
                        commandLabel: 'qpdf(conformance-repair)',
                        ...(options.signal ? {signal: options.signal} : {}),
                        ...(options.cancelGroup ? {cancelGroup: options.cancelGroup} : {}),
                        ...(options.brokerRun ? {brokerRun: options.brokerRun} : {}),
                        ...(options.onTerminationProof ? {onTerminationProof: options.onTerminationProof} : {}),
                    },
                );
                return runConformanceCommand(repairedPath);
            }));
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
    let parsed: unknown;
    try {
        parsed = JSON.parse(stdout);
    } catch (error) {
        throw capabilityError('native-failure', `Native PDF conformance facts are not valid JSON: ${getErrorMessage(error)}`, error);
    }
    const facts = v.safeParse(pdfConformanceFactsSchema, parsed, {abortEarly: true});
    if (!facts.success) {
        throw capabilityError('native-failure', 'Native PDF conformance output has an invalid structural facts payload');
    }
    return facts.output;
}

export async function analyzePdfConformancePath(
    filePath: string,
    options: IPdfConformancePathAnalysisOptions = {},
): Promise<IPdfConformanceProfile> {
    return createPdfConformanceProfile(await readPdfConformanceFactsFromPath(filePath, options));
}

export async function validatePdfStructureFromPath(filePath: string, options: IPdfConformancePathAnalysisOptions = {}) {
    await readPdfConformanceFactsFromPath(filePath, options);
}
