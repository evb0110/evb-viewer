import * as v from 'valibot';

export const PDF_APPEND_ADMISSION_REPAIR_KINDS = ['xref', 'page-tree'] as const;
export type TPdfAppendAdmissionRepairKind = (typeof PDF_APPEND_ADMISSION_REPAIR_KINDS)[number];

/**
 * `evb-pdf-page-ops append-admission` stdout. `repairable` damage keeps the
 * append loaders from extending the base and either a plain qpdf rewrite
 * (`xref`) or native page-tree repair (`page-tree`) removes it; `limited` is a
 * resource ceiling a rewrite would not change; `unverified` is a base too large
 * for its loader ceilings to be checked at open, which only a save settles.
 */
export const PDF_APPEND_ADMISSION_SCHEMA = v.variant('verdict', [
    v.object({
        verdict: v.literal('appendable'),
        reason: v.null(),
    }),
    v.object({
        verdict: v.literal('repairable'),
        repairKind: v.picklist(PDF_APPEND_ADMISSION_REPAIR_KINDS),
        reason: v.string(),
    }),
    v.object({
        verdict: v.picklist(['limited', 'unverified']),
        reason: v.string(),
    }),
]);

export type TPdfAppendAdmission = v.InferOutput<typeof PDF_APPEND_ADMISSION_SCHEMA>;
