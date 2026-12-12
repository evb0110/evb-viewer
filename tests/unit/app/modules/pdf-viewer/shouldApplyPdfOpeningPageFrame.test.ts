import { describe, expect, it } from 'vitest';
import { shouldApplyPdfOpeningPageFrame } from '@app/modules/pdf-viewer/engine/pdf-initial-surface-placeholder/shouldApplyPdfOpeningPageFrame';
import type { TDocumentOpenSurfacePhase } from '@app/modules/document-viewer/runtime/documentOpenSurfaceSession';

describe('shouldApplyPdfOpeningPageFrame', () => {
    it.each(['idle', 'ready', 'failed'] satisfies TDocumentOpenSurfacePhase[])(
        'releases the opening frame when the lifecycle reaches %s',
        (phase) => {
            expect(
                shouldApplyPdfOpeningPageFrame({
                    activeGeneration: 9,
                    frameGeneration: 9,
                    phase,
                }),
            ).toBe(false);
        },
    );

    it('rejects frames from another generation', () => {
        expect(
            shouldApplyPdfOpeningPageFrame({
                activeGeneration: 9,
                frameGeneration: 8,
                phase: 'pending',
            }),
        ).toBe(false);
    });
});
