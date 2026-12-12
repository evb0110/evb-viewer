import { describe, expect, it } from 'vitest';
import type { IViewerInvariantReport } from '@app/modules/viewer-invariants/viewerInvariantTypes';
import { evaluateViewerInvariantCheckpoint } from '@tests/e2e/electron/helpers/viewerInvariants';

function createReport(overrides: Partial<IViewerInvariantReport> = {}): IViewerInvariantReport {
    return {
        observed: {
            annotationIds: ['ann-1'],
            mountedPageNumbers: [1],
            noteWindowAnnotationIds: ['note-1'],
            pageIndicator: 1,
        },
        observedAt: 1_700_000_000_000,
        passed: ['R1-toolbar-page-visible', 'A1-annotation-page-containment', 'S0-viewer-settled'],
        skipped: [
            { id: 'L1-fit-mode-scroll-range', kind: 'not-applicable', reason: 'the viewer is at a custom zoom, not a fit mode' },
            {
                id: 'A1-annotation-normalized-drift',
                kind: 'not-applicable',
                reason: 'stateless observation skips two-observation comparisons',
            },
            { id: 'A2-note-window-over-chrome', kind: 'not-applicable', reason: 'no note window is open' },
            { id: 'A2-note-window-follows-anchor', kind: 'not-applicable', reason: 'no comparable earlier observation' },
            {
                id: 'C2-renderer-diagnostics-clean',
                kind: 'not-applicable',
                reason: 'the caller did not declare the open document well formed',
            },
        ],
        unresolved: [],
        violations: [],
        ...overrides,
    };
}

describe('evaluateViewerInvariantCheckpoint', () => {
    it('passes when required checks ran, required identities are present, and no violations occurred', () => {
        const result = evaluateViewerInvariantCheckpoint(createReport(), {
            checkpoint: 'clean open',
            requirePresent: {
                annotationIds: ['ann-1'],
                noteWindowFor: ['note-1'],
                pageIndicator: true,
            },
            requireRan: ['R1-toolbar-page-visible', 'A1-annotation-page-containment'],
        });

        expect(result.tolerated).toEqual([]);
        expect(result.unresolved).toEqual([]);
    });

    it('matches expected known-defect exceptions bidirectionally and fails when stale', () => {
        const report = createReport({
            violations: [
                {
                    evidence: { annotationId: 'note-1' },
                    id: 'A2-note-window-over-chrome',
                    message: 'note covers toolbar',
                },
            ],
        });

        const tolerated = evaluateViewerInvariantCheckpoint(report, {
            checkpoint: 'known defect',
            expected: [{ annotationId: 'note-1', id: 'A2-note-window-over-chrome', reason: 'tracked bug' }],
        });
        expect(tolerated.tolerated).toHaveLength(1);

        expect(() =>
            evaluateViewerInvariantCheckpoint(createReport(), {
                checkpoint: 'fixed defect with stale exception',
                expected: [{ annotationId: 'note-1', id: 'A2-note-window-over-chrome', reason: 'tracked bug' }],
            }),
        ).toThrow(/tolerated but not observed: A2-note-window-over-chrome on note-1/u);
    });

    it('distinguishes unavailable from not-applicable in failure diagnostics', () => {
        const report = createReport({
            passed: [],
            skipped: [
                { id: 'R1-toolbar-page-visible', kind: 'unavailable', reason: 'no single painted workspace host is active' },
                { id: 'L1-fit-mode-scroll-range', kind: 'not-applicable', reason: 'the viewer is at a custom zoom, not a fit mode' },
            ],
        });

        expect(() =>
            evaluateViewerInvariantCheckpoint(report, {
                checkpoint: 'missing viewer surface',
                requireRan: ['R1-toolbar-page-visible'],
            }),
        ).toThrow(
            /R1-toolbar-page-visible did not run \(unavailable\): no single painted workspace host is active[\s\S]*unavailable: R1-toolbar-page-visible[\s\S]*not applicable here: L1-fit-mode-scroll-range/u,
        );
    });
});
