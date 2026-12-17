export { type TMemoryPressureLevel } from '@app/utils/viewerResidencyPolicy';
export { resolveWorkspaceMemoryBudget } from '@app/modules/document-viewer/runtime/workspaceMemoryBudget';
export {
    RGBA_BYTES_PER_PIXEL,
    workspaceSurfaceBudgetController,
    type IWorkspaceSurfaceBudgetController,
    type IWorkspaceSurfaceLease,
    type IWorkspaceSurfaceBudgetSnapshot,
} from '@app/modules/document-viewer/runtime/workspaceSurfaceBudgetController';
