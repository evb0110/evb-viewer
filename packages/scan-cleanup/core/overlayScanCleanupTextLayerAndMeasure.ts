import * as v from 'valibot';
import { isRecord } from '@contracts/runtimeGuards';
import { decodeScanCleanupPageOpsResult } from '@contracts/scan-cleanup/nativeArtifactCodecs';
import { readFile, stat, writeFile } from 'fs/promises';
import { join } from 'path';
import { overlayScanCleanupTextLayer } from '@evb/scan-cleanup/core/assembleCompactScanCleanupPages';
import type { IScanCleanupTextLayerPlan } from '@evb/scan-cleanup/core/sourceTextLayer';
import {
    assertScanCleanupCompactSourceBudget,
    type IScanCleanupCompactSourceBudget,
} from '@evb/scan-cleanup/core/policy/scanCleanupRepresentationPolicy';

const COMPACT_SOURCE_BUDGET_SCHEMA = v.nullable(
    v.object({
        compactLayeredPages: v.number(),
        maxOutputBytes: v.number(),
        sourceBytes: v.number(),
    }),
);

/**
 * Overlays the source text once over the finished output. The batches measured
 * the output before this pass, so when the overlay rewrites it, the
 * representation report and the compact-source budget are brought up to date
 * with the file that will be published. Returns the native output loss result
 * and every source page whose text an output omitted: the plan's non-affine
 * pages and those the overlay could not measure onto a split half.
 */
export async function overlayScanCleanupTextLayerAndMeasure(
    sourceText: Pick<IScanCleanupTextLayerPlan, 'pages' | 'skippedNonAffine'>,
    ...args: Parameters<typeof overlayScanCleanupTextLayer> extends [unknown, ...infer TRest] ? TRest : never
) {
    const stagedPdfPath = args[2];
    const scratch = args[3];
    const overlayResult = await overlayScanCleanupTextLayer(sourceText.pages, ...args);
    const stagedPdfModified = overlayResult !== null;
    const result = overlayResult ?? decodeScanCleanupPageOpsResult('');
    const omittedSourcePages = [...new Set([...sourceText.skippedNonAffine, ...result.textOmittedSourcePages])].sort(
        (left, right) => left - right,
    );
    if (!stagedPdfModified) {
        return {
            ...result,
            omittedSourcePages,
            stagedPdfModified: false,
        };
    }
    const after = await stat(stagedPdfPath);
    const reportPath = join(scratch, 'scan-cleanup-representation-report.json');
    const parsedReport: unknown = JSON.parse(await readFile(reportPath, 'utf8'));
    if (!isRecord(parsedReport) || typeof parsedReport.sourceBytes !== 'number' || !Number.isFinite(parsedReport.sourceBytes)) {
        throw new Error(`Invalid scan cleanup representation report JSON at ${reportPath}`);
    }
    const compactSourceBudget: IScanCleanupCompactSourceBudget | null = v.parse(
        COMPACT_SOURCE_BUDGET_SCHEMA,
        parsedReport.compactSourceBudget ?? null,
    );
    parsedReport.outputBytes = after.size;
    parsedReport.outputToSourceByteRatio = after.size / parsedReport.sourceBytes;
    await writeFile(reportPath, `${JSON.stringify(parsedReport, null, 2)}\n`);
    assertScanCleanupCompactSourceBudget(after.size, compactSourceBudget);
    return {
        ...result,
        omittedSourcePages,
        stagedPdfModified: true,
    };
}
