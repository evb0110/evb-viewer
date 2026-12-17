import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { effectScope, computed, ref, nextTick } from 'vue';
import { useWorkspaceAnnotationSession } from '@app/modules/workspace-shell/composables/useWorkspaceAnnotationSession';
import { ANNOTATION_NOTE_SAVE_DEBOUNCE_MS } from '@app/constants/timeouts';
import { requireEpochMs } from '@contracts/timestamps';
import { asAnnotationId } from '@app/modules/pdf-viewer/public/annotations';
import { createPdfDocumentAnnotations } from '@app/modules/pdf-viewer/runtime/sessions/createPdfDocumentAnnotations';
import { requireDocumentRef } from '@contracts/documentRef';
import { requirePageIndex } from '@contracts/pageNumbers';
import { createComment, createHarness } from '@tests/unit/app/modules/workspace-shell/composables/useAnnotationNoteWindowsTestFixtures';

vi.mock('@app/composables/useFailureToast', () => ({ useFailureToast: () => ({ presentNoticeToast: vi.fn() }) }));

describe('useAnnotationNoteWindows', () => {
    it('keeps a recovered note draft until its canonical comment projection arrives', async () => {
        const { deps, windows } = createHarness();
        const comment = deps.annotationComments.value[0]!;
        deps.annotationComments.value = [];

        windows.restoreAnnotationNoteDraft({
            annotationId: asAnnotationId(comment.appAnnotationId!),
            kind: 'note',
            canonicalRevision: 0,
            text: 'Recovered note',
            generation: 4,
        });

        expect(windows.findAnnotationNoteWindow(comment.appAnnotationId!)).toBeNull();
        deps.annotationComments.value = [comment];
        await nextTick();

        expect(windows.findAnnotationNoteWindow(comment.appAnnotationId!)).toMatchObject({
            draftText: 'Recovered note',
            dirty: true,
        });
    });

    it('captures only completed dirty note drafts with an independent generation', () => {
        const { windows } = createHarness();

        windows.handleOpenAnnotationNote(createComment());
        windows.updateAnnotationNoteText('ann:0:note-1:0', 'Typed note');

        expect(windows.captureAnnotationNoteDrafts(() => 7)).toEqual([
            {
                annotationId: 'ann:0:note-1:0',
                kind: 'note',
                canonicalRevision: 7,
                text: 'Typed note',
                generation: 1,
            },
        ]);

        windows.updateAnnotationNoteText('ann:0:note-1:0', 'Typed note again');
        expect(windows.captureAnnotationNoteDrafts(() => 7)[0]?.generation).toBe(2);
    });

    it('keeps a note dirty when the draft changes during an asynchronous save', async () => {
        const { deps, windows } = createHarness(
            createComment({
                source: 'pdf',
                annotationName: null,
            }),
        );
        let resolveUpdate!: (updated: boolean) => void;
        deps.updateAnnotationCommentInViewer.mockImplementation(
            () =>
                new Promise<boolean>((resolve) => {
                    resolveUpdate = resolve;
                }) as never,
        );
        windows.handleOpenAnnotationNote(deps.annotationComments.value[0]!);
        const note = windows.findAnnotationNoteWindow('ann:0:note-1:0');
        expect(note).not.toBeNull();
        if (!note) {
            return;
        }
        windows.updateAnnotationNoteText(note.annotationId, 'Submitted text');

        const saved = windows.persistAnnotationNote(note.annotationId);
        expect(saved).toBeInstanceOf(Promise);
        windows.updateAnnotationNoteText(note.annotationId, 'Edited while saving');
        resolveUpdate(true);

        await expect(saved).resolves.toBe(false);
        expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledWith('ann:0:note-1:0', 'Submitted text');
        const metadata = windows.findAnnotationNoteWindow('ann:0:note-1:0');
        expect(metadata?.dirty).toBe(true);
        expect(metadata?.draftText).toBe('Edited while saving');
        expect(metadata?.saving).toBe(false);
    });

    it('mirrors reopened editor-sourced notes with durable annotation ids into embedded serialization', () => {
        const comment = createComment({
            id: 'editor:0:pdfjs_internal_editor_0',
            stableKey: 'ann:0:pdfjs_internal_editor_0',
            annotationId: '3856R',
            uid: 'pdfjs_internal_editor_0',
            source: 'editor',
            text: 'Initial note',
        });
        const { deps, windows } = createHarness(comment);

        windows.handleOpenAnnotationNote(comment);
        const note = windows.findAnnotationNoteWindow('ann:0:pdfjs_internal_editor_0');
        expect(note).not.toBeNull();
        if (!note) {
            return;
        }

        windows.updateAnnotationNoteText('ann:0:pdfjs_internal_editor_0', 'Updated reopened note');
        const saved = windows.persistAnnotationNote('ann:0:pdfjs_internal_editor_0');

        expect(saved).toBe(true);
        expect(note.draftText).toBe('Updated reopened note');
        expect(note.dirty).toBe(false);
        expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledWith(expect.any(String), 'Updated reopened note');
    });

    it('keeps replayable editor-only notes dirty when forced viewer persistence fails', () => {
        const comment = createComment({
            id: 'editor:0:pdfjs_internal_editor_0',
            stableKey: 'ann:0:pdfjs_internal_editor_0',
            annotationId: null,
            uid: 'pdfjs_internal_editor_0',
            source: 'editor',
        });
        const { deps, windows } = createHarness(comment);

        deps.updateAnnotationCommentInViewer.mockReturnValue(false);

        windows.handleOpenAnnotationNote(comment);
        const note = windows.findAnnotationNoteWindow('ann:0:pdfjs_internal_editor_0');
        expect(note).not.toBeNull();
        if (!note) {
            return;
        }

        windows.updateAnnotationNoteText('ann:0:pdfjs_internal_editor_0', 'Unsaved sticky note text');
        const saved = windows.persistAnnotationNote('ann:0:pdfjs_internal_editor_0');

        expect(saved).toBe(false);
        expect(note.pendingEmbeddedSave).toBe(false);
        expect(note.draftText).toBe('Unsaved sticky note text');
        expect(note.dirty).toBe(true);
        expect(note.error).not.toBeNull();
    });

    it('keeps the exact draft dirty when asynchronous viewer persistence rejects', async () => {
        const { deps, windows } = createHarness();
        deps.updateAnnotationCommentInViewer.mockImplementation(() => Promise.reject(new Error('viewer unavailable')) as never);

        windows.handleOpenAnnotationNote(deps.annotationComments.value[0]!);
        const note = windows.findAnnotationNoteWindow('ann:0:note-1:0');
        expect(note).not.toBeNull();
        if (!note) {
            return;
        }
        windows.updateAnnotationNoteText(note.annotationId, 'Must survive rejection');

        await expect(windows.persistAnnotationNote(note.annotationId)).resolves.toBe(false);
        expect(note.draftText).toBe('Must survive rejection');
        expect(note.dirty).toBe(true);
        expect(note.error).not.toBeNull();
    });

    it.each(['refusal', 'rejection'] as const)(
        'retries the current draft after a note %s and retires the action with its window',
        async (failureKind) => {
            let retry: (() => void) | undefined;
            const committed: string[] = [];
            const { deps, windows } = createHarness(createComment(), {
                reportNoteFailure: (input) => {
                    retry = input.retry;
                    return {
                        failure: {
                            code: 'RENDERER_WORKSPACE_OPERATION_FAILED',
                            eventId: 'note-failure',
                            occurredAt: requireEpochMs(1),
                            severity: 'error',
                        },
                        title: 'Note update failed',
                        description: 'Draft retained',
                    };
                },
            });
            const noteId = 'ann:0:note-1:0';
            windows.handleOpenAnnotationNote(deps.annotationComments.value[0]!);
            windows.updateAnnotationNoteText(noteId, 'Rejected draft');
            deps.updateAnnotationCommentInViewer.mockImplementation(() => {
                if (failureKind === 'rejection') {
                    throw new Error('Document refused note');
                }
                return false;
            });
            expect(await windows.persistAnnotationNote(noteId)).toBe(false);
            expect(windows.findAnnotationNoteWindow(noteId)).toMatchObject({
                draftText: 'Rejected draft',
                dirty: true,
                error: 'Draft retained',
            });
            expect(windows.getAnnotationNoteFailurePresentation()?.failure.eventId).toBe('note-failure');

            windows.updateAnnotationNoteText(noteId, 'Newer draft');
            deps.updateAnnotationCommentInViewer.mockImplementation((_id, text) => {
                committed.push(text);
                return true;
            });
            retry?.();
            expect(committed).toEqual(['Newer draft']);
            expect(windows.findAnnotationNoteWindow(noteId)).toMatchObject({
                draftText: 'Newer draft',
                dirty: false,
                error: null,
            });
            expect(windows.getAnnotationNoteFailurePresentation()).toBeUndefined();

            await windows.closeAnnotationNote(noteId);
            windows.handleOpenAnnotationNote(deps.annotationComments.value[0]!);
            windows.updateAnnotationNoteText(noteId, 'Reopened draft');
            retry?.();
            expect(committed).toEqual(['Newer draft']);
            expect(windows.findAnnotationNoteWindow(noteId)).toMatchObject({
                draftText: 'Reopened draft',
                dirty: true,
            });
            await windows.closeAllAnnotationNotes({ saveIfDirty: false });
        },
    );

    it.each(['clean', 'dirty'] as const)('keeps a %s window and its draft while the store does not know its note', async (draft) => {
        vi.useFakeTimers();
        const comment = createComment();
        const noteId = 'ann:0:note-1:0';
        const { deps, windows } = createHarness(comment);
        // The viewer can only write a note its store holds.
        deps.updateAnnotationCommentInViewer.mockImplementation((id) =>
            deps.annotationComments.value.some((candidate) => candidate.appAnnotationId === id),
        );

        try {
            windows.handleOpenAnnotationNote(comment);
            if (draft === 'dirty') {
                windows.updateAnnotationNoteText(noteId, 'Typed during the reload');
            }
            const draftText = draft === 'dirty' ? 'Typed during the reload' : 'Initial note';

            deps.annotationComments.value = [];
            await nextTick();
            await vi.advanceTimersByTimeAsync(60_000);

            expect(windows.findAnnotationNoteWindow(noteId)).toMatchObject({
                draftText,
                dirty: draft === 'dirty',
            });
            expect(windows.annotationNoteWindows.value).toHaveLength(1);
            // Drawn at its note, so not drawn while the note is unknown.
            expect(windows.sortedAnnotationNoteWindows.value).toHaveLength(0);

            deps.annotationComments.value = [comment];
            await nextTick();

            expect(windows.sortedAnnotationNoteWindows.value).toEqual([
                expect.objectContaining({
                    annotationId: noteId,
                    pageNumber: 1,
                    draftText,
                    dirty: draft === 'dirty',
                }),
            ]);
        } finally {
            vi.useRealTimers();
        }
    });

    it('closes a dirty window when its note is explicitly deleted, and does not reopen it', async () => {
        const comment = createComment();
        const noteId = 'ann:0:note-1:0';
        const { deps, windows } = createHarness(comment);

        windows.handleOpenAnnotationNote(comment);
        windows.updateAnnotationNoteText(noteId, 'Typed before the deletion');
        deps.annotationComments.value = [];
        deps.deletedAnnotationIds.value = new Set([noteId]);
        await nextTick();

        expect(windows.findAnnotationNoteWindow(noteId)).toBeNull();
        windows.handleOpenAnnotationNote(comment);
        expect(windows.annotationNoteWindows.value).toHaveLength(0);
    });
    it('keeps existing PDF notes when forced-saving a new editor note with a recycled runtime id', async () => {
        const existingPdfNote = createComment({
            id: '13275R',
            stableKey: 'ann:0:13275R',
            annotationId: '13275R',
            uid: null,
            source: 'pdf',
            text: 'existing embedded note',
            subtype: 'FreeText',
            markerRect: {
                left: 0.78,
                top: 0.08,
                width: 0.0016,
                height: 0.0016,
            },
        });
        const newEditorNote = createComment({
            id: 'pdfjs_internal_editor_0',
            stableKey: 'ann:0:pdfjs_internal_editor_0',
            annotationId: null,
            uid: 'pdfjs_internal_editor_0',
            source: 'editor',
            text: 'new editor note',
            subtype: 'Typewriter',
            markerRect: {
                left: 0.72,
                top: 0.24,
                width: 0.0016,
                height: 0.0016,
            },
        });
        const { deps, windows } = createHarness(existingPdfNote);
        deps.annotationComments.value = [existingPdfNote, newEditorNote];
        deps.updateAnnotationCommentInViewer.mockImplementation((annotationId, text) => {
            deps.annotationComments.value = deps.annotationComments.value.map((comment) =>
                comment.appAnnotationId === annotationId
                    ? {
                          ...comment,
                          text,
                      }
                    : comment,
            );
            return true;
        });

        windows.handleOpenAnnotationNote(newEditorNote);
        const note = windows.findAnnotationNoteWindow('ann:0:pdfjs_internal_editor_0');
        expect(note).not.toBeNull();
        if (!note) {
            return;
        }

        windows.updateAnnotationNoteText('ann:0:pdfjs_internal_editor_0', 'saved new editor note');
        const saved = await windows.persistAllAnnotationNotes();

        expect(saved).toBe(true);
        expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalled();
        expect(deps.annotationComments.value).toEqual(
            expect.arrayContaining([
                expect.objectContaining({
                    stableKey: 'ann:0:13275R',
                    text: 'existing embedded note',
                    source: 'pdf',
                }),
                expect.objectContaining({
                    stableKey: 'ann:0:pdfjs_internal_editor_0',
                    text: 'saved new editor note',
                    source: 'editor',
                }),
            ]),
        );
        expect(note.draftText).toBe('saved new editor note');
    });

    it('preserves the latest marker rect when forced save races a stale open note window', async () => {
        const originalRect = {
            left: 0.2,
            top: 0.2,
            width: 0.0016,
            height: 0.0016,
        };
        const movedRect = {
            left: 0.42,
            top: 0.31,
            width: 0.0016,
            height: 0.0016,
        };
        const original = createComment({
            text: 'Open note text',
            markerRect: originalRect,
            modifiedAt: requireEpochMs(100),
        });
        const moved = createComment({
            text: 'Open note text',
            markerRect: movedRect,
            modifiedAt: requireEpochMs(200),
        });
        const { deps, windows } = createHarness(original);

        windows.handleOpenAnnotationNote(original);
        deps.annotationComments.value = [moved];

        const saved = await windows.persistAllAnnotationNotes();

        expect(saved).toBe(true);
        expect(windows.findAnnotationNoteWindow('ann:0:note-1:0')?.markerRect).toEqual(movedRect);
        expect(deps.updateAnnotationCommentInViewer).not.toHaveBeenCalled();
    });

    it('does not retarget a fresh transient note window to an unrelated same-page annotation by text only', async () => {
        const transient = createComment({
            id: 'editor:0:pdfjs_internal_editor_0',
            stableKey: 'ann:0:pdfjs_internal_editor_0',
            annotationId: null,
            uid: 'pdfjs_internal_editor_0',
            source: 'editor',
            text: 'Same visible note text',
            subtype: 'FreeText',
            markerRect: {
                left: 0.58,
                top: 0.2,
                width: 0.001,
                height: 0.001,
            },
        });
        const unrelated = createComment({
            id: '4860R',
            stableKey: 'ann:0:4860R',
            annotationId: '4860R',
            uid: null,
            source: 'pdf',
            text: 'Same visible note text',
            subtype: 'Text',
            markerRect: {
                left: 0.2,
                top: 0.1,
                width: 0.001,
                height: 0.001,
            },
        });
        const { deps, windows } = createHarness(transient);

        windows.handleOpenAnnotationNote(transient);
        deps.annotationComments.value = [unrelated];
        await nextTick();

        expect(windows.findAnnotationNoteWindow('ann:0:pdfjs_internal_editor_0')).not.toBeNull();
        expect(windows.findAnnotationNoteWindow('ann:0:4860R')).toBeNull();
    });
    it('does not merge an open note with a persisted summary from geometry alone', async () => {
        const markerRect = {
            left: 0.42,
            top: 0.24,
            width: 0.01,
            height: 0.01,
        };
        const openEditorNote = createComment({
            id: 'editor:0:pdfjs_internal_editor_0',
            stableKey: 'ann:0:pdfjs_internal_editor_0',
            annotationId: null,
            uid: 'pdfjs_internal_editor_0',
            source: 'editor',
            text: 'Unsaved note window text',
            subtype: 'FreeText',
            markerRect,
        });
        const persistedDeleteSummary = createComment({
            id: '3856R',
            stableKey: 'ann:0:3856R',
            annotationId: '3856R',
            uid: null,
            source: 'pdf',
            text: '',
            subtype: 'FreeText',
            markerRect,
        });
        const { deps, windows } = createHarness(openEditorNote);

        windows.handleOpenAnnotationNote(openEditorNote);
        windows.updateAnnotationNoteText('ann:0:pdfjs_internal_editor_0', 'Dirty draft of the open note');
        deps.annotationComments.value = [persistedDeleteSummary];
        await nextTick();

        expect(windows.findAnnotationNoteWindow('ann:0:3856R')).toBeNull();
        expect(windows.annotationNoteWindows.value).toEqual([
            expect.objectContaining({
                annotationId: 'ann:0:pdfjs_internal_editor_0',
                draftText: 'Dirty draft of the open note',
                dirty: true,
            }),
        ]);
    });

    it('keeps a transient note window bound by its explicit app annotation id after persistence', async () => {
        const transient = createComment({
            appAnnotationId: 'anno-point-note',
            id: 'editor:0:pdfjs_internal_editor_0',
            stableKey: 'ann:0:pdfjs_internal_editor_0',
            annotationId: null,
            uid: 'pdfjs_internal_editor_0',
            source: 'editor',
            text: 'Placed note text',
            subtype: 'FreeText',
            markerRect: {
                left: 0.58,
                top: 0.2,
                width: 0.001,
                height: 0.001,
            },
        });
        const persisted = createComment({
            appAnnotationId: 'anno-point-note',
            id: '9999R',
            stableKey: 'ann:0:9999R',
            annotationId: '9999R',
            uid: null,
            source: 'pdf',
            text: 'Placed note text',
            subtype: 'Text',
            markerRect: {
                left: 0.5805,
                top: 0.2005,
                width: 0.001,
                height: 0.001,
            },
        });
        const { deps, windows } = createHarness(transient);

        windows.handleOpenAnnotationNote(transient);
        deps.annotationComments.value = [persisted];
        await nextTick();

        expect(windows.findAnnotationNoteWindow('anno-point-note')).not.toBeNull();
        expect(windows.annotationNoteWindows.value).toHaveLength(1);
    });

    describe('debounced persistence during an in-flight save', () => {
        const noteId = 'ann:0:note-1:0';

        function createAsyncSaveHarness() {
            const harness = createHarness(
                createComment({
                    source: 'pdf',
                    annotationName: null,
                }),
            );
            const pending: Array<(updated: boolean) => void> = [];
            const rejections: Array<(reason: unknown) => void> = [];
            harness.deps.updateAnnotationCommentInViewer.mockImplementation(
                () =>
                    new Promise<boolean>((resolve, reject) => {
                        pending.push(resolve);
                        rejections.push(reject);
                    }) as never,
            );
            harness.windows.handleOpenAnnotationNote(harness.deps.annotationComments.value[0]!);
            return {
                ...harness,
                rejections,
                settle: async (updated: boolean) => {
                    pending[pending.length - 1]!(updated);
                    await vi.advanceTimersByTimeAsync(0);
                },
                typeText: async (text: string) => {
                    harness.windows.updateAnnotationNoteText(noteId, text);
                    await nextTick();
                },
            };
        }

        beforeEach(() => {
            vi.useFakeTimers();
        });

        afterEach(() => {
            vi.useRealTimers();
        });

        it('submits the latest draft as soon as a save that blocked the debounce settles', async () => {
            const { deps, windows, settle, typeText } = createAsyncSaveHarness();

            await typeText('First draft');
            await vi.advanceTimersByTimeAsync(ANNOTATION_NOTE_SAVE_DEBOUNCE_MS);

            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(1);
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenLastCalledWith(noteId, 'First draft');

            await typeText('Second draft');
            await vi.advanceTimersByTimeAsync(ANNOTATION_NOTE_SAVE_DEBOUNCE_MS);

            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(1);

            await settle(true);

            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(2);
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenLastCalledWith(noteId, 'Second draft');

            await settle(true);
            await vi.advanceTimersByTimeAsync(5_000);

            const note = windows.findAnnotationNoteWindow(noteId);
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(2);
            expect(note?.draftText).toBe('Second draft');
            expect(note?.dirty).toBe(false);
            expect(note?.saving).toBe(false);
            expect(note?.error).toBeNull();
        });

        it('answers a Save made mid-flight once the draft typed since is stored', async () => {
            const { deps, windows, settle, typeText } = createAsyncSaveHarness();

            await typeText('First draft');
            await vi.advanceTimersByTimeAsync(ANNOTATION_NOTE_SAVE_DEBOUNCE_MS);
            await typeText('Second draft');
            let answer: boolean | null = null;
            void windows.persistAllAnnotationNotes().then((saved) => {
                answer = saved;
            });

            await settle(true);

            expect(answer).toBeNull();
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenLastCalledWith(noteId, 'Second draft');

            await settle(true);

            expect(answer).toBe(true);
            expect(windows.findAnnotationNoteWindow(noteId)?.dirty).toBe(false);
        });

        it('surfaces a rejected save to a joined request without retrying the same draft', async () => {
            const { deps, rejections, windows, typeText } = createAsyncSaveHarness();

            await typeText('First draft');
            await vi.advanceTimersByTimeAsync(ANNOTATION_NOTE_SAVE_DEBOUNCE_MS);
            const joined = windows.persistAnnotationNote(noteId);

            rejections[0]!(new Error('viewer unavailable'));
            await expect(joined).resolves.toBe(false);
            await vi.advanceTimersByTimeAsync(10_000);

            const note = windows.findAnnotationNoteWindow(noteId);
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(1);
            expect(note?.dirty).toBe(true);
            expect(note?.error).not.toBeNull();
        });
    });

    describe('closes that outlive their own save', () => {
        const noteId = 'ann:0:note-1:0';

        function createClosingHarness() {
            const harness = createHarness(
                createComment({
                    source: 'pdf',
                    annotationName: null,
                }),
            );
            const pending: Array<(updated: boolean) => void> = [];
            harness.deps.updateAnnotationCommentInViewer.mockImplementation(
                () =>
                    new Promise<boolean>((resolve) => {
                        pending.push(resolve);
                    }) as never,
            );
            harness.windows.handleOpenAnnotationNote(harness.deps.annotationComments.value[0]!);
            return {
                ...harness,
                settleRequest: async (index: number, updated: boolean) => {
                    pending[index]!(updated);
                    await vi.advanceTimersByTimeAsync(0);
                },
                typeText: async (text: string) => {
                    harness.windows.updateAnnotationNoteText(noteId, text);
                    await nextTick();
                },
            };
        }

        beforeEach(() => {
            vi.useFakeTimers();
        });

        afterEach(() => {
            vi.useRealTimers();
        });

        it('discards a hosted note by saving empty text and then closing its window', async () => {
            const { deps, settleRequest, windows } = createClosingHarness();

            const discarding = windows.discardAnnotationNote(noteId);
            await nextTick();

            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(1);
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenLastCalledWith(noteId, '');
            expect(windows.findAnnotationNoteWindow(noteId)).not.toBeNull();

            await settleRequest(0, true);
            await discarding;

            expect(windows.findAnnotationNoteWindow(noteId)).toBeNull();
        });

        it('keeps the window and its error when discarding a hosted note fails to save', async () => {
            const { settleRequest, windows } = createClosingHarness();

            const discarding = windows.discardAnnotationNote(noteId);
            await nextTick();
            await settleRequest(0, false);
            await discarding;

            expect(windows.findAnnotationNoteWindow(noteId)?.error).toBeTruthy();
        });

        it('keeps a note opened while a close-all was still draining its saves', async () => {
            const otherId = 'ann:1:note-2:0';
            const { deps, settleRequest, typeText, windows } = createClosingHarness();

            await typeText('Draft A');
            const closing = windows.closeAllAnnotationNotes();
            await nextTick();

            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(1);
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenLastCalledWith(noteId, 'Draft A');

            // The projection opens an unrelated note while the close-all is
            // still waiting on the first save. The user never asked for this
            // one to close.
            const otherComment = createComment({
                id: 'note-2',
                stableKey: otherId,
                pageIndex: 1,
                pageNumber: 2,
                annotationId: 'ann-2',
                source: 'pdf',
                annotationName: null,
                text: 'Other note',
            });
            deps.annotationComments.value = [deps.annotationComments.value[0]!, otherComment];
            windows.handleOpenAnnotationNote(otherComment);
            await nextTick();
            windows.updateAnnotationNoteText(otherId, 'Typed during the drain');
            await nextTick();

            await settleRequest(0, true);
            await expect(closing).resolves.toBe(true);

            const survivor = windows.findAnnotationNoteWindow(otherId);
            expect(windows.findAnnotationNoteWindow(noteId)).toBeNull();
            expect(survivor).not.toBeNull();
            expect(survivor?.draftText).toBe('Typed during the drain');
            expect(windows.annotationNoteWindows.value).toHaveLength(1);

            // Its debounce survived the close-all as well, so the draft the
            // user typed mid-drain still reaches the viewer.
            await vi.advanceTimersByTimeAsync(ANNOTATION_NOTE_SAVE_DEBOUNCE_MS);

            expect(deps.updateAnnotationCommentInViewer).toHaveBeenCalledTimes(2);
            expect(deps.updateAnnotationCommentInViewer).toHaveBeenLastCalledWith(otherId, 'Typed during the drain');

            await settleRequest(1, true);

            expect(windows.findAnnotationNoteWindow(otherId)?.dirty).toBe(false);
        });
    });

    describe('teardown of the owning effect scope', () => {
        const noteId = 'ann:0:note-1:0';

        function createScopedAsyncSaveHarness() {
            const scope = effectScope();
            const harness = scope.run(() =>
                createHarness(
                    createComment({
                        source: 'pdf',
                        annotationName: null,
                    }),
                ),
            )!;
            const pending: Array<(updated: boolean) => void> = [];
            harness.deps.updateAnnotationCommentInViewer.mockImplementation(
                () =>
                    new Promise<boolean>((resolve) => {
                        pending.push(resolve);
                    }) as never,
            );
            harness.windows.handleOpenAnnotationNote(harness.deps.annotationComments.value[0]!);
            return {
                ...harness,
                scope,
                settleRequest: async (index: number, updated: boolean) => {
                    pending[index]!(updated);
                    await vi.advanceTimersByTimeAsync(0);
                },
                typeText: async (text: string) => {
                    harness.windows.updateAnnotationNoteText(noteId, text);
                    await nextTick();
                },
            };
        }

        beforeEach(() => {
            vi.useFakeTimers();
        });

        afterEach(() => {
            vi.useRealTimers();
        });

        it('leaves a note retained past teardown untouched when its save fulfils', async () => {
            const { scope, settleRequest, typeText, windows } = createScopedAsyncSaveHarness();

            await typeText('Draft A');
            const retained = windows.findAnnotationNoteWindow(noteId);
            expect(retained).not.toBeNull();
            if (!retained) {
                throw new Error(`Expected an annotation note window for ${noteId}`);
            }
            const saving = windows.persistAnnotationNote(noteId);
            expect(saving).toBeInstanceOf(Promise);
            expect(retained.saving).toBe(true);
            expect(retained.dirty).toBe(true);

            scope.stop();

            await settleRequest(0, true);
            await expect(saving).resolves.toBe(true);
            await vi.advanceTimersByTimeAsync(10_000);

            // The record retired with a save in flight, and that is exactly what
            // the retained view model keeps reporting. A success that landed
            // after teardown belongs to no window and may not mark the draft
            // saved, queue an embedded rewrite, or clear the in-flight marker.
            expect(retained.dirty).toBe(true);
            expect(retained.error).toBeNull();
            expect(retained.pendingEmbeddedSave).toBe(false);
            expect(retained.saving).toBe(true);
            expect(windows.isAnyAnnotationNoteSaving.value).toBe(false);
            expect(windows.annotationNoteWindows.value).toHaveLength(0);
            expect(vi.getTimerCount()).toBe(0);
        });
    });
});

describe('document unsaved annotation state', () => {
    beforeEach(() => vi.useFakeTimers());
    afterEach(() => vi.useRealTimers());
    it('derives draft dirtiness without retaining reverted keystrokes or clearing accepted edits', async () => {
        const scope = effectScope();
        const documentAnnotations = scope.run(() =>
            createPdfDocumentAnnotations({
                workingCopyPath: computed(() => null),
                source: computed(() => ({
                    kind: 'path' as const,
                    path: requireDocumentRef('/managed/notes.pdf'),
                    size: 1,
                })),
                documentRevisionToken: computed(() => null),
            }),
        )!;
        const session = scope.run(() =>
            useWorkspaceAnnotationSession({
                views: { pdfViewer: computed(() => null) },
                pdfDocument: ref(null),
                documentAnnotations,
                reportNoteFailure: vi.fn(),
            }),
        )!;
        // The session lists the document's notes as its store holds them.
        const createStoredNote = (id: string) => {
            documentAnnotations.application.value.store.createNote({
                kind: 'note',
                identity: { id: asAnnotationId(id) },
                pageIndex: requirePageIndex(0),
                revision: 0,
                persistedRevision: -1,
                deleted: false,
                createdAt: null,
                modifiedAt: null,
                author: null,
                contents: 'Initial note',
                position: {
                    left: 0.1,
                    top: 0.2,
                    width: 0.02,
                    height: 0.02,
                },
                color: null,
                open: false,
            });
            return session.annotationComments.value.find((candidate) => candidate.appAnnotationId === id)!;
        };
        try {
            const comment = createStoredNote('ann:0:note-1:0');
            const id = comment.appAnnotationId!;
            session.openAnnotationNoteWindow(comment);
            expect(session.hasUnsavedAnnotationChanges.value).toBe(false);
            session.updateAnnotationNoteText(id, 'Initial noteX');
            expect(session.hasUnsavedAnnotationChanges.value).toBe(true);
            session.updateAnnotationNoteText(id, 'Initial note');
            expect(session.hasUnsavedAnnotationChanges.value).toBe(false);
            await vi.advanceTimersByTimeAsync(ANNOTATION_NOTE_SAVE_DEBOUNCE_MS);
            await session.closeAnnotationNote(id);
            expect(session.hasUnsavedAnnotationChanges.value).toBe(false);
            expect(session.annotationNoteWindows.value).toHaveLength(0);
            expect(session.captureAnnotationNoteDrafts(() => 0)).toEqual([]);

            const draft = {
                annotationId: asAnnotationId(id),
                kind: 'note' as const,
                canonicalRevision: 0,
                text: 'Initial note',
                generation: 1,
            };
            session.restoreAnnotationNoteDraft(draft);
            expect(session.hasUnsavedAnnotationChanges.value).toBe(false);
            session.restoreAnnotationNoteDraft({
                ...draft,
                text: 'Different note',
                generation: 2,
            });
            expect(session.hasUnsavedAnnotationChanges.value).toBe(true);
            session.updateAnnotationNoteText(id, 'Initial note');
            expect(session.hasUnsavedAnnotationChanges.value).toBe(false);

            const other = createStoredNote('ann:0:other:0');
            session.openAnnotationNoteWindow(other);
            session.updateAnnotationNoteText(other.appAnnotationId!, 'Another changed draft');
            session.updateAnnotationNoteText(id, 'Initial noteX');
            session.updateAnnotationNoteText(id, 'Initial note');
            expect(session.hasUnsavedAnnotationChanges.value).toBe(true);
            session.updateAnnotationNoteText(other.appAnnotationId!, 'Initial note');
            expect(session.hasUnsavedAnnotationChanges.value).toBe(false);

            session.handleAnnotationModified({ forceDirty: true });
            session.updateAnnotationNoteText(id, 'Initial noteX');
            session.updateAnnotationNoteText(id, 'Initial note');
            expect(session.hasUnsavedAnnotationChanges.value).toBe(true);
        } finally {
            scope.stop();
        }
    });
});
