// @vitest-environment happy-dom

import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { VIEWER_INVARIANT_IDS } from '@contracts/diagnostics/viewerBugReport';
import { evaluateViewerSurfaceInvariants, resetViewerInvariantMemory } from '@app/modules/viewer-invariants/checkViewerInvariants';
import { ensureViewerDiagnosticLog } from '@app/modules/viewer-invariants/viewerDiagnosticLog';
import { notifyRendererDiagnosticNotice } from '@app/utils/rendererDiagnosticNotices';
import { disposeViewerActionLog, installViewerActionLog, readViewerUserActions } from '@app/modules/viewer-invariants/viewerActionLog';
import type { IViewerSurface } from '@app/modules/viewer-invariants/viewerInvariantTypes';

function createBaseSurface(overrides: Partial<IViewerSurface> = {}): IViewerSurface {
    return {
        chrome: [{ name: '#editor-global-toolbar-host', rect: { left: 0, top: 0, width: 1000, height: 48 } }],
        continuousScroll: true,
        horizontalScrollRangePx: 0,
        noteWindows: [],
        overlays: [],
        pages: [
            {
                pageNumber: 1,
                rect: { left: 100, top: 60, width: 600, height: 700 },
                rendered: true,
                rowRect: null,
                viewRotation: 0,
            },
        ],
        toolbarPageNumber: 1,
        toolbarPageText: '1',
        toolbarTotalPages: 3,
        verticalScrollRangePx: 1_200,
        viewMode: 'single',
        viewportRect: { left: 0, top: 48, width: 1000, height: 752 },
        workspaceTabId: 'tab-1',
        zoomMode: 'fit-width',
        ...overrides,
    };
}

describe('viewer-invariants evaluator', () => {
    beforeEach(() => {
        resetViewerInvariantMemory();
        document.body.innerHTML = '';
    });

    afterEach(() => {
        disposeViewerActionLog();
        resetViewerInvariantMemory();
    });

    it('partitions all invariants into passed, skipped (not-applicable vs unavailable), and violations', () => {
        const unavailableReport = evaluateViewerSurfaceInvariants(null, 'no single painted workspace host is active');
        expect(unavailableReport.violations).toEqual([]);
        expect(unavailableReport.passed).toEqual([]);
        expect(unavailableReport.skipped.filter((entry) => entry.kind === 'unavailable').map((entry) => entry.id)).toEqual([
            'R1-toolbar-page-visible',
            'L1-fit-mode-scroll-range',
            'A1-annotation-page-containment',
            'A1-annotation-normalized-drift',
            'A2-note-window-over-chrome',
            'A2-note-window-follows-anchor',
        ]);
        expect(unavailableReport.skipped.filter((entry) => entry.kind === 'not-applicable').map((entry) => entry.id)).toEqual([
            'S0-viewer-settled',
            'C2-renderer-diagnostics-clean',
        ]);

        const surface = createBaseSurface();
        const settledReport = evaluateViewerSurfaceInvariants(surface, null, {
            documentWellFormed: true,
            settleFailure: null,
        });
        expect(settledReport.violations).toEqual([]);
        expect(settledReport.passed).toEqual([
            'C2-renderer-diagnostics-clean',
            'L1-fit-mode-scroll-range',
            'R1-toolbar-page-visible',
            'S0-viewer-settled',
        ]);
        expect(settledReport.skipped.every((entry) => entry.kind === 'not-applicable')).toBe(true);
        const accounted = new Set([...settledReport.passed, ...settledReport.skipped.map((entry) => entry.id)]);
        expect(accounted.size).toBe(VIEWER_INVARIANT_IDS.length);
    });

    it('reports S0-viewer-settled as violated when settle fails and not-applicable when unrequested', () => {
        const surface = createBaseSurface();
        const failed = evaluateViewerSurfaceInvariants(surface, null, { settleFailure: 'timed out after 10000ms' });
        expect(failed.violations.map((entry) => entry.id)).toEqual(['S0-viewer-settled']);
        expect(failed.passed).not.toContain('S0-viewer-settled');

        const unrequested = evaluateViewerSurfaceInvariants(surface, null);
        expect(unrequested.skipped).toContainEqual({
            id: 'S0-viewer-settled',
            kind: 'not-applicable',
            reason: 'no settle wait was requested for this observation',
        });
    });

    it('detects R1 toolbar mismatch, L1 fit-width overflow, and A2 painted chrome overlap while allowing clipped layout overhang', () => {
        const violated = evaluateViewerSurfaceInvariants(
            createBaseSurface({
                horizontalScrollRangePx: 18,
                toolbarPageNumber: 3,
                toolbarPageText: '3',
                noteWindows: [
                    {
                        anchorPageNumber: 1,
                        anchorRect: { left: 100, top: 60, width: 600, height: 700 },
                        annotationId: 'note-over-toolbar',
                        hidden: false,
                        paintedRect: { left: 200, top: 20, width: 220, height: 140 },
                        rect: { left: 200, top: 48, width: 220, height: 140 },
                        userPlacementSequence: 0,
                    },
                ],
            }),
            null,
        );
        expect(violated.violations.map((entry) => entry.id)).toEqual([
            'R1-toolbar-page-visible',
            'L1-fit-mode-scroll-range',
            'A2-note-window-over-chrome',
        ]);

        // Clipped layout box overhanging toolbar is acceptable when paintedRect stays inside the pane.
        const clippedSafe = evaluateViewerSurfaceInvariants(
            createBaseSurface({
                noteWindows: [
                    {
                        anchorPageNumber: 1,
                        anchorRect: { left: 100, top: 60, width: 600, height: 700 },
                        annotationId: 'note-clipped',
                        hidden: false,
                        paintedRect: { left: 200, top: 52, width: 220, height: 140 },
                        rect: { left: 200, top: 52, width: 220, height: 140 },
                        userPlacementSequence: 0,
                    },
                ],
            }),
            null,
        );
        expect(clippedSafe.violations).toEqual([]);
        expect(clippedSafe.passed).toContain('A2-note-window-over-chrome');
    });

    it('isolates stateless checks from prior stateful monitor memory while stateful checks catch drift', () => {
        const beforeSurface = createBaseSurface({
            overlays: [
                {
                    annotationId: 'ann-1',
                    kind: 'shape',
                    outsidePage: false,
                    pageNumber: 1,
                    rect: { left: 150, top: 120, width: 100, height: 80 },
                    screenSized: false,
                    selected: false,
                    subtype: null,
                },
            ],
        });
        // Passive monitor seeds memory at the initial annotation position.
        expect(evaluateViewerSurfaceInvariants(beforeSurface, null).violations).toEqual([]);

        const movedSurface = createBaseSurface({
            overlays: [
                {
                    annotationId: 'ann-1',
                    kind: 'shape',
                    outsidePage: false,
                    pageNumber: 1,
                    rect: { left: 260, top: 220, width: 100, height: 80 },
                    screenSized: false,
                    selected: false,
                    subtype: null,
                },
            ],
        });

        // A stateless read (used by bug reports and teardown audits) must neither trigger drift nor mutate memory.
        const stateless = evaluateViewerSurfaceInvariants(movedSurface, null, {
            remember: false,
            stateless: true,
        });
        expect(stateless.violations).toEqual([]);
        expect(stateless.skipped).toContainEqual(expect.objectContaining({ id: 'A1-annotation-normalized-drift', kind: 'not-applicable' }));

        // A subsequent stateful check still sees the original memory and reports the drift.
        const stateful = evaluateViewerSurfaceInvariants(movedSurface, null, { remember: false });
        expect(stateful.violations.map((entry) => entry.id)).toEqual(['A1-annotation-normalized-drift']);
    });

    it('does not consume retained renderer diagnostics during stateless checks', () => {
        ensureViewerDiagnosticLog();
        notifyRendererDiagnosticNotice({
            occurredAt: Date.now(),
            signature: 'unhandled:test-error',
            source: 'unhandled-rejection',
        });

        const surface = createBaseSurface();
        const stateless = evaluateViewerSurfaceInvariants(surface, null, {
            documentWellFormed: true,
            stateless: true,
        });
        expect(stateless.violations).toEqual([]);
        expect(stateless.skipped).toContainEqual(expect.objectContaining({ id: 'C2-renderer-diagnostics-clean', kind: 'not-applicable' }));

        const stateful = evaluateViewerSurfaceInvariants(surface, null, { documentWellFormed: true });
        expect(stateful.violations.map((entry) => entry.id)).toEqual(['C2-renderer-diagnostics-clean']);
    });
});

describe('viewerActionLog multi-pane scoping', () => {
    beforeEach(() => {
        disposeViewerActionLog();
        document.body.innerHTML = '';
    });

    afterEach(() => {
        disposeViewerActionLog();
        document.body.innerHTML = '';
    });

    it('records viewer state from the event workspace or active pane rather than the first DOM pane', () => {
        document.body.innerHTML = `
            <div class="editor-pane">
                <div class="workspace-host" data-workspace-tab-id="tab-1">
                    <div data-document-viewer-chassis-viewport>
                        <div data-pdf-page-track data-pdf-continuous-scroll="true" data-pdf-view-mode="single" data-pdf-zoom-mode="fit-width"></div>
                    </div>
                </div>
            </div>
            <div class="editor-pane is-active">
                <div class="workspace-host" data-workspace-active="true" data-workspace-tab-id="tab-2">
                    <div data-document-viewer-chassis-viewport>
                        <div data-pdf-page-track data-pdf-continuous-scroll="false" data-pdf-view-mode="facing" data-pdf-zoom-mode="fit-height">
                            <button type="button" data-testid="pane-two-button">Action</button>
                        </div>
                    </div>
                </div>
            </div>
        `;

        installViewerActionLog();

        const secondPaneButton = document.querySelector<HTMLButtonElement>('[data-testid="pane-two-button"]')!;
        secondPaneButton.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, clientX: 50, clientY: 60 }));
        window.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, code: 'PageDown' }));

        const recorded = readViewerUserActions();
        expect(recorded).toHaveLength(2);
        expect(recorded[0]).toMatchObject({
            target: 'pane-two-button',
            type: 'pointerdown',
            viewerState: {
                continuousScroll: false,
                viewMode: 'facing',
                zoomMode: 'fit-height',
            },
        });
        expect(recorded[1]).toMatchObject({
            code: 'PageDown',
            type: 'key',
            viewerState: {
                continuousScroll: false,
                viewMode: 'facing',
                zoomMode: 'fit-height',
            },
        });
    });

    it('splits consecutive wheel gestures when events move to a different workspace pane', () => {
        document.body.innerHTML = `
            <div class="editor-pane">
                <div class="workspace-host" data-workspace-tab-id="tab-1">
                    <div data-document-viewer-chassis-viewport>
                        <div data-pdf-page-track data-pdf-continuous-scroll="true" data-pdf-view-mode="single" data-pdf-zoom-mode="fit-width">
                            <div data-testid="pane-one-surface"></div>
                        </div>
                    </div>
                </div>
            </div>
            <div class="editor-pane is-active">
                <div class="workspace-host" data-workspace-active="true" data-workspace-tab-id="tab-2">
                    <div data-document-viewer-chassis-viewport>
                        <div data-pdf-page-track data-pdf-continuous-scroll="false" data-pdf-view-mode="facing" data-pdf-zoom-mode="fit-height">
                            <div data-testid="pane-two-surface"></div>
                        </div>
                    </div>
                </div>
            </div>
        `;

        installViewerActionLog();

        const paneOne = document.querySelector<HTMLElement>('[data-testid="pane-one-surface"]')!;
        const paneTwo = document.querySelector<HTMLElement>('[data-testid="pane-two-surface"]')!;
        paneOne.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 120 }));
        paneTwo.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 80 }));

        const recorded = readViewerUserActions();
        expect(recorded).toHaveLength(2);
        expect(recorded[0]).toMatchObject({
            summedDelta: { x: 0, y: 120 },
            target: 'pane-one-surface',
            type: 'wheel-gesture',
            viewerState: { viewMode: 'single', zoomMode: 'fit-width' },
        });
        expect(recorded[1]).toMatchObject({
            summedDelta: { x: 0, y: 80 },
            target: 'pane-two-surface',
            type: 'wheel-gesture',
            viewerState: { viewMode: 'facing', zoomMode: 'fit-height' },
        });
    });
});
