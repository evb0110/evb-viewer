import { afterEach, describe, expect, it, vi } from 'vitest';
import { computed, effectScope, shallowRef } from 'vue';
import { DEFAULT_ANNOTATION_SETTINGS } from '@app/constants/annotationDefaults';
import { AnnotationApplication } from '@app/modules/pdf-viewer/annotations/annotationApplication';
import { usePdfAnnotationEditorSurface } from '@app/modules/pdf-viewer/runtime/annotations/usePdfAnnotationEditorSurface';
import { useAnnotationStoreSnapshot } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import type { IAnnotationMarkerRect, TAnnotationTool } from '@app/types/annotations';

import { useAnnotationKeyboardCommands } from '@app/modules/pdf-viewer/annotations/editor/useAnnotationKeyboardCommands';
import type { ITextBoxEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';

const rect: IAnnotationMarkerRect = {
    left: 0.1,
    top: 0.2,
    width: 0.2,
    height: 0.05,
};

function createSurfaceHarness(rotation: 0 | 90 | 180 | 270 = 0, viewRotation: 0 | 90 | 180 | 270 = 0) {
    const annotationApplication = shallowRef(new AnnotationApplication('surface-test'));
    const emitAnnotationModified = vi.fn();
    const emitShapeContextMenu = vi.fn();
    const onCreationCompleted = vi.fn();
    const scope = effectScope();
    activeScopes.add(scope);
    const surface = scope.run(() =>
        usePdfAnnotationEditorSurface({
            annotationApplication,
            entitiesByPage: useAnnotationStoreSnapshot(annotationApplication).entitiesByPage,
            getPageGeometry: () => ({
                pageView: [0, 0, 600, 800],
                rotation,
                viewRotation,
            }),
            activeTool: computed<TAnnotationTool>(() => 'select'),
            settings: computed(() => DEFAULT_ANNOTATION_SETTINGS),
            emitAnnotationModified,
            emitShapeContextMenu,
            onCreationCompleted,
        }),
    )!;
    const stop = () => {
        if (!activeScopes.delete(scope)) {
            return;
        }
        scope.stop();
    };
    return {
        annotationApplication,
        emitAnnotationModified,
        emitShapeContextMenu,
        onCreationCompleted,
        surface,
        stop,
    };
}

const activeScopes = new Set<ReturnType<typeof effectScope>>();
describe('actual keyboard to Surface nudge integration', () => {
    afterEach(() => {
        for (const scope of activeScopes) {
            scope.stop();
        }
        activeScopes.clear();
    });

    // One representative case: a rotated page whose width and height swap, under a non-trivial viewer rotation.
    it('ArrowUp obeys screen direction at intrinsic 90 and viewer 270', () => {
        const rotation = 90;
        const viewRotation = 270;
        const { surface } = createSurfaceHarness(rotation, viewRotation);
        const box = surface.createTextBoxAt(0, rect);
        surface.select([box.identity.id]);
        const keyboard = useAnnotationKeyboardCommands({
            surface,
            pageView: () => [0, 0, 600, 800],
            pageRotation: () => rotation,
        });
        keyboard.handleKeydown({
            key: 'ArrowUp',
            target: null,
            altKey: false,
            ctrlKey: false,
            metaKey: false,
            shiftKey: false,
            preventDefault() {},
            stopPropagation() {},
        });
        const moved = surface.selectedAnnotations.value[0] as ITextBoxEntity;
        const width = 800;
        const height = 600;
        const planeDx = (moved.rect.left - box.rect.left) * width;
        const planeDy = (moved.rect.top - box.rect.top) * height;
        const angle = (viewRotation * Math.PI) / 180;
        const screenDx = planeDx * Math.cos(angle) - planeDy * Math.sin(angle);
        const screenDy = planeDx * Math.sin(angle) + planeDy * Math.cos(angle);
        expect(screenDx).toBeCloseTo(0);
        expect(screenDy).toBeCloseTo(-1);
    });
});
