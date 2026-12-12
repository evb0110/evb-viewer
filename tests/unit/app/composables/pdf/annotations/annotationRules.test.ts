import { describe, expect, it } from 'vitest';
import { compareAnnotationCommentSummaries } from '@app/utils/pdfAnnotationComments';
import { isNoteEligible } from '@app/modules/pdf-viewer/engine/annotations/annotationRules';
import type { IAnnotationCommentSummary } from '@app/types/annotations';
import { requireEpochMs } from '@contracts/timestamps';
import { requirePageNumber } from '@contracts/pageNumbers';

function createComment(overrides: Partial<IAnnotationCommentSummary> = {}): IAnnotationCommentSummary {
    return {
        id: 'id',
        stableKey: 'ann:0:key',
        pageIndex: 0,
        pageNumber: requirePageNumber(1),
        text: '',
        author: null,
        modifiedAt: null,
        color: null,
        uid: null,
        annotationId: null,
        source: 'pdf',
        ...overrides,
    };
}

describe('isNoteEligible', () => {
    it('returns false for non-note subtypes when no other signals are provided', () => {
        expect(isNoteEligible('ink')).toBe(false);
        expect(isNoteEligible(null)).toBe(false);
        expect(isNoteEligible(undefined)).toBe(false);
    });

    it('returns true for an empty text-markup regardless of source or text', () => {
        expect(isNoteEligible('highlight', false, 'editor')).toBe(true);
        expect(isNoteEligible('highlight', false, 'pdf')).toBe(true);
        expect(isNoteEligible('highlight', false, 'editor', '   ')).toBe(true);
        expect(isNoteEligible('highlight', false, 'pdf', '   ')).toBe(true);
        expect(isNoteEligible('underline', false, 'editor', '   ')).toBe(true);
        expect(isNoteEligible('underline', false, 'pdf', '   ')).toBe(true);
        expect(isNoteEligible('strikeout', false, 'editor', '   ')).toBe(true);
        expect(isNoteEligible('strikeout', false, 'pdf', '   ')).toBe(true);
        expect(isNoteEligible('squiggly', false, 'editor', '   ')).toBe(true);
        expect(isNoteEligible('squiggly', false, 'pdf', '   ')).toBe(true);
    });
});

describe('compareAnnotationCommentSummaries', () => {
    it('orders by creation time before source-local sort indexes', () => {
        const older = createComment({
            pageIndex: 1,
            sortIndex: 5,
            createdAt: requireEpochMs(100),
            modifiedAt: requireEpochMs(100),
        });
        const newer = createComment({
            pageIndex: 1,
            sortIndex: 1,
            createdAt: requireEpochMs(200),
            modifiedAt: requireEpochMs(200),
        });
        expect(compareAnnotationCommentSummaries(older, newer)).toBeLessThan(0);
    });

    it('does not reorder undated annotations by edit time', () => {
        const left = createComment({
            pageIndex: 0,
            sortIndex: 1,
            modifiedAt: requireEpochMs(100),
        });
        const right = createComment({
            pageIndex: 0,
            sortIndex: 0,
            modifiedAt: requireEpochMs(200),
        });
        expect(compareAnnotationCommentSummaries(left, right)).toBeGreaterThan(0);
    });

    it('keeps creation order stable when a note is edited later', () => {
        const createdFirstEditedLater = createComment({
            pageIndex: 0,
            createdAt: requireEpochMs(100),
            modifiedAt: requireEpochMs(1_000),
        });
        const createdSecond = createComment({
            pageIndex: 0,
            stableKey: 'ann:0:second',
            createdAt: requireEpochMs(200),
            modifiedAt: requireEpochMs(200),
        });

        expect(compareAnnotationCommentSummaries(createdFirstEditedLater, createdSecond)).toBeLessThan(0);
    });

    it('keeps undated legacy annotations before dated additions on the same page', () => {
        const legacy = createComment({
            pageIndex: 0,
            sortIndex: 10,
        });
        const addedLater = createComment({
            pageIndex: 0,
            sortIndex: 0,
            createdAt: requireEpochMs(200),
            modifiedAt: requireEpochMs(200),
        });
        expect(compareAnnotationCommentSummaries(legacy, addedLater)).toBeLessThan(0);
    });
});
