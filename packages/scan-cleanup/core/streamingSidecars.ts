import { createReadStream } from 'fs';
import { copyFile, open } from 'fs/promises';
import { join } from 'path';
import { SCAN_CLEANUP_STREAMING_BATCH_PAGES } from '@contracts/scan-cleanup/inputLimits';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { isRecord } from '@contracts/runtimeGuards';
import { SCAN_CLEANUP_ASSEMBLY_STEP_TIMEOUT_MS } from '@evb/scan-cleanup/core/assembleCompactScanCleanupPages';
import type { IScanCleanupTextLayerInstruction } from '@evb/scan-cleanup/core/compactManifest';
import { ScanCleanupStreamingEvidenceError } from '@evb/scan-cleanup/core/errors';
import { inspectScanCleanupSourceTextOmission, type IScanCleanupTextLayerPlan } from '@evb/scan-cleanup/core/sourceTextLayer';
import type {
    IScanCleanupRepresentationReport,
    IScanCleanupOutputMapping,
    TScanCleanupLog,
    TScanCleanupRunPageOps,
    TScanCleanupRunQpdf,
} from '@evb/scan-cleanup/core/types';
import type { TScanCleanupSummary } from '@contracts/scan-cleanup/electronApiScanCleanup';

type TJsonlFileHandle = Awaited<ReturnType<typeof open>>;

// Native manifests admit a larger transport window, but the production
// coordinator keeps its page plans, raster facts, and qpdf arguments to one
// smaller resident batch. The larger native limit is not a document limit.
const QPDF_MERGE_INPUT_WINDOW = SCAN_CLEANUP_STREAMING_BATCH_PAGES;
const STREAMING_JSONL_MAX_LINE_BYTES = 4 * 1024 * 1024;

/** An empty child has no PDF but still owes its parent a complete report. */
export function emptyScanCleanupBatchReport(
    sourceBytes: number,
    outputMappings: IScanCleanupOutputMapping[],
): IScanCleanupRepresentationReport {
    return {
        schemaVersion: 1,
        sourceBytes,
        outputBytes: 0,
        outputToSourceByteRatio: 0,
        compactSourceBudget: null,
        outputMappings,
        pages: [],
    };
}

export async function appendJsonLine(handle: TJsonlFileHandle, value: unknown) {
    const line = `${JSON.stringify(value)}\n`;
    if (Buffer.byteLength(line, 'utf8') > STREAMING_JSONL_MAX_LINE_BYTES) {
        throw new Error(`Scan cleanup JSONL record exceeds ${String(STREAMING_JSONL_MAX_LINE_BYTES)} bytes`);
    }
    await handle.write(line);
}

export async function* readJsonLines(path: string, signal?: AbortSignal): AsyncGenerator<unknown> {
    const stream = createReadStream(path, { highWaterMark: 512 * 1024 });
    let pending = Buffer.alloc(0);
    try {
        for await (const chunk of stream) {
            signal?.throwIfAborted();
            pending = pending.length === 0 ? Buffer.from(chunk as Uint8Array) : Buffer.concat([pending, Buffer.from(chunk as Uint8Array)]);
            if (pending.length > STREAMING_JSONL_MAX_LINE_BYTES) {
                throw new Error(`Scan cleanup JSONL record exceeds ${String(STREAMING_JSONL_MAX_LINE_BYTES)} bytes`);
            }
            let newline = pending.indexOf(0x0a);
            while (newline >= 0) {
                signal?.throwIfAborted();
                const line = pending.subarray(0, newline).toString('utf8').trim();
                pending = pending.subarray(newline + 1);
                if (line.length > 0) {
                    const parsed: unknown = JSON.parse(line);
                    yield parsed;
                }
                newline = pending.indexOf(0x0a);
            }
        }
        signal?.throwIfAborted();
        if (pending.length > 0) {
            const line = pending.toString('utf8').trim();
            if (line.length > 0) {
                const parsed: unknown = JSON.parse(line);
                yield parsed;
            }
        }
    } finally {
        stream.destroy();
    }
}

async function mergeScanCleanupPdfPathSidecarUnchecked({
    inputPath,
    inputCount,
    scratch,
    stagedPdfPath,
    qpdfBinary,
    signal,
    log,
    runQpdf,
}: {
    inputPath: string;
    inputCount: number;
    scratch: string;
    stagedPdfPath: string;
    qpdfBinary: string;
    signal: AbortSignal;
    log: TScanCleanupLog;
    runQpdf: TScanCleanupRunQpdf;
}) {
    let currentPath = inputPath;
    let currentCount = inputCount;
    let level = 0;
    while (currentCount > 1) {
        signal.throwIfAborted();
        const nextPath = join(scratch, `scan-cleanup-merge-${String(level)}.jsonl`);
        const nextHandle = await open(nextPath, 'w');
        let nextCount = 0;
        let groupIndex = 0;
        let group: string[] = [];
        let seenCount = 0;
        const flushGroup = async () => {
            if (group.length === 0) {
                return;
            }
            signal.throwIfAborted();
            const mergedPath = join(scratch, `scan-cleanup-merge-${String(level)}-${String(groupIndex)}.pdf`);
            await runQpdf(
                qpdfBinary,
                { command: 'assemble-pages', pages: group.map((inputPath) => ({ source: 'file', inputPath })), outputPath: mergedPath },
                {
                    signal,
                    commandLabel: 'qpdf(scan-cleanup:merge-bounded-batches)',
                    timeoutMs: SCAN_CLEANUP_ASSEMBLY_STEP_TIMEOUT_MS,
                    log,
                },
            );
            await appendJsonLine(nextHandle, { path: mergedPath });
            nextCount += 1;
            groupIndex += 1;
            group = [];
        };
        try {
            for await (const record of readJsonLines(currentPath, signal)) {
                if (!isRecord(record) || typeof record.path !== 'string' || record.path.length === 0) {
                    throw new Error('Scan cleanup batch output sidecar contains an invalid path');
                }
                seenCount += 1;
                group.push(record.path);
                if (group.length >= QPDF_MERGE_INPUT_WINDOW) {
                    await flushGroup();
                }
            }
            await flushGroup();
        } finally {
            await nextHandle.close();
        }
        if (seenCount !== currentCount) {
            throw new Error(`Scan cleanup batch output sidecar declared ${String(currentCount)} paths but contained ${String(seenCount)}`);
        }
        if (nextCount === 0) {
            throw new Error('Scan cleanup batch output sidecar contained no PDF paths');
        }
        currentPath = nextPath;
        currentCount = nextCount;
        level += 1;
    }
    let finalPath: string | null = null;
    for await (const record of readJsonLines(currentPath, signal)) {
        if (!isRecord(record) || typeof record.path !== 'string' || record.path.length === 0) {
            throw new Error('Scan cleanup merged output sidecar contains an invalid path');
        }
        if (finalPath !== null) {
            throw new Error('Scan cleanup merged output sidecar contains too many paths');
        }
        finalPath = record.path;
    }
    if (finalPath === null) {
        throw new Error('Scan cleanup merged output sidecar contained no PDF paths');
    }
    await copyFile(finalPath, stagedPdfPath);
}

export async function mergeScanCleanupPdfPathSidecar(args: Parameters<typeof mergeScanCleanupPdfPathSidecarUnchecked>[0]) {
    try {
        return await mergeScanCleanupPdfPathSidecarUnchecked(args);
    } catch (error) {
        args.signal.throwIfAborted();
        if (error instanceof ScanCleanupStreamingEvidenceError) {
            throw error;
        }
        throw new ScanCleanupStreamingEvidenceError(args.inputPath, getErrorMessage(error));
    }
}

/**
 * Source text one conversion run gathers from its batches. A batch numbers its
 * output pages from zero, so `outputPageOffset` shifts them past the batches
 * before it; one overlay over the merged document then resolves every link.
 */
export interface IScanCleanupSourceTextSink {
    outputPageOffset: number;
    pages: IScanCleanupTextLayerInstruction[];
    skippedNonAffine: number[];
    /** Set by a multi-batch run, whose merged batches carry no stamp of their own. */
    provenanceStampHex?: string;
}

export function collectSourceText(sink: IScanCleanupSourceTextSink, plan: IScanCleanupTextLayerPlan) {
    sink.pages.push(
        ...plan.pages.map((page) => ({
            ...page,
            outputPageIndex: page.outputPageIndex + sink.outputPageOffset,
        })),
    );
    sink.skippedNonAffine.push(...plan.skippedNonAffine);
}

/** Inspects the source pages whose text no overlay could place, one-based; nothing runs when every page was placed. */
export async function inspectSkippedScanCleanupSourceText(input: {
    pages: readonly number[];
    pdfPath: string;
    pdfPageOpsBinary: string | undefined;
    signal: AbortSignal;
    runPageOps: TScanCleanupRunPageOps;
}): Promise<TScanCleanupSummary['sourceTextOmission']> {
    if (input.pages.length === 0 || input.pdfPageOpsBinary === undefined) {
        return undefined;
    }
    return inspectScanCleanupSourceTextOmission({
        pdfPath: input.pdfPath,
        pages: input.pages,
        pdfPageOpsBinary: input.pdfPageOpsBinary,
        signal: input.signal,
        runPageOps: input.runPageOps,
    });
}
