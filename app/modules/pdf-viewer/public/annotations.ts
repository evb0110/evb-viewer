export {
    createPdfDocumentAnnotations,
    pdfDocumentAnnotationsKey,
    type TPdfDocumentAnnotations,
} from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
export { annotationIdForSummary } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationSummaryIdentity';
export { asAnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
export type { AnnotationId } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
export {
    captureCanonicalAnnotationRecovery,
    isAnnotationRecoveryWritten,
    restoreCanonicalAnnotationRecovery,
    validateCanonicalAnnotationRecovery,
    AnnotationRecoveryAdmissionError,
    CANONICAL_ANNOTATION_RECOVERY_VERSION,
} from '@app/modules/pdf-viewer/annotations/domain/annotationRecovery';
export type { IAnnotationRecoveryDraft, ICanonicalAnnotationRecovery } from '@app/modules/pdf-viewer/annotations/domain/annotationRecovery';
export { isAuthoringAnnotationTool, isNoteEligibleComment } from '@app/modules/pdf-viewer/engine/annotations/annotationRules';
