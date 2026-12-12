import { describe, expect, it } from 'vitest';
import type { IAnnotationReply, INoteEntity, ITextMarkupEntity } from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import {
    asAnnotationId,
    buildTextMarkupSelectionPlan,
    semanticEntityFingerprint,
    semanticSnapshot,
    semanticSnapshotsEqual,
} from '@app/modules/pdf-viewer/engine/annotations/domain/annotationEntity';
import { requirePageIndex } from '@contracts/pageNumbers';
import { requireEpochMs } from '@contracts/timestamps';

const identity = (id: string, pdfRef?: string) => ({
    id: asAnnotationId(id),
    ...(pdfRef === undefined ? {} : { pdfRef }),
});

const rect = {
    left: 0.125,
    top: 0.25,
    width: 0.5,
    height: 0.125,
} as const;

function note(overrides: Partial<INoteEntity> = {}): INoteEntity {
    return {
        kind: 'note',
        identity: identity('note'),
        pageIndex: requirePageIndex(2),
        revision: 3,
        persistedRevision: 2,
        deleted: false,
        createdAt: requireEpochMs(1),
        modifiedAt: requireEpochMs(2),
        author: 'Author',
        contents: 'Contents',
        position: rect,
        color: '#00ff00',
        open: false,
        ...overrides,
    };
}

function textMarkup(overrides: Partial<ITextMarkupEntity> = {}): ITextMarkupEntity {
    return {
        kind: 'text-markup',
        identity: identity('text-markup'),
        pageIndex: requirePageIndex(2),
        revision: 3,
        persistedRevision: 2,
        deleted: false,
        createdAt: requireEpochMs(1),
        modifiedAt: requireEpochMs(2),
        author: 'Author',
        subtype: 'Highlight',
        contents: 'Contents',
        quadPoints: [rect],
        color: '#0000ff',
        opacity: 1,
        ...overrides,
    };
}

describe('annotation entity semantic equality', () => {
    it('excludes identity, revisions, dates and derived fields', () => {
        const replies: IAnnotationReply[] = [
            {
                objectNumber: 9,
                generationNumber: 0,
                contents: 'Reply',
                author: 'Other author',
                createdAt: requireEpochMs(10),
                modifiedAt: requireEpochMs(11),
            },
        ];
        const baseline = note({ replies });
        const reopened = note({
            identity: identity('reopened-note', '18R'),
            revision: 19,
            persistedRevision: 18,
            createdAt: requireEpochMs(100),
            modifiedAt: requireEpochMs(200),
            replies: [
                {
                    ...replies[0]!,
                    contents: 'A changed derived reply',
                },
            ],
        });
        expect(semanticEntityFingerprint(reopened)).toBe(semanticEntityFingerprint(baseline));

        const markup = textMarkup({ selectedText: 'selected document text' });
        expect(semanticEntityFingerprint(textMarkup({ selectedText: null }))).toBe(semanticEntityFingerprint(markup));
    });

    it('keeps page and deletion state in the in-app snapshot oracle', () => {
        const baseline = semanticSnapshot([note()]);
        expect(semanticSnapshotsEqual(baseline, semanticSnapshot([note({ pageIndex: requirePageIndex(3) })]))).toBe(false);
        expect(semanticSnapshotsEqual(baseline, semanticSnapshot([note({ deleted: true })]))).toBe(false);
        expect(
            semanticSnapshotsEqual(
                baseline,
                semanticSnapshot([
                    note({
                        identity: identity('note', '44R'),
                        revision: 99,
                        persistedRevision: 99,
                        createdAt: requireEpochMs(99),
                        modifiedAt: requireEpochMs(100),
                        replies: [],
                    }),
                ]),
            ),
        ).toBe(true);
    });
});

describe('highlight merging and geometry union', () => {
    it('preserves exact fixed-point discovery order for merged notes, canonical identity, and touching-edge separation', () => {
        // C2 overlaps created; C2 overlaps C3 (forward in pass 0) and C1 (backward -> pass 1);
        // C1 overlaps C0 (backward -> pass 2); C4 only touches C3 at x=0.50 so must stay separate.
        const c0 = textMarkup({
            identity: identity('hl-c0'),
            createdAt: requireEpochMs(50),
            contents: 'note-c0',
            quadPoints: [
                {
                    left: 0.0,
                    top: 0.1,
                    width: 0.12,
                    height: 0.02,
                },
            ],
        });
        const c1 = textMarkup({
            identity: identity('hl-c1'),
            createdAt: requireEpochMs(40),
            contents: 'note-c1',
            quadPoints: [
                {
                    left: 0.1,
                    top: 0.1,
                    width: 0.12,
                    height: 0.02,
                },
            ],
        });
        const c2 = textMarkup({
            identity: identity('hl-c2', '12R'),
            createdAt: requireEpochMs(10),
            contents: 'note-c2',
            quadPoints: [
                {
                    left: 0.2,
                    top: 0.1,
                    width: 0.15,
                    height: 0.02,
                },
            ],
        });
        const c3 = textMarkup({
            identity: identity('hl-c3'),
            createdAt: requireEpochMs(20),
            contents: 'note-c3',
            quadPoints: [
                {
                    left: 0.34,
                    top: 0.1,
                    width: 0.16,
                    height: 0.02,
                },
            ],
        });
        const c4Touching = textMarkup({
            identity: identity('hl-c4-touching'),
            createdAt: requireEpochMs(5),
            contents: 'note-touching',
            quadPoints: [
                {
                    left: 0.5,
                    top: 0.1,
                    width: 0.1,
                    height: 0.02,
                },
            ],
        });
        const created = textMarkup({
            identity: identity('hl-created'),
            createdAt: requireEpochMs(100),
            persistedRevision: -1,
            contents: 'note-created',
            quadPoints: [
                {
                    left: 0.25,
                    top: 0.1,
                    width: 0.05,
                    height: 0.02,
                },
            ],
        });

        const plan = buildTextMarkupSelectionPlan({
            created,
            overlapCandidates: [],
            entities: [c0, c1, c2, c3, c4Touching],
        });

        // Canonical identity is c2 (persisted via pdfRef + earliest createdAt).
        expect(plan.projection.created.identity).toEqual(c2.identity);
        // Exact pass-by-pass discovery order: c2 (pass 0) -> c3 (pass 0) -> c1 (pass 1) -> c0 (pass 2), then created.
        expect(plan.projection.created.contents).toBe('note-c2\n\nnote-c3\n\nnote-c1\n\nnote-c0\n\nnote-created');
        expect(plan.replacements.map((replacement) => replacement.after.identity.id)).toEqual([
            c2.identity.id,
            c3.identity.id,
            c1.identity.id,
            c0.identity.id,
        ]);
        // Merged geometry covers [0.0, 0.5] x [0.1, 0.12] as one clean non-overlapping quad.
        expect(plan.projection.created.quadPoints).toEqual([
            {
                left: 0,
                top: 0.1,
                width: 0.5,
                height: 0.02,
            },
        ]);
    });

    it('produces exact non-overlapping axis-aligned union quads for staggered multi-row overlaps', () => {
        const first = textMarkup({
            identity: identity('hl-a'),
            createdAt: requireEpochMs(1),
            quadPoints: [
                {
                    left: 0.1,
                    top: 0.2,
                    width: 0.3,
                    height: 0.1,
                },
            ],
        });
        const second = textMarkup({
            identity: identity('hl-b'),
            createdAt: requireEpochMs(2),
            quadPoints: [
                {
                    left: 0.2,
                    top: 0.25,
                    width: 0.3,
                    height: 0.1,
                },
            ],
        });
        const plan = buildTextMarkupSelectionPlan({
            created: second,
            overlapCandidates: [],
            entities: [first],
        });

        // X partitions: [0.1, 0.2] -> [0.2, 0.3], [0.2, 0.4] -> [0.2, 0.35], [0.4, 0.5] -> [0.25, 0.35].
        expect(plan.projection.created.quadPoints).toEqual([
            {
                left: 0.1,
                top: 0.2,
                width: 0.1,
                height: 0.1,
            },
            {
                left: 0.2,
                top: 0.2,
                width: 0.2,
                height: 0.15,
            },
            {
                left: 0.4,
                top: 0.25,
                width: 0.1,
                height: 0.1,
            },
        ]);
    });
});
