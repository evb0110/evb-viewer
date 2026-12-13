import { assertNever } from '@contracts/assertNever';
import type { TAnnotationTool } from '@app/types/annotations';

export type TCompactMode = 'scan-cleanup' | 'crop' | 'capture' | 'text-review' | 'annotation' | 'search' | 'idle';

interface ICompactModeOwners {
    isCleanup: () => boolean;
    isCrop: () => boolean;
    isCapture: () => boolean;
    isReview: () => boolean;
    annotationTool: () => TAnnotationTool;
    isSearch: () => boolean;
    isLocked: () => boolean;
    isCompact: () => boolean;
    exitCleanup: () => void;
    cancelCrop: () => void;
    cancelCapture: () => void;
    exitReview: () => void;
    changeTool: (tool: TAnnotationTool) => Promise<boolean>;
    exitSearch: () => void;
    closeDrawers: () => void;
}

export function useCompactModeState(owners: ICompactModeOwners) {
    const activeMode = computed<TCompactMode>(() => {
        if (owners.isCleanup()) {
            return 'scan-cleanup';
        }
        if (owners.isCrop()) {
            return 'crop';
        }
        if (owners.isCapture()) {
            return 'capture';
        }
        if (owners.isReview()) {
            return 'text-review';
        }
        const tool = owners.annotationTool();
        if (tool !== 'none' && tool !== 'select') {
            return 'annotation';
        }
        if (owners.isSearch()) {
            return 'search';
        }
        return 'idle';
    });
    function exitCurrentMode() {
        const mode = activeMode.value;
        switch (mode) {
            case 'scan-cleanup':
                return owners.exitCleanup();
            case 'crop':
                return owners.cancelCrop();
            case 'capture':
                return owners.cancelCapture();
            case 'text-review':
                return owners.exitReview();
            case 'annotation':
                return owners.changeTool('none');
            case 'search':
                return owners.exitSearch();
            case 'idle':
                return;
            default:
                return assertNever(mode);
        }
    }
    async function prepareSelection(kind: 'crop' | 'capture') {
        if (!owners.isCompact()) {
            return true;
        }
        if (owners.isLocked()) {
            return false;
        }
        if (kind !== 'crop') {
            owners.cancelCrop();
        }
        if (kind !== 'capture') {
            owners.cancelCapture();
        }
        owners.closeDrawers();
        return (await owners.changeTool('none')) !== false;
    }
    async function pickTool(tool: TAnnotationTool) {
        if (owners.isLocked()) {
            return;
        }
        if (owners.isCompact() && tool !== 'none' && tool !== 'select') {
            owners.exitReview();
        }
        owners.cancelCrop();
        owners.cancelCapture();
        if ((await owners.changeTool(tool)) !== false) {
            owners.closeDrawers();
        }
    }
    watch(owners.isLocked, (locked) => {
        if (!locked || !owners.isCompact()) {
            return;
        }
        owners.cancelCrop();
        owners.cancelCapture();
        owners.closeDrawers();
        void owners.changeTool('none');
    });
    return { activeMode, exitCurrentMode, prepareSelection, pickTool };
}
