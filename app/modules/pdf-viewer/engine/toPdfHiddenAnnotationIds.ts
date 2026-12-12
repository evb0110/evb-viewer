import { normalizePdfAnnotationId } from '@app/utils/pdfAnnotationRefs';

/** Page and thumbnail rasters skip the same compact references painted by the editor overlay. */
export function toPdfHiddenAnnotationIds(ids: ReadonlySet<string> | undefined) {
    const hidden = new Set<string>();
    ids?.forEach((id) => {
        const normalized = normalizePdfAnnotationId(id);
        if (normalized) {
            hidden.add(normalized);
        }
    });
    return hidden.size > 0 ? hidden : undefined;
}
