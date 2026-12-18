// fallow-ignore-file unused-file -- bundled by browserScanCleanupMrcAcceptance.test.ts.

import * as v from 'valibot';
import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import type { IScanCleanupDetectionResult, IScanCleanupOptions } from '@contracts/scan-cleanup/electronApiScanCleanup';
import { SCAN_DETECTION_RECORD_SCHEMA } from '@contracts/scan-cleanup/nativeArtifactCodecs';

/*
 * Browser Scan Cleanup's compact MRC detection, preview, ink-calibrated B&W
 * conversion, Auto compact preservation, and threshold behavior through the
 * unified Rust document engine (`evb-engine.wasm` on plain pages and
 * `evb-engine-threads.wasm` on cross-origin isolated pages).
 */

const previewSchema = v.object({
    totalPages: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    rawLength: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    rawWidthPx: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    rawHeightPx: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
    outputs: v.array(
        v.object({
            length: v.pipe(v.number(), v.safeInteger(), v.minValue(1)),
        }),
    ),
});

function baseSettings(overrides?: Partial<IScanCleanupOptions>): IScanCleanupOptions {
    return {
        preserveOriginalQuality: false,
        layoutMode: 'force-single',
        outputMode: 'bw',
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

/** Reads every detection record from the engine's little-endian u64 offset-table output. */
async function readIndexedDetectionRecords(blob: Blob, count: number): Promise<IScanCleanupDetectionResult[]> {
    const tableBytes = new Uint8Array(await blob.slice(0, (count + 1) * 8).arrayBuffer());
    const table = new DataView(tableBytes.buffer, tableBytes.byteOffset, tableBytes.byteLength);
    const offset = (index: number) => Number(table.getBigUint64(index * 8, true));
    const dataStart = offset(0);
    if (!Number.isSafeInteger(dataStart) || dataStart !== (count + 1) * 8) {
        throw new Error(`Invalid detection offset table start: ${String(dataStart)}`);
    }
    const payload = new Uint8Array(await blob.slice(dataStart, offset(count)).arrayBuffer());
    const decoder = new TextDecoder();
    const records: IScanCleanupDetectionResult[] = [];
    for (let index = 0; index < count; index += 1) {
        const start = offset(index) - dataStart;
        const end = offset(index + 1) - dataStart;
        const parsed = v.parse(SCAN_DETECTION_RECORD_SCHEMA, JSON.parse(decoder.decode(payload.subarray(start, end))));
        if (parsed.pageNumber !== index + 1) {
            throw new Error(`Detection record mismatch at index ${String(index)}: pageNumber=${String(parsed.pageNumber)}`);
        }
        records.push(parsed);
    }
    return records;
}

async function run(pageCount: number) {
    const blob = new Blob([await (await fetch('/fixture.pdf')).arrayBuffer()], { type: 'application/pdf' });
    const bwSettings = baseSettings({ outputMode: 'bw', thickness: 0 });
    const autoSettings = baseSettings({ outputMode: 'auto', thickness: 0 });

    const detected = await runBrowserEngine<'scan-detect'>({ kind: 'scan-detect', options: { settings: bwSettings } }, [blob]);
    if (!detected.output) {
        throw new Error('scan-detect produced no record table');
    }
    const records = await readIndexedDetectionRecords(detected.output, detected.report.pageCount);
    if (records.length !== pageCount) {
        throw new Error(`Expected ${String(pageCount)} detection records, got ${String(records.length)}`);
    }

    const previewRun = await runBrowserEngine<'scan-convert'>(
        {
            kind: 'scan-convert',
            options: {
                settings: bwSettings,
                preview: 1,
                detection: true,
                review: {},
            },
        },
        [blob, detected.output],
    );
    if (!previewRun.output) {
        throw new Error('scan-convert preview produced no output blob');
    }
    const previewMeta = v.parse(previewSchema, previewRun.report.preview);
    const rawHeader = [...new Uint8Array(await previewRun.output.slice(0, 8).arrayBuffer())];
    const firstOutputHeader = [
        ...new Uint8Array(await previewRun.output.slice(previewMeta.rawLength, previewMeta.rawLength + 8).arrayBuffer()),
    ];

    const startedAt = performance.now();
    const bwRun = await runBrowserEngine<'scan-convert'>(
        {
            kind: 'scan-convert',
            options: {
                settings: bwSettings,
                detection: true,
                review: {},
                diagnostics: true,
            },
        },
        [blob, detected.output],
    );
    const bwMs = Math.round(performance.now() - startedAt);
    if (!bwRun.output) {
        throw new Error('B&W scan-convert produced no output PDF');
    }
    const bwPdfBytes = new Uint8Array(await bwRun.output.arrayBuffer());

    const autoRun = await runBrowserEngine<'scan-convert'>(
        {
            kind: 'scan-convert',
            options: {
                settings: autoSettings,
                detection: true,
                review: {},
                diagnostics: true,
            },
        },
        [blob, detected.output],
    );
    if (!autoRun.output) {
        throw new Error('Auto scan-convert produced no output PDF');
    }
    const autoPdfBytes = new Uint8Array(await autoRun.output.arrayBuffer());

    // Exercise B&W threshold/thickness adjustment on page 15 (fallback reconstruction)
    // to prove threshold settings observably change engine output.
    const thinRun = await runBrowserEngine<'scan-convert'>(
        {
            kind: 'scan-convert',
            options: {
                settings: baseSettings({ outputMode: 'bw', thickness: -2 }),
                pages: [pageCount],
                detection: true,
                review: {},
            },
        },
        [blob, detected.output],
    );
    const thickRun = await runBrowserEngine<'scan-convert'>(
        {
            kind: 'scan-convert',
            options: {
                settings: baseSettings({ outputMode: 'bw', thickness: 2 }),
                pages: [pageCount],
                detection: true,
                review: {},
            },
        },
        [blob, detected.output],
    );
    if (!thinRun.output || !thickRun.output) {
        throw new Error('Threshold scan-convert produced no output PDF');
    }

    return {
        crossOriginIsolated: globalThis.crossOriginIsolated === true,
        detectionCount: records.length,
        detectedPages: records.map((record) => ({
            pageNumber: record.pageNumber,
            classification: record.classification,
            recommendedOutputMode: record.recommendedOutputMode ?? null,
            sourceDpi: record.sourcePageMetadata?.sourceDpi ?? null,
        })),
        preview: {
            totalPages: previewMeta.totalPages,
            rawWidthPx: previewMeta.rawWidthPx,
            rawHeightPx: previewMeta.rawHeightPx,
            outputCount: previewMeta.outputs.length,
            rawHeader,
            firstOutputHeader,
        },
        bw: {
            base64: toBase64(bwPdfBytes),
            summary: bwRun.report.summary ?? null,
            resolvedPlanSha256: bwRun.report.resolvedPlanSha256 ?? null,
            diagnostics: bwRun.report.perPageStreamSizes,
            ms: bwMs,
        },
        auto: {
            base64: toBase64(autoPdfBytes),
            summary: autoRun.report.summary ?? null,
            resolvedPlanSha256: autoRun.report.resolvedPlanSha256 ?? null,
            diagnostics: autoRun.report.perPageStreamSizes,
        },
        threshold: {
            thinBase64: toBase64(new Uint8Array(await thinRun.output.arrayBuffer())),
            thickBase64: toBase64(new Uint8Array(await thickRun.output.arrayBuffer())),
            thinPlanSha256: thinRun.report.resolvedPlanSha256 ?? null,
            thickPlanSha256: thickRun.report.resolvedPlanSha256 ?? null,
        },
    };
}

Reflect.set(globalThis, '__evbRunScanCleanupMrcAcceptance', run);
