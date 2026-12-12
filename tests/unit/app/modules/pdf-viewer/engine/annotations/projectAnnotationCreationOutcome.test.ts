import { describe, expect, it } from 'vitest';
import {
    type TAnnotationCreationOutcome,
    projectAnnotationCreationOutcome,
} from '@app/modules/pdf-viewer/engine/annotations/annotationCreationOutcome';

const CANCELLED_REASON = 'The document changed before the annotation was created.';

function project(outcome: TAnnotationCreationOutcome) {
    return projectAnnotationCreationOutcome(outcome, CANCELLED_REASON);
}

describe('projectAnnotationCreationOutcome', () => {
    it('reports success only for an annotation whose editor is bound', () => {
        expect(
            project({
                status: 'created',
                annotationId: 'annotation-1',
            }),
        ).toEqual({ created: true });
    });

    it('refuses success for an annotation whose editor never appeared', () => {
        expect(
            project({
                status: 'pending-editor',
                annotationId: 'annotation-1',
                reason: 'editor-unavailable',
            }),
        ).toEqual({
            created: false,
            reason: 'The annotation was created, but its editor has not appeared yet.',
            failureReason: 'editor-unavailable',
            // Retrying on `created: false` alone would mint a second copy.
            pendingEditor: true,
        });
    });

    it('marks a mode-switch failure as half-done rather than as nothing happened', () => {
        expect(
            project({
                status: 'pending-editor',
                annotationId: 'annotation-1',
                reason: 'mode-switch-failed',
            }),
        ).toMatchObject({
            created: false,
            failureReason: 'mode-switch-failed',
            pendingEditor: true,
        });
    });
});
