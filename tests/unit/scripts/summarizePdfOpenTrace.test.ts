import { describe, expect, it } from 'vitest';
import { createOpaqueTraceSourceId, PDF_RENDER_TRACE_VERSION, type IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';
import { PDF_OPEN_TRACE_SUMMARY_VERSION, summarizePdfOpenTrace } from '@scripts/diagnostics/summarizePdfOpenTrace';
import { resolveDiagnosticFixture } from '@scripts/diagnostics/runPdfOpenDiagnostics';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

function entry(event: string, traceAtMs: number, payload: Record<string, unknown> = {}): IPdfRenderTraceEntry {
    return {
        event,
        payload: {
            traceVersion: PDF_RENDER_TRACE_VERSION,
            traceAtMs,
            ...payload,
        },
    };
}

describe('summarizePdfOpenTrace', () => {
    it('summarizes a large path-backed open with overlapped validation and commit without forcing order', () => {
        const requestSourceId = createOpaqueTraceSourceId('/Users/example/docs/large-book.pdf')!;
        const workingSourceId = createOpaqueTraceSourceId('/Users/example/tmp/working-copy-1.pdf')!;
        const declaredBytes = 722_178_517;

        const trace: IPdfRenderTraceEntry[] = [
            entry('viewport-session-open-requested', 100, { sourceId: requestSourceId, opened: true, requestedPage: 1 }),
            entry('pdf-open-direct-start', 102, { openRequestId: 'req-1', sourceId: requestSourceId }),
            entry('pdf-open-capability-end', 110, {
                openRequestId: 'req-1',
                sourceId: requestSourceId,
                workingSourceId,
                resultKind: 'pdf',
                elapsedMs: 10,
            }),
            entry('pdf-open-source-stat-end', 115, {
                openRequestId: 'req-1',
                sourceId: workingSourceId,
                size: declaredBytes,
                elapsedMs: 5,
            }),
            entry('pdf-open-source-ready', 116, {
                openRequestId: 'req-1',
                sourceId: workingSourceId,
                sourceKind: 'path',
                declaredSize: declaredBytes,
                directBinaryPayloadLimit: 512 * 1024 * 1024,
            }),
            entry('pdf-open-validate-start', 120, { openRequestId: 'req-1', sourceId: workingSourceId }),
            // Large path-backed open overlaps state commit before validation finishes.
            entry('pdf-open-state-commit-start', 125, {
                openRequestId: 'req-1',
                sourceId: workingSourceId,
                sourceKind: 'path',
                revision: 'rev-1',
            }),
            entry('pdf-document-load-start', 128, {
                loadToken: 1,
                version: 1,
                sourceKind: 'path',
                sourceId: workingSourceId,
                revision: 'rev-1',
                declaredSizeBytes: declaredBytes,
            }),
            entry('pdf-document-engine-submit', 130, {
                version: 1,
                sourceKind: 'path',
                sourceId: workingSourceId,
                revision: 'rev-1',
                declaredSizeBytes: declaredBytes,
            }),
            entry('pdf-document-engine-open', 165, {
                version: 1,
                numPages: 882,
                sourceKind: 'path',
                sourceId: workingSourceId,
                revision: 'rev-1',
                declaredSizeBytes: declaredBytes,
                elapsedMs: 35,
            }),
            entry('pdf-open-state-commit-end', 170, {
                openRequestId: 'req-1',
                sourceId: workingSourceId,
                didCommit: true,
                revision: 'rev-1',
                elapsedMs: 45,
            }),
            entry('pdf-open-validate-end', 180, {
                openRequestId: 'req-1',
                sourceId: workingSourceId,
                isValid: true,
                cacheResult: 'miss',
                elapsedMs: 60,
            }),
            entry('pdf-document-geometry-ready', 190, {
                loadToken: 1,
                version: 1,
                sourceKind: 'path',
                sourceId: workingSourceId,
                revision: 'rev-1',
                numPages: 882,
                geometrySource: 'native-exact',
                sparseFallback: false,
                elapsedMs: 62,
            }),
            entry('pdf-document-load-settled', 192, {
                loadToken: 1,
                version: 1,
                sourceKind: 'path',
                sourceId: workingSourceId,
                revision: 'rev-1',
                status: 'ready',
                numPages: 882,
                elapsedMs: 64,
            }),
            entry('pdf-open-direct-end', 195, {
                openRequestId: 'req-1',
                sourceId: requestSourceId,
                status: 'opened',
                workingSourceId,
            }),
            entry('pdf-raster-job-committed', 240, {
                loadToken: 1,
                version: 1,
                revision: 'rev-1',
                pageNumber: 1,
                lane: 'viewport-visible',
                renderKey: '1:1',
                sequence: 1,
                targetId: 'page-viewer',
                reusedRaster: false,
                elapsedMs: 40,
            }),
            entry('renderer-canvas-mounted', 242, { pageNumber: 1, requestId: 1, intent: 'viewport' }),
            entry('renderer-layer-hydration-settled', 260, { pageNumber: 1, outcome: 'ready' }),
            entry('pdf-annotation-projection-start', 265, {
                loadToken: 1,
                version: 1,
                revision: 'rev-1',
                sourceId: workingSourceId,
            }),
            entry('pdf-annotation-projection-settled', 295, {
                loadToken: 1,
                version: 1,
                revision: 'rev-1',
                sourceId: workingSourceId,
                status: 'ready',
                entityCount: 12,
                elapsedMs: 30,
            }),
        ];

        const summary = summarizePdfOpenTrace(trace, {
            ownedPageShellMs: 112,
            sampledMeaningfulPixelsMs: 255,
        });

        expect(summary.summaryVersion).toBe(PDF_OPEN_TRACE_SUMMARY_VERSION);
        expect(summary.traceVersionsObserved).toEqual([PDF_RENDER_TRACE_VERSION]);
        expect(summary.attempts).toHaveLength(1);
        expect(summary.traceIntegrity.overlappingOpenCount).toBe(0);
        expect(summary.attempt?.outcome).toBe('accepted');
        expect(summary.attempt?.validationCacheResult).toBe('miss');
        expect(summary.attempt?.validationCommitOrder).toBe('commit-before-validate-end');
        expect(summary.attempt?.numPages).toBe(882);
        expect(summary.attempt?.geometrySource).toBe('native-exact');

        expect(summary.milestones.openClaim).toMatchObject({ value: 0, units: 'ms', availability: 'observed' });
        expect(summary.milestones.engineSubmit).toMatchObject({
            value: 30,
            units: 'ms',
            boundary: 'document-source',
            availability: 'observed',
        });
        expect(summary.milestones.engineOpen).toMatchObject({
            value: 65,
            units: 'ms',
            boundary: 'document-source',
            availability: 'observed',
        });
        expect(summary.milestones.engineOpenDuration).toMatchObject({ value: 35, units: 'ms', interval: 'span', availability: 'observed' });
        expect(summary.milestones.geometryReady).toMatchObject({
            value: 90,
            units: 'ms',
            boundary: 'document-session',
            availability: 'observed',
        });
        expect(summary.milestones.firstCommittedRaster).toMatchObject({
            value: 140,
            units: 'ms',
            boundary: 'raster-scheduler',
            availability: 'observed',
        });
        expect(summary.milestones.firstSampledMeaningfulPixels).toMatchObject({
            value: 255,
            units: 'ms',
            boundary: 'visual-pixel-sampler',
            availability: 'observed',
        });
        expect(summary.milestones.firstOwnedTextReady).toMatchObject({
            value: 160,
            units: 'ms',
            boundary: 'page-resources',
            availability: 'observed',
        });
        expect(summary.milestones.annotationProjectionReady).toMatchObject({
            value: 195,
            units: 'ms',
            boundary: 'annotation-projection',
            availability: 'observed',
        });

        // Observed zero (path-backed bypassed eager JS read) vs unavailable counters.
        expect(summary.bytes.declaredFileSize).toMatchObject({ value: declaredBytes, units: 'bytes', availability: 'observed' });
        expect(summary.bytes.eagerJsRead).toMatchObject({
            value: 0,
            units: 'bytes',
            availability: 'observed',
            reason: 'path-backed-bypassed-eager-read',
        });
        expect(summary.bytes.vfsRequestedRange).toMatchObject({
            value: null,
            units: 'bytes',
            availability: 'unavailable',
            reason: 'no-js-range-counter',
        });
        expect(summary.bytes.physicalDiskIo).toMatchObject({ value: null, units: 'bytes', availability: 'unavailable' });
        expect(summary.bytes.liveRetainedRasterMemory).toMatchObject({ value: null, units: 'bytes', availability: 'unavailable' });

        expect(summary.sourceBoundaryVerification).toEqual({
            status: 'verified',
            matched: true,
            boundariesObserved: ['open-flow', 'document-source', 'document-session', 'annotation-projection'],
            boundarySourceIds: {
                'open-flow': workingSourceId,
                'document-source': workingSourceId,
                'document-session': workingSourceId,
                'annotation-projection': workingSourceId,
            },
        });
        expect(summary.supersededRenderVerification.supersededCount).toMatchObject({ value: 0, availability: 'observed' });
        expect(summary.supersededRenderVerification.supersededThatWonCount).toBe(0);
        expect(summary.traceIntegrity.anomalies).toEqual([]);
        expect(summary.traceIntegrity.truncated).toBe(false);
    });

    it('keeps publication timestamp distinct from sampled meaningful pixels and handles legitimate skips', () => {
        const blobSourceId = 'blob:1:4096';
        const trace: IPdfRenderTraceEntry[] = [
            entry('pdf-document-load-start', 10, {
                loadToken: 2,
                version: 1,
                sourceKind: 'blob',
                sourceId: blobSourceId,
                revision: null,
                declaredSizeBytes: 4096,
            }),
            entry('pdf-document-engine-submit', 12, {
                version: 1,
                sourceKind: 'blob',
                sourceId: blobSourceId,
                revision: null,
                declaredSizeBytes: 4096,
            }),
            entry('pdf-document-engine-open', 22, {
                version: 1,
                numPages: 3,
                sourceKind: 'blob',
                sourceId: blobSourceId,
                revision: null,
                declaredSizeBytes: 4096,
                elapsedMs: 10,
            }),
            entry('pdf-document-geometry-ready', 28, {
                loadToken: 2,
                version: 1,
                sourceKind: 'blob',
                sourceId: blobSourceId,
                revision: null,
                numPages: 3,
                geometrySource: 'page-metrics',
                elapsedMs: 18,
            }),
            entry('pdf-document-load-settled', 30, {
                loadToken: 2,
                version: 1,
                sourceKind: 'blob',
                sourceId: blobSourceId,
                revision: null,
                status: 'ready',
                numPages: 3,
                elapsedMs: 20,
            }),
            entry('renderer-canvas-mounted', 45, { pageNumber: 1, requestId: 1, intent: 'viewport' }),
            entry('renderer-layer-hydration-settled', 48, { pageNumber: 1, outcome: 'canvas-only' }),
            entry('pdf-annotation-projection-settled', 50, {
                loadToken: 2,
                version: 1,
                revision: null,
                sourceId: blobSourceId,
                status: 'skipped',
                reason: 'no-path-source',
                entityCount: 0,
                elapsedMs: 0,
            }),
        ];

        const summary = summarizePdfOpenTrace(trace);
        expect(summary.milestones.firstCommittedRaster).toMatchObject({ value: 35, boundary: 'page-resources', availability: 'observed' });
        expect(summary.milestones.firstSampledMeaningfulPixels).toMatchObject({
            value: null,
            boundary: 'visual-pixel-sampler',
            availability: 'unavailable',
            reason: 'visual-sampler-not-provided',
        });
        expect(summary.milestones.firstOwnedTextReady).toMatchObject({
            value: null,
            availability: 'skipped',
            reason: 'canvas-only-hydration',
        });
        expect(summary.milestones.annotationProjectionReady).toMatchObject({
            value: null,
            availability: 'skipped',
            reason: 'no-path-source',
        });
        expect(summary.bytes.eagerJsRead).toMatchObject({ value: null, availability: 'unavailable' });
        expect(summary.supersededRenderVerification.supersededCount).toMatchObject({ value: null, availability: 'unavailable' });
    });

    it('correlates validation cache hit, sequential validate-before-commit, retries, and overlapping tabs', () => {
        const srcA = 'path:aaaa000011112222';
        const srcB = 'path:bbbb000011112222';
        const trace: IPdfRenderTraceEntry[] = [
            // First attempt for srcA fails
            entry('pdf-open-direct-start', 10, { openRequestId: 'req-a1', sourceId: srcA }),
            entry('pdf-open-validate-start', 15, { openRequestId: 'req-a1', sourceId: srcA }),
            entry('pdf-open-validate-end', 25, {
                openRequestId: 'req-a1',
                sourceId: srcA,
                isValid: false,
                cacheResult: 'miss',
                elapsedMs: 10,
            }),
            entry('pdf-open-direct-end', 26, { openRequestId: 'req-a1', sourceId: srcA, status: 'failed' }),
            // Second attempt (retry for srcA) overlaps with tab B opening srcB
            entry('pdf-open-direct-start', 40, { openRequestId: 'req-a2', sourceId: srcA }),
            entry('pdf-open-direct-start', 45, { openRequestId: 'req-b1', sourceId: srcB }),
            entry('pdf-open-validate-start', 50, { openRequestId: 'req-a2', sourceId: srcA }),
            entry('pdf-open-validate-end', 52, {
                openRequestId: 'req-a2',
                sourceId: srcA,
                isValid: true,
                cacheResult: 'hit',
                elapsedMs: 2,
            }),
            entry('pdf-open-state-commit-start', 55, { openRequestId: 'req-a2', sourceId: srcA, revision: 'rev-a2', sourceKind: 'data' }),
            entry('pdf-open-source-read-end', 54, {
                openRequestId: 'req-a2',
                sourceId: srcA,
                declaredSize: 2048,
                bytesRead: 2048,
                elapsedMs: 3,
            }),
            entry('pdf-document-load-start', 56, { loadToken: 10, version: 2, sourceKind: 'blob', sourceId: srcA, revision: 'rev-a2' }),
            entry('pdf-document-engine-submit', 57, { version: 2, sourceKind: 'blob', sourceId: srcA, revision: 'rev-a2' }),
            entry('pdf-document-engine-open', 62, {
                version: 2,
                numPages: 4,
                sourceKind: 'blob',
                sourceId: srcA,
                revision: 'rev-a2',
                elapsedMs: 5,
            }),
            entry('pdf-document-load-settled', 65, {
                loadToken: 10,
                version: 2,
                sourceKind: 'blob',
                sourceId: srcA,
                revision: 'rev-a2',
                status: 'ready',
                numPages: 4,
            }),
            entry('pdf-open-direct-end', 66, { openRequestId: 'req-a2', sourceId: srcA, status: 'opened' }),
            // Overlapping tab B becomes stale
            entry('pdf-open-direct-end', 70, { openRequestId: 'req-b1', sourceId: srcB, status: 'stale' }),
        ];

        const summary = summarizePdfOpenTrace(trace);
        expect(summary.attempts).toHaveLength(3);
        expect(summary.attempts.map((attempt) => attempt.outcome)).toEqual(['failed', 'accepted', 'stale']);
        expect(summary.attempt?.openRequestId).toBe('req-a2');
        expect(summary.attempt?.validationCacheResult).toBe('hit');
        expect(summary.attempt?.validationCommitOrder).toBe('validate-end-before-commit');
        expect(summary.bytes.eagerJsRead).toMatchObject({ value: 2048, units: 'bytes', availability: 'observed' });
        expect(summary.traceIntegrity.overlappingOpenCount).toBe(1);
        expect(summary.traceIntegrity.retryCount).toBe(1);
    });

    it('never clamps misordered timestamps to zero and flags anomalies', () => {
        const src = 'path:cccc000011112222';
        const trace: IPdfRenderTraceEntry[] = [
            entry('pdf-open-direct-start', 100, { openRequestId: 'req-order', sourceId: src }),
            entry('pdf-document-load-start', 105, { loadToken: 1, version: 1, sourceKind: 'path', sourceId: src, revision: 'rev-1' }),
            entry('pdf-document-engine-submit', 120, { version: 1, sourceKind: 'path', sourceId: src, revision: 'rev-1' }),
            // Out-of-order timestamp: engine-open precedes engine-submit and open claim.
            entry('pdf-document-engine-open', 90, { version: 1, numPages: 5, sourceKind: 'path', sourceId: src, revision: 'rev-1' }),
            entry('pdf-document-load-settled', 130, {
                loadToken: 1,
                version: 1,
                sourceKind: 'path',
                sourceId: src,
                revision: 'rev-1',
                status: 'ready',
                numPages: 5,
            }),
        ];

        const summary = summarizePdfOpenTrace(trace);
        expect(summary.milestones.engineOpen).toMatchObject({
            value: -10,
            availability: 'misordered',
            reason: 'event-precedes-claim',
        });
        expect(summary.milestones.engineOpenDuration).toMatchObject({
            value: -30,
            availability: 'misordered',
            reason: 'end-precedes-start',
        });
        expect(summary.traceIntegrity.outOfOrderCount).toBe(1);
        expect(summary.traceIntegrity.anomalies.some((item) => item.code === 'misordered-timestamp')).toBe(true);
        expect(summary.traceIntegrity.anomalies.some((item) => item.code === 'misordered-span')).toBe(true);
    });

    it('handles empty, truncated, stale, and aborted traces cleanly without false zeros', () => {
        const emptySummary = summarizePdfOpenTrace([]);
        expect(emptySummary.traceIntegrity.empty).toBe(true);
        expect(emptySummary.attempt).toBeNull();
        expect(emptySummary.bytes.declaredFileSize.availability).toBe('unavailable');
        expect(emptySummary.bytes.eagerJsRead.availability).toBe('unavailable');
        expect(emptySummary.bytes.vfsRequestedRange.availability).toBe('unavailable');

        const truncatedSummary = summarizePdfOpenTrace([
            entry('pdf-open-source-ready', 50, {
                openRequestId: 'req-trunc',
                sourceId: 'path:dddd000011112222',
                sourceKind: 'path',
                declaredSize: 600_000_000,
            }),
        ]);
        expect(truncatedSummary.traceIntegrity.truncated).toBe(true);
        expect(truncatedSummary.attempt?.outcome).toBe('incomplete');
        expect(truncatedSummary.sourceBoundaryVerification.status).toBe('insufficient-boundaries');

        const abortedSummary = summarizePdfOpenTrace([
            entry('pdf-document-load-start', 10, {
                loadToken: 3,
                version: 4,
                sourceKind: 'path',
                sourceId: 'path:eeee000011112222',
                revision: 'rev-4',
            }),
            entry('pdf-document-engine-submit', 12, {
                version: 4,
                sourceKind: 'path',
                sourceId: 'path:eeee000011112222',
                revision: 'rev-4',
            }),
            entry('pdf-document-engine-open-aborted', 20, {
                version: 4,
                sourceKind: 'path',
                sourceId: 'path:eeee000011112222',
                revision: 'rev-4',
                reason: 'superseded',
                elapsedMs: 8,
            }),
        ]);
        expect(abortedSummary.attempt?.outcome).toBe('stale');
    });

    it('detects negative controls: single-boundary source, mismatched source boundaries, and superseded render winning', () => {
        const singleBoundary = summarizePdfOpenTrace([
            entry('pdf-open-direct-start', 10, { openRequestId: 'req-single', sourceId: 'path:1111222233334444' }),
            entry('pdf-open-source-ready', 20, {
                openRequestId: 'req-single',
                sourceId: 'path:1111222233334444',
                sourceKind: 'path',
                declaredSize: 600_000_000,
            }),
        ]);
        expect(singleBoundary.sourceBoundaryVerification.status).toBe('insufficient-boundaries');
        expect(singleBoundary.sourceBoundaryVerification.matched).toBe(false);

        const mismatched = summarizePdfOpenTrace([
            entry('pdf-open-direct-start', 10, { openRequestId: 'req-bad', sourceId: 'path:1111222233334444' }),
            entry('pdf-open-source-ready', 20, {
                openRequestId: 'req-bad',
                sourceId: 'path:1111222233334444',
                sourceKind: 'path',
                declaredSize: 600_000_000,
            }),
            entry('pdf-open-state-commit-start', 22, {
                openRequestId: 'req-bad',
                sourceId: 'path:1111222233334444',
                revision: 'rev-bad',
                sourceKind: 'path',
            }),
            entry('pdf-document-load-start', 24, {
                loadToken: 5,
                version: 1,
                sourceKind: 'path',
                sourceId: 'path:9999888877776666',
                revision: 'rev-bad',
            }),
            entry('pdf-document-engine-submit', 25, {
                version: 1,
                sourceKind: 'path',
                sourceId: 'path:9999888877776666',
                revision: 'rev-bad',
            }),
            entry('pdf-document-engine-open', 30, {
                version: 1,
                numPages: 10,
                sourceKind: 'path',
                sourceId: 'path:9999888877776666',
                revision: 'rev-bad',
            }),
            entry('pdf-document-load-settled', 35, {
                loadToken: 5,
                version: 1,
                sourceKind: 'path',
                sourceId: 'path:9999888877776666',
                revision: 'rev-bad',
                status: 'ready',
                numPages: 10,
            }),
        ]);
        expect(mismatched.sourceBoundaryVerification.status).toBe('mismatch');
        expect(mismatched.sourceBoundaryVerification.matched).toBe(false);
        expect(mismatched.traceIntegrity.anomalies.some((item) => item.code === 'source-boundary-mismatch')).toBe(true);

        const supersededWins = summarizePdfOpenTrace([
            entry('pdf-document-load-start', 10, {
                loadToken: 7,
                version: 1,
                sourceKind: 'path',
                sourceId: 'path:5555666677778888',
                revision: 'rev-7',
            }),
            entry('pdf-document-engine-open', 20, {
                version: 1,
                numPages: 10,
                sourceKind: 'path',
                sourceId: 'path:5555666677778888',
                revision: 'rev-7',
            }),
            entry('pdf-document-load-settled', 22, {
                loadToken: 7,
                version: 1,
                sourceKind: 'path',
                sourceId: 'path:5555666677778888',
                revision: 'rev-7',
                status: 'ready',
                numPages: 10,
            }),
            entry('pdf-raster-job-superseded', 30, {
                loadToken: 7,
                version: 1,
                revision: 'rev-7',
                pageNumber: 1,
                lane: 'viewport-visible',
                renderKey: '1:1',
                sequence: 1,
                targetId: 'viewer',
                stage: 'rendering',
                reason: 'demand-replaced',
            }),
            // Negative control: same superseded job sequence later commits.
            entry('pdf-raster-job-committed', 40, {
                loadToken: 7,
                version: 1,
                revision: 'rev-7',
                pageNumber: 1,
                lane: 'viewport-visible',
                renderKey: '1:1',
                sequence: 1,
                targetId: 'viewer',
                reusedRaster: false,
                elapsedMs: 25,
            }),
        ]);
        expect(supersededWins.supersededRenderVerification.supersededThatWonCount).toBe(1);
        expect(supersededWins.traceIntegrity.anomalies.some((item) => item.code === 'superseded-render-committed')).toBe(true);
    });

    it('rejects a tiny file in resolveDiagnosticFixture unless --allow-small is passed', async () => {
        const tempDir = mkdtempSync(join(tmpdir(), 'evb-open-diag-test-'));
        const tinyPath = join(tempDir, 'tiny.pdf');
        writeFileSync(tinyPath, '%PDF-1.4\n%%EOF\n');
        try {
            await expect(resolveDiagnosticFixture([`--fixture=${tinyPath}`], {})).rejects.toThrow(/below the >512 MiB/u);
            const allowed = await resolveDiagnosticFixture([`--fixture=${tinyPath}`, '--allow-small'], {});
            expect(allowed.mode).toBe('external');
            expect(allowed.sourceId).toMatch(/^path:[0-9a-f]{16}$/u);
            expect(allowed.sourceId).not.toContain('tiny.pdf');
        } finally {
            rmSync(tempDir, { recursive: true, force: true });
        }
    });
});
