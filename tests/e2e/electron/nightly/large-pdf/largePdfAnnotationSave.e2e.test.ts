import { afterAll, describe, expect, it } from 'vitest';
import { copyFileSync, rmSync } from 'node:fs';
import type { Page } from 'puppeteer-core';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { copyLargePdfFixture, resolveLargePdfFixtureAvailability, selectFixtureDescribe } from '@tests/e2e/electron/helpers/fixtures';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    openAnnotationsTab,
    openPdfInApp,
    saveViaVisibleToolbarWithDeadline,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    clickLatestVisibleNoteWindowClose,
    createCanonicalTextBoxWithPointer,
    createStickyNoteWithPointer,
    waitForNoOpenNoteWindows,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    collectWorkspaceExposeDebugState,
    readWorkspaceStateValues,
    type IWorkspaceExposeProbeWindow,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import {
    LARGE_PDF_SAVE_TIMEOUT_MS,
    LARGE_PDF_TIMEOUT_MS,
    NOTE_TEXT_ENTRY_TIMEOUT_MS,
    readPdfNoteContents,
} from './largePdfAnnotationSaveShared';

const largePdfFixture = resolveLargePdfFixtureAvailability();

const largePdfDescribe = selectFixtureDescribe(describe, largePdfFixture);

async function expectPdfContainsE2ENote(filePath: string, text: string) {
    const existing = await readPdfNoteContents(filePath);
    expect(
        existing.filter((note) => note.contents === text),
        JSON.stringify({
            filePath,
            notes: existing.slice(0, 20),
        }),
    ).toHaveLength(1);
    return existing;
}

async function collectLargePdfAnnotationDebugState(page: Page) {
    const automationState = await readWorkspaceStateValues<{
        dirtyState?: {
            annotationDirty: boolean;
            hasAnnotationChanges: boolean;
            annotationDirtyEntityCount: number;
            hasPendingUnsavedChanges: boolean;
        };
    }>(page, ['dirtyState']);
    const workspaceDebug = await collectWorkspaceExposeDebugState(page, { requiredProperties: ['annotationComments'] });
    const annotationDebug = await page.evaluate(() => {
        const setupState = ((window as IWorkspaceExposeProbeWindow).__evbFindWorkspaceExpose?.({
            requiredProperties: ['annotationComments'],
        }) ?? (window as IWorkspaceExposeProbeWindow).__evbFindWorkspaceExpose?.({ requiredProperties: ['pdfViewerRef'] })) as Record<
            string,
            unknown
        > | null;
        const unwrap = (value: unknown) =>
            value && typeof value === 'object' && 'value' in value ? (value as { value?: unknown }).value : value;
        const summarizeComment = (comment: unknown) => {
            const entry = comment as Record<string, unknown>;
            return {
                id: entry.id ?? null,
                stableKey: entry.stableKey ?? null,
                annotationId: entry.annotationId ?? null,
                uid: entry.uid ?? null,
                source: entry.source ?? null,
                subtype: entry.subtype ?? null,
                hasNote: entry.hasNote ?? null,
                markerRect: entry.markerRect ?? null,
                text: entry.text ?? null,
            };
        };
        const annotationComments = unwrap(setupState?.annotationComments);
        const noteWindows = unwrap(setupState?.sortedAnnotationNoteWindows) ?? unwrap(setupState?.annotationNoteWindows);
        return {
            annotationDirty: unwrap(setupState?.annotationDirty) ?? null,
            hasAnnotationChanges:
                typeof setupState?.hasAnnotationChanges === 'function' ? (setupState.hasAnnotationChanges as () => unknown)() : null,
            noteWindows: Array.isArray(noteWindows)
                ? noteWindows.map((note) => {
                      const entry = note as Record<string, unknown>;
                      return {
                          text: entry.text ?? null,
                          lastSavedText: entry.lastSavedText ?? null,
                          saveMode: entry.saveMode ?? null,
                          saving: entry.saving ?? null,
                          comment: summarizeComment(entry.comment),
                      };
                  })
                : null,
            annotationComments: Array.isArray(annotationComments) ? annotationComments.slice(-5).map(summarizeComment) : null,
        };
    });
    return {
        ...annotationDebug,
        annotationDirty: automationState.dirtyState?.annotationDirty ?? annotationDebug.annotationDirty,
        hasAnnotationChanges: automationState.dirtyState?.hasAnnotationChanges ?? annotationDebug.hasAnnotationChanges,
        annotationDirtyEntityCount: automationState.dirtyState?.annotationDirtyEntityCount ?? null,
        hasPendingUnsavedChanges: automationState.dirtyState?.hasPendingUnsavedChanges ?? null,
        componentCount: workspaceDebug.componentCount,
        componentSamples: workspaceDebug.componentSamples,
        matchingComponentSamples: workspaceDebug.matchingComponentSamples,
    };
}

largePdfDescribe('Electron E2E - Large PDF Annotation Save', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-large-pdf-${Date.now()}`,
        timeoutMs: LARGE_PDF_TIMEOUT_MS,
    });
    const fixtureDirectories: string[] = [];
    afterAll(async () => {
        await sessionFixture.stop();
        for (const directory of fixtureDirectories) {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
    });

    it(
        'saves canonical notes and text boxes with multiple edits on a large PDF',
        async () => {
            const session = sessionFixture.getSession();
            const { page } = session;

            const fixturePath = copyLargePdfFixture(`large-pdf-note-${Date.now()}.pdf`);
            const firstText = `фвыафыва ${Date.now()}`;
            const secondText = `second toolbar note ${Date.now()}`;
            const firstTextBox = `first canonical text box ${Date.now()}`;
            const secondTextBox = `second canonical text box ${Date.now()}`;
            const existingFixtureNotes = await readPdfNoteContents(fixturePath);

            await openPdfInApp(page, fixturePath, LARGE_PDF_TIMEOUT_MS);
            await waitForPdfLoaded(page, LARGE_PDF_TIMEOUT_MS);
            await waitForViewerInteractive(page, LARGE_PDF_TIMEOUT_MS);

            await createStickyNoteWithPointer(page, firstText, {
                x: 0.72,
                y: 0.24,
            });
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await openAnnotationsTab(page, 30_000);
            const firstTextBoxId = await createCanonicalTextBoxWithPointer(page, firstTextBox, {
                x: 0.3,
                y: 0.3,
            });
            expect(firstTextBoxId).toMatch(/^anno_/u);
            const secondTextBoxId = await createCanonicalTextBoxWithPointer(page, secondTextBox, {
                x: 0.7,
                y: 0.6,
            });
            expect(secondTextBoxId).toMatch(/^anno_/u);
            const saveStartedAt = Date.now();
            try {
                const saveEvent = await saveViaVisibleToolbarWithDeadline(page, LARGE_PDF_SAVE_TIMEOUT_MS, fixturePath, {
                    label: 'large PDF toolbar save with multiple editors',
                    onTimeout: () => session.stop(),
                    diagnostics: () => `phase=large-pdf-toolbar-save session=${session.name}`,
                });
                expect(saveEvent.detail.documentRevisionToken).toEqual(expect.any(String));
            } catch (error) {
                const debugState = await collectLargePdfAnnotationDebugState(page).catch(() => null);
                throw new Error(
                    `Large PDF save failed after visible pointer input: ${JSON.stringify({
                        debugState,
                        cause: getErrorMessage(error),
                    })}`,
                );
            }
            expect(Date.now() - saveStartedAt).toBeLessThan(LARGE_PDF_SAVE_TIMEOUT_MS);

            const savedPath = fixturePath;
            await createStickyNoteWithPointer(page, secondText, {
                x: 0.58,
                y: 0.42,
            });
            const secondSaveStartedAt = Date.now();
            try {
                const saveEvent = await saveViaVisibleToolbarWithDeadline(page, LARGE_PDF_SAVE_TIMEOUT_MS, fixturePath, {
                    label: 'large PDF second toolbar save with multiple editors',
                    onTimeout: () => session.stop(),
                    diagnostics: () => `phase=large-pdf-second-toolbar-save session=${session.name}`,
                });
                expect(saveEvent.detail.documentRevisionToken).toEqual(expect.any(String));
            } catch (error) {
                const debugState = await collectLargePdfAnnotationDebugState(page).catch(() => null);
                throw new Error(
                    `Second large PDF save failed after visible pointer input: ${JSON.stringify({
                        debugState,
                        cause: getErrorMessage(error),
                    })}`,
                );
            }
            expect(Date.now() - secondSaveStartedAt).toBeLessThan(LARGE_PDF_SAVE_TIMEOUT_MS);
            await new Promise((resolve) => setTimeout(resolve, 750));
            const visibleToasts = await page.evaluate(() =>
                Array.from(document.querySelectorAll('.app-toast'))
                    .filter((element) => {
                        const style = window.getComputedStyle(element);
                        return style.display !== 'none' && style.visibility !== 'hidden';
                    })
                    .map((element) => element.textContent ?? ''),
            );
            expect(
                visibleToasts.some((text) => text.includes('Could not save the file')),
                JSON.stringify({ visibleToasts }),
            ).toBe(false);

            const savedNotes = await expectPdfContainsE2ENote(savedPath, firstText);
            expect(savedNotes.filter((note) => note.contents === firstText)).toEqual([
                expect.objectContaining({
                    name: expect.stringMatching(/^anno_/u),
                    popup: expect.stringMatching(/\d+\s+\d+\s+R/u),
                    subtype: '/Text',
                }),
            ]);
            expect(savedNotes.filter((note) => note.contents === secondText)).toEqual([
                expect.objectContaining({
                    name: expect.stringMatching(/^anno_/u),
                    subtype: '/Text',
                }),
            ]);
            expect(savedNotes.filter((note) => note.contents === firstTextBox)).toEqual([
                expect.objectContaining({
                    name: firstTextBoxId,
                    popup: '',
                    subtype: '/FreeText',
                }),
            ]);
            expect(savedNotes.filter((note) => note.contents === secondTextBox)).toEqual([
                expect.objectContaining({
                    name: secondTextBoxId,
                    popup: '',
                    subtype: '/FreeText',
                }),
            ]);
            expect(
                savedNotes,
                JSON.stringify({
                    savedPath,
                    savedNotes: savedNotes.slice(0, 20),
                }),
            ).toEqual(expect.arrayContaining(existingFixtureNotes));

            const reopenPath = copyLargePdfFixture(`large-pdf-note-reopen-${Date.now()}.pdf`);
            copyFileSync(savedPath, reopenPath);
            await openPdfInApp(page, reopenPath, LARGE_PDF_TIMEOUT_MS);
            await waitForPdfLoaded(page, LARGE_PDF_TIMEOUT_MS);
            await waitForViewerInteractive(page, LARGE_PDF_TIMEOUT_MS);
            await openAnnotationsTab(page, 30_000);
            await page.waitForFunction(
                (expectedTexts: string[]) =>
                    expectedTexts.every((expectedText) =>
                        Array.from(
                            document.querySelectorAll<HTMLElement>(
                                '.editor-pane.is-active .pdf-annotation-editor-layer [data-annotation-id]',
                            ),
                        ).some((entity) => entity.textContent?.includes(expectedText)),
                    ),
                { timeout: NOTE_TEXT_ENTRY_TIMEOUT_MS },
                [firstTextBox, secondTextBox],
            );
            const reopenedNotes = await readPdfNoteContents(reopenPath);
            expect(
                reopenedNotes.filter((note) => note.contents === firstText),
                JSON.stringify({
                    reopenPath,
                    reopenedNotes: reopenedNotes.slice(0, 20),
                }),
            ).toHaveLength(1);
            expect(
                reopenedNotes.filter((note) => note.contents === secondText),
                JSON.stringify({
                    reopenPath,
                    reopenedNotes: reopenedNotes.slice(0, 20),
                }),
            ).toHaveLength(1);
            expect(reopenedNotes.filter((note) => note.contents === firstTextBox)).toEqual([
                expect.objectContaining({
                    name: firstTextBoxId,
                    subtype: '/FreeText',
                }),
            ]);
            expect(reopenedNotes.filter((note) => note.contents === secondTextBox)).toEqual([
                expect.objectContaining({
                    name: secondTextBoxId,
                    subtype: '/FreeText',
                }),
            ]);
            expect(
                reopenedNotes,
                JSON.stringify({
                    reopenPath,
                    reopenedNotes: reopenedNotes.slice(0, 20),
                }),
            ).toEqual(expect.arrayContaining(existingFixtureNotes));
        },
        LARGE_PDF_TIMEOUT_MS,
    );
});
