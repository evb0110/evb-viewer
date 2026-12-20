import type { IPdfPageLabelRange } from '@contracts/pdfPageLabels';
// @vitest-environment happy-dom
import type { IPdfDocument } from '@app/types/pdfDocument';
import { describe, expect, it, vi } from 'vitest';
import { effectScope, nextTick, ref } from 'vue';
import type { Ref } from 'vue';
import { usePageLabelState } from '@app/modules/pdf-viewer/runtime/composables/pdf/usePageLabelState';
import {
    recordPdfDocumentLoadedRevision,
    releasePdfDocumentOriginalAnnotations,
} from '@app/modules/pdf-viewer/engine/pdf-document-source/pdfDocumentLoadedRevision';
import { resolveVisiblePageLabelsDuringMetadataRefresh } from '@app/modules/pdf-viewer/engine/resolveVisiblePageLabelsDuringMetadataRefresh';
import { PAGE_LABEL_DENSE_READ_MAX_PAGES } from '@app/modules/document-viewer/pageLabels';
import { cast } from '@tests/helpers/cast';
import { requireDocumentRef } from '@contracts/documentRef';
import { requireDocumentRevisionToken } from '@contracts/documentRevision';

function createDeferred<T>() {
    let resolve!: (value: T) => void;
    const promise = new Promise<T>((resolvePromise) => {
        resolve = resolvePromise;
    });
    return {
        promise,
        resolve,
    };
}

function createPdfDocumentRef(numPages: number, getPageLabels: () => Promise<string[] | null>) {
    return cast<Ref<IPdfDocument | null>>(
        ref({
            numPages,
            getPageLabels,
        }),
    );
}

describe('usePageLabelState', () => {
    it('reads the inserted page when the old reader retires before the view presents its replacement', async () => {
        const pdfDocument = createPdfDocumentRef(200, async () => null);
        const revision = ref(requireDocumentRevisionToken('10'));
        const totalPages = ref(200);
        recordPdfDocumentLoadedRevision(pdfDocument.value!, revision.value);
        const state = usePageLabelState({
            pdfDocument,
            totalPages,
            markDirty: vi.fn(),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            documentRevisionToken: revision,
            readPageLabelRanges: async () => [{ startPage: 151, style: 'a', prefix: 'Appendix-', startNumber: 1 }],
        });
        await state.whenPageLabelsSettled();
        expect(state.pageLabels.value).toHaveLength(200);

        // A stale range read can retire the reader before the revision notification.
        // The view still presents those 200 pages while the new reader opens.
        await releasePdfDocumentOriginalAnnotations(pdfDocument.value!);
        revision.value = requireDocumentRevisionToken('11');
        await nextTick();
        await state.whenPageLabelsSettled();
        pdfDocument.value = createPdfDocumentRef(201, async () => null).value;
        recordPdfDocumentLoadedRevision(pdfDocument.value!, revision.value);
        totalPages.value = 201;
        await nextTick();
        await state.whenPageLabelsSettled();

        expect(state.pageLabelsResolved.value).toBe(true);
        expect(state.labelAt(201)).toBe('Appendix-yy');
        expect(state.pageLabels.value).toBeNull();
    });

    it('keeps accepted labels when the document arrives after the preserved revision scope ends', async () => {
        const pdfDocument = createPdfDocumentRef(1, async () => null);
        const revision = ref(requireDocumentRevisionToken('revision-1'));
        recordPdfDocumentLoadedRevision(pdfDocument.value!, revision.value);
        let preserving = false;
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(1),
            markDirty: vi.fn(),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            documentRevisionToken: revision,
            preservesSourceReload: () => preserving,
        });
        await state.syncPageLabelsFromDocument(pdfDocument.value);
        state.handlePageLabelRangesUpdate([
            {
                startPage: 1,
                style: 'D',
                prefix: 'Accepted-',
                startNumber: 1,
            },
        ]);
        preserving = true;
        revision.value = requireDocumentRevisionToken('revision-2');
        await nextTick();
        preserving = false;
        pdfDocument.value = createPdfDocumentRef(1, async () => null).value;
        recordPdfDocumentLoadedRevision(pdfDocument.value!, revision.value);
        await nextTick();
        await Promise.resolve();
        await Promise.resolve();
        expect(state.labelAt(1)).toBe('Accepted-1');
        expect(state.pageLabelsDirty.value).toBe(true);
    });

    it('keeps accepted ranges when an earlier catalog read finishes', async () => {
        const pending = createDeferred<string[] | null>();
        const pdfDocument = createPdfDocumentRef(1, () => pending.promise);
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(1),
            markDirty: vi.fn(),
        });
        const reading = state.syncPageLabelsFromDocument(pdfDocument.value);
        state.handlePageLabelRangesUpdate([
            {
                startPage: 1,
                style: 'D',
                prefix: 'Accepted-',
                startNumber: 1,
            },
        ]);
        expect(state.labelAt(1)).toBe('Accepted-1');
        pending.resolve(null);
        await reading;
        expect(state.labelAt(1)).toBe('Accepted-1');
        expect(state.pageLabelsDirty.value).toBe(true);
    });

    it.each([
        { ranges: [] },
        {
            ranges: [
                {
                    startPage: 1,
                    style: 'r' as const,
                    prefix: 'Accepted ',
                    startNumber: 1,
                },
            ],
        },
    ])('keeps recovered label edits over an in-flight base-byte read, including empty ranges', async ({ ranges }) => {
        const source = usePageLabelState({
            pdfDocument: ref(null),
            totalPages: ref(3),
            markDirty: vi.fn(),
        });
        // Both cases replace an existing label range, so [] means an accepted deletion.
        source.handlePageLabelRangesUpdate([
            {
                startPage: 1,
                style: 'D',
                prefix: 'Original ',
                startNumber: 1,
            },
        ]);
        source.handlePageLabelRangesUpdate(ranges);
        const recovery = source.captureRecovery();
        expect(recovery).toBeDefined();
        const pending = createDeferred<string[] | null>();
        const doc = createPdfDocumentRef(3, () => pending.promise);
        const restored = usePageLabelState({
            pdfDocument: doc,
            totalPages: ref(3),
            markDirty: vi.fn(),
        });
        const reading = restored.syncPageLabelsFromDocument(doc.value);
        restored.restoreRecovery(recovery!);
        pending.resolve(['Original 1', 'Original 2', 'Original 3']);
        await reading;
        expect(restored.readPageLabelWindow(1, 3)).toEqual(ranges.length ? ['Accepted i', 'Accepted ii', 'Accepted iii'] : ['1', '2', '3']);
        expect(restored.pageLabelsDirty.value).toBe(true);
        expect(restored.pageLabelsResolved.value).toBe(true);
        restored.markPageLabelsSaved();
        expect(restored.captureRecovery()).toBeUndefined();
    });

    it('hides incomplete labels while refreshed document metadata is unresolved', () => {
        expect(
            resolveVisiblePageLabelsDuringMetadataRefresh({
                pageLabels: ['i'],
                pageLabelsResolved: false,
                isSaving: false,
                totalPages: 3,
            }),
        ).toBeNull();
    });

    it('collapses implicit default labels to null when the document exposes numeric labels', async () => {
        const markDirty = vi.fn();
        const pdfDocument = createPdfDocumentRef(3, async () => ['1', '2', '3']);
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(3),
            markDirty,
        });

        await state.syncPageLabelsFromDocument(pdfDocument.value);

        expect(state.pageLabels.value).toBeNull();
        expect(state.pageLabelRanges.value).toEqual([
            {
                startPage: 1,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ]);
    });

    it('ignores label sync results from a document that has been replaced', async () => {
        const staleLabels = createDeferred<string[] | null>();
        const staleDocument = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels: vi.fn(() => staleLabels.promise),
        });
        const freshDocument = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels: vi.fn(async () => ['Cover', 'Body']),
        });
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(staleDocument));
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(2),
            markDirty: vi.fn(),
        });

        pdfDocument.value = freshDocument;
        await nextTick();
        await state.syncPageLabelsFromDocument(freshDocument);

        expect(state.pageLabels.value).toEqual(['Cover', 'Body']);

        staleLabels.resolve(['old-1', 'old-2']);
        await Promise.resolve();
        await Promise.resolve();

        expect(state.pageLabels.value).toEqual(['Cover', 'Body']);
    });

    it('keeps labels through a same-shape revision of the working copy and clears them for another document', async () => {
        const workingCopyPath = ref(requireDocumentRef('/tmp/work.pdf'));
        const firstDocument = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels: vi.fn(async () => ['i', '1']),
        });
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(firstDocument));
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(2),
            markDirty: vi.fn(),
            workingCopyPath,
        });
        await state.syncPageLabelsFromDocument(pdfDocument.value);

        const rotatedLabels = createDeferred<string[] | null>();
        const rotatedRevision = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels: vi.fn(() => rotatedLabels.promise),
        });
        pdfDocument.value = rotatedRevision;
        const rotatedSync = state.syncPageLabelsFromDocument(pdfDocument.value);

        expect(state.pageLabels.value).toEqual(['i', '1']);
        rotatedLabels.resolve(['i', '1']);
        await rotatedSync;

        const otherLabels = createDeferred<string[] | null>();
        const otherDocument = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels: vi.fn(() => otherLabels.promise),
        });
        workingCopyPath.value = requireDocumentRef('/tmp/other.pdf');
        pdfDocument.value = otherDocument;
        const otherSync = state.syncPageLabelsFromDocument(pdfDocument.value);

        expect(state.pageLabels.value).toBeNull();
        otherLabels.resolve(null);
        await otherSync;
    });

    it("keeps edited labels when another view's PDF.js document of the same revision takes over", async () => {
        const workingCopyPath = ref(requireDocumentRef('/tmp/work.pdf'));
        const documentRevisionToken = ref(requireDocumentRevisionToken('revision-1'));
        const createView = () =>
            cast<IPdfDocument>({
                numPages: 3,
                getPageLabels: vi.fn(async () => null),
            });
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(createView()));
        const onPageLabelsSynchronized = vi.fn();
        const onDocumentBytesChanged = vi.fn();
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(3),
            markDirty: vi.fn(),
            workingCopyPath,
            documentRevisionToken,
            onPageLabelsSynchronized,
            onDocumentBytesChanged,
        });
        await vi.waitFor(() => expect(onPageLabelsSynchronized).toHaveBeenCalledTimes(1));
        const edited: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
        ];
        state.handlePageLabelRangesUpdate(edited);

        // The user activates the other view: its document holds the same bytes.
        pdfDocument.value = createView();
        await nextTick();
        await Promise.resolve();

        expect(state.pageLabelsDirty.value).toBe(true);
        expect(state.pageLabelRanges.value).toEqual(edited);
        expect(state.pageLabels.value).toEqual(['i', 'ii', 'iii']);
        expect(onDocumentBytesChanged).toHaveBeenCalledTimes(1);

        // A new revision is new bytes, read again.
        documentRevisionToken.value = requireDocumentRevisionToken('revision-2');
        pdfDocument.value = createView();
        await vi.waitFor(() => expect(onPageLabelsSynchronized).toHaveBeenCalledTimes(2));
        expect(state.pageLabelsDirty.value).toBe(false);
        expect(onDocumentBytesChanged).toHaveBeenCalledTimes(2);
    });

    it('keeps edited labels while the view in use has not loaded its PDF.js document yet', async () => {
        const documentRevisionToken = ref(requireDocumentRevisionToken('revision-1'));
        const pdfDocument = cast<Ref<IPdfDocument | null>>(
            ref(
                cast<IPdfDocument>({
                    numPages: 3,
                    getPageLabels: vi.fn(async () => null),
                }),
            ),
        );
        const onPageLabelsSynchronized = vi.fn();
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(3),
            markDirty: vi.fn(),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            documentRevisionToken,
            onPageLabelsSynchronized,
        });
        await vi.waitFor(() => expect(onPageLabelsSynchronized).toHaveBeenCalledTimes(1));
        const edited: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: 'R',
                prefix: '',
                startNumber: 1,
            },
        ];
        state.handlePageLabelRangesUpdate(edited);

        // A new split view, or a remounting one, is in use before its document loads.
        pdfDocument.value = null;
        await nextTick();
        await Promise.resolve();
        pdfDocument.value = cast<IPdfDocument>({
            numPages: 3,
            getPageLabels: vi.fn(async () => null),
        });
        await nextTick();
        await Promise.resolve();

        expect(state.pageLabelsDirty.value).toBe(true);
        expect(state.pageLabelRanges.value).toEqual(edited);
        expect(onPageLabelsSynchronized).toHaveBeenCalledTimes(1);
    });

    it('keeps labels edited after a save that rewrote the working copy under both views', async () => {
        const documentRevisionToken = ref(requireDocumentRevisionToken('revision-1'));
        const createView = () => {
            const view = cast<IPdfDocument>({
                numPages: 3,
                getPageLabels: vi.fn(async () => null),
            });
            recordPdfDocumentLoadedRevision(view, 'revision-1');
            return view;
        };
        const leftView = createView();
        const rightView = createView();
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(leftView));
        const onPageLabelsSynchronized = vi.fn();
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(3),
            markDirty: vi.fn(),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            documentRevisionToken,
            onPageLabelsSynchronized,
        });
        await vi.waitFor(() => expect(onPageLabelsSynchronized).toHaveBeenCalledTimes(1));
        state.handlePageLabelRangesUpdate([
            {
                startPage: 1,
                style: 'R',
                prefix: '',
                startNumber: 1,
            },
        ]);

        // Save writes the labels into revision 2 in place; neither view reloads.
        documentRevisionToken.value = requireDocumentRevisionToken('revision-2');
        state.markPageLabelsSaved();
        const editedAfterSave: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: 'r',
                prefix: 'x-',
                startNumber: 1,
            },
        ];
        state.handlePageLabelRangesUpdate(editedAfterSave);

        pdfDocument.value = rightView;
        await nextTick();
        await Promise.resolve();

        expect(state.pageLabelsDirty.value).toBe(true);
        expect(state.pageLabelRanges.value).toEqual(editedAfterSave);
        expect(onPageLabelsSynchronized).toHaveBeenCalledTimes(1);
        expect(rightView.getPageLabels).not.toHaveBeenCalled();
    });

    it('reads labels again from another view when the read of the same revision failed', async () => {
        const failingView = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels: vi.fn(async () => {
                throw new Error('bad labels');
            }),
        });
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(failingView));
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(2),
            markDirty: vi.fn(),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            documentRevisionToken: ref(requireDocumentRevisionToken('revision-1')),
        });
        await vi.waitFor(() => expect(failingView.getPageLabels).toHaveBeenCalled());
        await Promise.resolve();
        expect(state.pageLabelsResolved.value).toBe(false);

        pdfDocument.value = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels: vi.fn(async () => ['Cover', 'Body']),
        });

        await vi.waitFor(() => expect(state.pageLabelsResolved.value).toBe(true));
        expect(state.pageLabels.value).toEqual(['Cover', 'Body']);
    });

    it('keeps a failed compact catalog read unresolved instead of adopting absent labels', async () => {
        const pdfDocument = createPdfDocumentRef(1, async () => null);
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(1),
            workingCopyPath: ref(requireDocumentRef('/tmp/imported.pdf')),
            markDirty: vi.fn(),
            readPageLabelRanges: async () => {
                throw new Error('Catalog could not be read');
            },
        });
        await state.syncPageLabelsFromDocument(pdfDocument.value);
        expect(state.pageLabelsResolved.value).toBe(false);
    });

    it('repairs missing visible labels when the canonical ranges are unchanged', () => {
        const onPageLabelsDirty = vi.fn();
        const state = usePageLabelState({
            pdfDocument: cast<Ref<IPdfDocument | null>>(ref(null)),
            totalPages: ref(4),
            markDirty: vi.fn(),
            onPageLabelsDirty,
        });
        const ranges: IPdfPageLabelRange[] = [
            {
                startPage: 1,
                style: null,
                prefix: 'Cover',
                startNumber: 1,
            },
            {
                startPage: 2,
                style: 'D',
                prefix: '',
                startNumber: 1,
            },
        ];

        state.handlePageLabelRangesUpdate(ranges);
        state.markPageLabelsSaved();
        state.pageLabels.value = null;
        onPageLabelsDirty.mockClear();

        state.handlePageLabelRangesUpdate(ranges);

        expect(state.pageLabels.value).toEqual(['Cover', '1', '2', '3']);
        expect(state.pageLabelsDirty.value).toBe(false);
        expect(onPageLabelsDirty).not.toHaveBeenCalled();
    });

    it('preserves labels while a loaded document is transiently unavailable', async () => {
        const state = usePageLabelState({
            pdfDocument: cast<Ref<IPdfDocument | null>>(ref(null)),
            totalPages: ref(3),
            markDirty: vi.fn(),
        });

        state.handlePageLabelRangesUpdate([
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
        ]);
        await state.syncPageLabelsFromDocument(null);

        expect(state.pageLabels.value).toEqual(['i', 'ii', 'iii']);
        expect(state.pageLabelRanges.value).toEqual([
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
        ]);
        expect(state.pageLabelsDirty.value).toBe(false);
    });

    it('keeps dense PDF.js label reads unresolved without allocating a label array', async () => {
        const totalPages = PAGE_LABEL_DENSE_READ_MAX_PAGES + 1;
        const getPageLabels = vi.fn(async () => {
            throw new Error('xlarge PDF.js label reads must stay bounded');
        });
        const pdfDocument = createPdfDocumentRef(totalPages, getPageLabels);
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(totalPages),
            markDirty: vi.fn(),
        });

        await state.syncPageLabelsFromDocument(pdfDocument.value);

        expect(getPageLabels).not.toHaveBeenCalled();
        expect(state.pageLabels.value).toBeNull();
        expect(state.pageLabelRanges.value).toEqual([]);
        expect(state.pageLabelsResolved.value).toBe(false);
        expect(state.labelAt(1)).toBe('1');
        expect(state.labelAt(totalPages)).toBe(String(totalPages));
        expect(state.readPageLabelWindow(totalPages - 1)).toEqual([String(totalPages - 1), String(totalPages)]);
    });

    it('uses compact catalog ranges when PDF.js cannot read dense labels', async () => {
        const totalPages = PAGE_LABEL_DENSE_READ_MAX_PAGES + 1;
        const readPageLabelRanges = vi.fn(async (): Promise<IPdfPageLabelRange[]> => [
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: totalPages,
                style: 'D',
                prefix: 'Appendix ',
                startNumber: 1,
            },
        ]);
        const pdfDocument = createPdfDocumentRef(
            totalPages,
            vi.fn(async () => {
                throw new Error('dense PDF.js page-label reads must stay skipped');
            }),
        );
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(totalPages),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            markDirty: vi.fn(),
            readPageLabelRanges,
        });

        await state.syncPageLabelsFromDocument(pdfDocument.value);

        expect(readPageLabelRanges).toHaveBeenCalled();
        expect(state.pageLabelsResolved.value).toBe(true);
        expect(state.pageLabelRanges.value).toEqual([
            {
                startPage: 1,
                style: 'r',
                prefix: '',
                startNumber: 1,
            },
            {
                startPage: totalPages,
                style: 'D',
                prefix: 'Appendix ',
                startNumber: 1,
            },
        ]);
        expect(state.labelAt(1)).toBe('i');
        expect(state.labelAt(totalPages)).toBe('Appendix 1');
    });

    it('keeps the last successful labels unresolved after a transient read failure', async () => {
        let shouldFail = false;
        const pdfDocument = createPdfDocumentRef(2, async () => {
            if (shouldFail) {
                throw new Error('temporary label read failure');
            }
            return ['Cover', 'Body'];
        });
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(2),
            markDirty: vi.fn(),
        });

        await state.syncPageLabelsFromDocument(pdfDocument.value);
        shouldFail = true;
        await state.syncPageLabelsFromDocument(pdfDocument.value);

        expect(state.pageLabels.value).toEqual(['Cover', 'Body']);
        expect(state.pageLabelsResolved.value).toBe(false);
    });

    it('keeps invalid label results unresolved', async () => {
        const pdfDocument = createPdfDocumentRef(2, async () => ['only one label']);
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(2),
            markDirty: vi.fn(),
        });

        await state.syncPageLabelsFromDocument(pdfDocument.value);

        expect(state.pageLabels.value).toBeNull();
        expect(state.pageLabelRanges.value).toEqual([]);
        expect(state.pageLabelsResolved.value).toBe(false);
    });

    it('updates an xlarge model by ranges without creating a labels array', () => {
        const totalPages = 1_000_000;
        const state = usePageLabelState({
            pdfDocument: cast<Ref<IPdfDocument | null>>(ref(null)),
            totalPages: ref(totalPages),
            markDirty: vi.fn(),
        });

        state.handlePageLabelRangesUpdate([
            {
                startPage: 400_000,
                style: 'D',
                prefix: 'Section ',
                startNumber: 1,
            },
        ]);

        expect(state.pageLabels.value).toBeNull();
        expect(state.labelAt(399_999)).toBe('399999');
        expect(state.labelAt(400_000)).toBe('Section 1');
        expect(state.labelAt(totalPages)).toBe('Section 600001');
        expect(state.readPageLabelWindow(399_999, 400_002)).toEqual(['399999', 'Section 1', 'Section 2', 'Section 3']);
    });

    it.each([PAGE_LABEL_DENSE_READ_MAX_PAGES, PAGE_LABEL_DENSE_READ_MAX_PAGES + 1])(
        'reads compact ranges on pathless %i-page documents with zero dense query or array',
        async (totalPages) => {
            const getPageLabels = vi.fn(async () => {
                throw new Error('dense getPageLabels must never run when getPageLabelRanges exists');
            });
            const getPageLabelRanges = vi.fn(async (): Promise<IPdfPageLabelRange[]> => [
                { startPage: 1, style: 'r', prefix: '', startNumber: 1 },
                { startPage: totalPages, style: 'D', prefix: 'Appendix ', startNumber: 1 },
            ]);
            const pdfDocument = cast<Ref<IPdfDocument | null>>(
                ref({
                    numPages: totalPages,
                    getPageLabels,
                    getPageLabelRanges,
                }),
            );
            const state = usePageLabelState({
                pdfDocument,
                totalPages: ref(totalPages),
                markDirty: vi.fn(),
            });

            await state.whenPageLabelsSettled();

            expect(getPageLabelRanges).toHaveBeenCalledOnce();
            expect(getPageLabels).not.toHaveBeenCalled();
            expect(state.pageLabelsResolved.value).toBe(true);
            expect(state.pageLabels.value).toBeNull();
            expect(state.labelAt(1)).toBe('i');
            expect(state.labelAt(2)).toBe('ii');
            expect(state.labelAt(totalPages)).toBe('Appendix 1');
            expect(state.readPageLabelWindow(totalPages - 1, totalPages)).toEqual([state.labelAt(totalPages - 1), 'Appendix 1']);
        },
    );

    it('preserves authored literal i/ii ranges, explicit empty literals, absent/empty trees, and late-range decimal fallback', async () => {
        // Two authored literal labels "i", "ii" stay two literal ranges instead of collapsing into Roman.
        const literalsDoc = cast<Ref<IPdfDocument | null>>(
            ref({
                numPages: 2,
                getPageLabels: vi.fn(async () => {
                    throw new Error('dense read must not run');
                }),
                getPageLabelRanges: vi.fn(async (): Promise<IPdfPageLabelRange[]> => [
                    { startPage: 1, style: null, prefix: 'i', startNumber: 1 },
                    { startPage: 2, style: null, prefix: 'ii', startNumber: 1 },
                ]),
            }),
        );
        const literalsState = usePageLabelState({
            pdfDocument: literalsDoc,
            totalPages: ref(2),
            markDirty: vi.fn(),
        });
        await literalsState.whenPageLabelsSettled();
        expect(literalsState.pageLabelsResolved.value).toBe(true);
        expect(literalsState.pageLabelRanges.value).toEqual([
            { startPage: 1, style: null, prefix: 'i', startNumber: 1 },
            { startPage: 2, style: null, prefix: 'ii', startNumber: 1 },
        ]);
        expect(literalsState.pageLabels.value).toEqual(['i', 'ii']);

        // Explicit empty literal at page 1 stays blank, while a gap before a late first range uses decimal fallback.
        const emptyLiteralDoc = cast<Ref<IPdfDocument | null>>(
            ref({
                numPages: 2,
                getPageLabels: vi.fn(async () => null),
                getPageLabelRanges: vi.fn(async (): Promise<IPdfPageLabelRange[]> => [
                    { startPage: 1, style: null, prefix: '', startNumber: 1 },
                    { startPage: 2, style: 'D', prefix: '', startNumber: 1 },
                ]),
            }),
        );
        const emptyLiteralState = usePageLabelState({
            pdfDocument: emptyLiteralDoc,
            totalPages: ref(2),
            markDirty: vi.fn(),
        });
        await emptyLiteralState.whenPageLabelsSettled();
        expect(emptyLiteralState.labelAt(1)).toBe('');
        expect(emptyLiteralState.labelAt(2)).toBe('1');
        expect(emptyLiteralState.pageLabels.value).toEqual(['', '1']);

        // Late first range: compact path normalizes pages 1-2 to workspace-standard decimal 1, 2
        // (intentional difference from the legacy dense path which could emit blanks before a late range).
        const lateRangeDoc = cast<Ref<IPdfDocument | null>>(
            ref({
                numPages: 4,
                getPageLabels: vi.fn(async () => null),
                getPageLabelRanges: vi.fn(async (): Promise<IPdfPageLabelRange[]> => [
                    { startPage: 3, style: 'r', prefix: '', startNumber: 1 },
                ]),
            }),
        );
        const lateRangeState = usePageLabelState({
            pdfDocument: lateRangeDoc,
            totalPages: ref(4),
            markDirty: vi.fn(),
        });
        await lateRangeState.whenPageLabelsSettled();
        expect(lateRangeState.pageLabelRanges.value).toEqual([
            { startPage: 1, style: 'D', prefix: '', startNumber: 1 },
            { startPage: 3, style: 'r', prefix: '', startNumber: 1 },
        ]);
        expect(lateRangeState.pageLabels.value).toEqual(['1', '2', 'i', 'ii']);

        // Absent (null) and empty ([]) both succeed with implicit decimal default and null compatibility array.
        for (const compactResult of [null, []] as const) {
            const doc = cast<Ref<IPdfDocument | null>>(
                ref({
                    numPages: 3,
                    getPageLabels: vi.fn(async () => {
                        throw new Error('dense read must not run');
                    }),
                    getPageLabelRanges: vi.fn(async () => (compactResult ? [...compactResult] : null)),
                }),
            );
            const state = usePageLabelState({
                pdfDocument: doc,
                totalPages: ref(3),
                markDirty: vi.fn(),
            });
            await state.whenPageLabelsSettled();
            expect(state.pageLabelsResolved.value).toBe(true);
            expect(state.pageLabels.value).toBeNull();
            expect(state.pageLabelRanges.value).toEqual([{ startPage: 1, style: 'D', prefix: '', startNumber: 1 }]);
        }
    });

    it('keeps failed or unsupported compact pathless reads unresolved and retryable without falling back to dense', async () => {
        const getPageLabels = vi.fn(async () => ['1', '2']);
        const failingDoc = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels,
            getPageLabelRanges: vi.fn(async () => {
                throw new Error('Unable to read PDF page label ranges');
            }),
        });
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(failingDoc));
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(2),
            markDirty: vi.fn(),
        });
        await state.whenPageLabelsSettled();
        expect(state.pageLabelsResolved.value).toBe(false);
        expect(getPageLabels).not.toHaveBeenCalled();

        // Retry with a healthy view resolves cleanly.
        pdfDocument.value = cast<IPdfDocument>({
            numPages: 2,
            getPageLabels,
            getPageLabelRanges: vi.fn(async () => [{ startPage: 1, style: 'A', prefix: 'Sec-', startNumber: 1 }]),
        });
        await vi.waitFor(() => expect(state.pageLabelsResolved.value).toBe(true));
        expect(state.pageLabels.value).toEqual(['Sec-A', 'Sec-B']);
        expect(getPageLabels).not.toHaveBeenCalled();
    });

    it('preserves working-copy readPageLabelRanges authority over document getPageLabelRanges', async () => {
        const readPageLabelRanges = vi.fn(async (): Promise<IPdfPageLabelRange[]> => [
            { startPage: 1, style: 'R', prefix: 'WC-', startNumber: 1 },
        ]);
        const getPageLabelRanges = vi.fn(async () => {
            throw new Error('working-copy reader must take precedence');
        });
        const pdfDocument = cast<Ref<IPdfDocument | null>>(
            ref({
                numPages: 2,
                getPageLabels: vi.fn(async () => null),
                getPageLabelRanges,
            }),
        );
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(2),
            workingCopyPath: ref(requireDocumentRef('/tmp/work.pdf')),
            readPageLabelRanges,
            markDirty: vi.fn(),
        });
        await state.whenPageLabelsSettled();
        expect(readPageLabelRanges).toHaveBeenCalledOnce();
        expect(getPageLabelRanges).not.toHaveBeenCalled();
        expect(state.pageLabels.value).toEqual(['WC-I', 'WC-II']);
    });

    it('drops stale compact pathless reads after revision replacement and preserves linked-view edits', async () => {
        const firstRead = createDeferred<IPdfPageLabelRange[] | null>();
        const firstDoc = cast<IPdfDocument>({
            numPages: 3,
            getPageLabels: vi.fn(async () => null),
            getPageLabelRanges: vi.fn(() => firstRead.promise),
        });
        const secondDoc = cast<IPdfDocument>({
            numPages: 3,
            getPageLabels: vi.fn(async () => null),
            getPageLabelRanges: vi.fn(async () => [{ startPage: 1, style: 'r', prefix: 'Rev2-', startNumber: 1 }]),
        });
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(firstDoc));
        const state = usePageLabelState({
            pdfDocument,
            totalPages: ref(3),
            markDirty: vi.fn(),
        });

        pdfDocument.value = secondDoc;
        await vi.waitFor(() => expect(state.pageLabelsResolved.value).toBe(true));
        expect(state.pageLabels.value).toEqual(['Rev2-i', 'Rev2-ii', 'Rev2-iii']);

        // Late resolution from the replaced document must be ignored.
        firstRead.resolve([{ startPage: 1, style: 'A', prefix: 'Stale-', startNumber: 1 }]);
        await Promise.resolve();
        await Promise.resolve();
        expect(state.pageLabels.value).toEqual(['Rev2-i', 'Rev2-ii', 'Rev2-iii']);

        // Edit, save, and reopen round-trip.
        const edited: IPdfPageLabelRange[] = [{ startPage: 1, style: 'D', prefix: 'Saved-', startNumber: 10 }];
        state.handlePageLabelRangesUpdate(edited);
        expect(state.pageLabelsDirty.value).toBe(true);
        state.markPageLabelsSaved(edited);
        expect(state.pageLabelsDirty.value).toBe(false);
        expect(state.pageLabels.value).toEqual(['Saved-10', 'Saved-11', 'Saved-12']);
    });

    it('cancels in-flight compact reads on scope dispose and shares compact reads across two linked views', async () => {
        // Dispose cancels an in-flight compact read without updating state.
        const pending = createDeferred<IPdfPageLabelRange[] | null>();
        const scope = effectScope();
        const disposedState = scope.run(() =>
            usePageLabelState({
                pdfDocument: cast<Ref<IPdfDocument | null>>(
                    ref({
                        numPages: 2,
                        getPageLabels: vi.fn(async () => null),
                        getPageLabelRanges: vi.fn(() => pending.promise),
                    }),
                ),
                totalPages: ref(2),
                markDirty: vi.fn(),
            }),
        )!;
        scope.stop();
        pending.resolve([{ startPage: 1, style: 'r', prefix: 'Late-', startNumber: 1 }]);
        await Promise.resolve();
        await Promise.resolve();
        expect(disposedState.pageLabelRanges.value).toEqual([]);
        expect(disposedState.pageLabelsResolved.value).toBe(false);

        // Two linked views on the same revision share compact ranges without re-reading on view switch.
        const revision = ref(requireDocumentRevisionToken('rev-linked-1'));
        const workingCopyPath = ref(requireDocumentRef('/tmp/linked.pdf'));
        const makeView = (ranges: IPdfPageLabelRange[]) => {
            const view = cast<IPdfDocument>({
                numPages: 3,
                getPageLabels: vi.fn(async () => {
                    throw new Error('dense read must not run');
                }),
                getPageLabelRanges: vi.fn(async () => ranges),
            });
            recordPdfDocumentLoadedRevision(view, revision.value);
            return view;
        };
        const leftView = makeView([
            { startPage: 1, style: null, prefix: 'i', startNumber: 1 },
            { startPage: 2, style: null, prefix: 'ii', startNumber: 1 },
            { startPage: 3, style: 'D', prefix: '', startNumber: 1 },
        ]);
        const rightView = makeView([]);
        const pdfDocument = cast<Ref<IPdfDocument | null>>(ref(leftView));
        const linkedState = usePageLabelState({
            pdfDocument,
            totalPages: ref(3),
            workingCopyPath,
            documentRevisionToken: revision,
            markDirty: vi.fn(),
        });
        await linkedState.whenPageLabelsSettled();
        expect(leftView.getPageLabelRanges).toHaveBeenCalledOnce();
        expect(linkedState.pageLabelRanges.value).toEqual([
            { startPage: 1, style: null, prefix: 'i', startNumber: 1 },
            { startPage: 2, style: null, prefix: 'ii', startNumber: 1 },
            { startPage: 3, style: 'D', prefix: '', startNumber: 1 },
        ]);

        // Switching to the linked second view of the same revision keeps labels and skips redundant read.
        pdfDocument.value = rightView;
        await nextTick();
        await Promise.resolve();
        expect(rightView.getPageLabelRanges).not.toHaveBeenCalled();
        expect(linkedState.labelAt(1)).toBe('i');
        expect(linkedState.labelAt(3)).toBe('1');
    });
});
