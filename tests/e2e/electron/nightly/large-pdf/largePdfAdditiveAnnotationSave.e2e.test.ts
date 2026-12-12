import { afterAll, describe, expect, it } from 'vitest';
import { constants, copyFileSync, mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { Page } from 'puppeteer-core';
import { resolveLargePdfFixtureAvailability, selectFixtureDescribe } from '@tests/e2e/electron/helpers/fixtures';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    openAnnotationsTab,
    openPdfInApp,
    saveViaVisibleToolbarWithDeadline,
    setupScrollToPage,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    clearTextSelection,
    clickLatestVisibleNoteWindowClose,
    clickAnnotationTool,
    createCanonicalTextBoxWithPointer,
    createCanonicalTextMarkup,
    createStickyNoteWithPointer,
    waitForNoOpenNoteWindows,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    LARGE_PDF_TIMEOUT_MS,
    expectCleanAnnotationHydration,
    waitForCrashCheckpointPath,
    waitForRestoredDocument,
    waitForWholeAnnotationInventory,
} from './largePdfAnnotationSaveShared';

const largePdfFixture = resolveLargePdfFixtureAvailability();
const largePdfDescribe = selectFixtureDescribe(describe, largePdfFixture);
const PAGE_NUMBER = 1;
// A save that also reads every page's annotations back takes about 8.5 s on
// the 21,601-page fixture; reading back only the saved page takes about 1.5 s.
const PAGE_LOCAL_READBACK_SAVE_MS = 5_000;

interface ICanonicalEntity {
    id: string;
    kind: string;
    text: string;
}

function readCanonicalEntities(page: Page) {
    return page.evaluate(
        (pageNumber: number) =>
            Array.from(
                document.querySelectorAll<HTMLElement>(
                    `.editor-pane.is-active .page_container[data-page="${pageNumber}"] .pdf-annotation-editor-layer [data-annotation-id][data-annotation-kind]`,
                ),
            ).map((entity) => ({
                id: entity.dataset.annotationId ?? '',
                kind: entity.dataset.annotationKind ?? '',
                text: entity.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim() ?? '',
            })),
        PAGE_NUMBER,
    ) as Promise<ICanonicalEntity[]>;
}

async function waitForSelectableTextSpanIndex(page: Page) {
    // Match the selection helper's indexing, including marked-content wrappers.
    // A selectable first span has index zero, so return a truthy object to the wait.
    const match = await page.waitForFunction(
        (pageNumber: number) => {
            const index = Array.from(document.querySelectorAll<HTMLElement>(`.page_container[data-page="${pageNumber}"] .text-layer span`))
                .filter((span) => (span.textContent ?? '').trim().length > 0)
                .findIndex((span) => span.firstChild instanceof Text);
            return index >= 0 ? { index } : null;
        },
        { timeout: 30_000 },
        PAGE_NUMBER,
    );
    const result = await match.jsonValue();
    await match.dispose();
    return result!.index;
}

async function waitForNewEntity(page: Page, kind: string, before: readonly ICanonicalEntity[]) {
    const beforeIds = before.map((entity) => entity.id);
    await page.waitForFunction(
        (input: { beforeIds: string[]; kind: string; pageNumber: number }) =>
            Array.from(
                document.querySelectorAll<HTMLElement>(
                    `.editor-pane.is-active .page_container[data-page="${input.pageNumber}"] .pdf-annotation-editor-layer [data-annotation-id][data-annotation-kind]`,
                ),
            ).some(
                (entity) => entity.dataset.annotationKind === input.kind && !input.beforeIds.includes(entity.dataset.annotationId ?? ''),
            ),
        { timeout: 20_000 },
        {
            beforeIds,
            kind,
            pageNumber: PAGE_NUMBER,
        },
    );
    const created = (await readCanonicalEntities(page)).find((entity) => entity.kind === kind && !beforeIds.includes(entity.id));
    if (!created) {
        throw new Error(`No new ${kind} appeared on page ${PAGE_NUMBER}`);
    }
    return created;
}

async function drawRectangle(page: Page) {
    const before = await readCanonicalEntities(page);
    await clickAnnotationTool(page, 'Rectangle');
    const box = await page.evaluate(async (pageNumber: number) => {
        const container = document.querySelector<HTMLElement>(`.editor-pane.is-active .page_container[data-page="${pageNumber}"]`);
        container?.scrollIntoView({
            block: 'center',
            inline: 'center',
        });
        await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
        const rect = container?.querySelector<HTMLElement>('.pdf-annotation-editor-layer')?.getBoundingClientRect();
        return rect && rect.width > 0 && rect.height > 0
            ? {
                  height: rect.height,
                  left: rect.left,
                  top: rect.top,
                  width: rect.width,
              }
            : null;
    }, PAGE_NUMBER);
    if (!box) {
        throw new Error(`Page ${PAGE_NUMBER} has no annotation layer to draw on`);
    }
    await page.mouse.move(box.left + box.width * 0.1, box.top + box.height * 0.4);
    await page.mouse.down();
    await page.mouse.move(box.left + box.width * 0.25, box.top + box.height * 0.5, { steps: 6 });
    await page.mouse.up();
    return waitForNewEntity(page, 'shape', before);
}

/** The count the annotations panel shows for the active document. */
function readPanelAnnotationCount(page: Page) {
    return page.evaluate(() => {
        const text = document.querySelector('.editor-pane.is-active .notes-count')?.textContent ?? '';
        const match = /\d+/u.exec(text);
        return match ? Number(match[0]) : null;
    });
}

async function saveWithinBudget(page: Page, label: string) {
    const startedAt = Date.now();
    await saveViaVisibleToolbarWithDeadline(page, LARGE_PDF_TIMEOUT_MS, undefined, { label });
    await expectCleanAnnotationHydration(page);
    return Date.now() - startedAt;
}

function copyLargeFixture(directories: string[], name: string) {
    const fixtureSourcePath = largePdfFixture.path;
    if (!fixtureSourcePath) {
        throw new Error(`Required large PDF fixture is unavailable: ${largePdfFixture.reason}`);
    }
    const directory = mkdtempSync(join(tmpdir(), 'evb-large-pdf-additive-'));
    directories.push(directory);
    const documentPath = join(directory, name);
    try {
        copyFileSync(fixtureSourcePath, documentPath, constants.COPYFILE_FICLONE);
    } catch {
        copyFileSync(fixtureSourcePath, documentPath);
    }
    return documentPath;
}

largePdfDescribe('Electron E2E - Large PDF additive annotation saves', () => {
    const sessionFixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-large-pdf-additive-${Date.now()}`,
        timeoutMs: LARGE_PDF_TIMEOUT_MS,
    });
    const directories: string[] = [];
    afterAll(async () => {
        await sessionFixture.stop();
        for (const directory of directories) {
            rmSync(directory, {
                force: true,
                recursive: true,
            });
        }
    });

    it(
        'saves a new highlight, rectangle and text box separately and reopens them',
        async () => {
            const documentPath = copyLargeFixture(directories, 'additive.pdf');

            const session = sessionFixture.getSession();
            const { page } = session;
            await openPdfInApp(page, documentPath, LARGE_PDF_TIMEOUT_MS);
            await waitForPdfLoaded(page, LARGE_PDF_TIMEOUT_MS);
            await waitForViewerInteractive(page, LARGE_PDF_TIMEOUT_MS);
            await openAnnotationsTab(page, 30_000);
            await setupScrollToPage(page, PAGE_NUMBER);
            const textSpan = await waitForSelectableTextSpanIndex(page);

            const beforeHighlight = await readCanonicalEntities(page);
            await createCanonicalTextMarkup(page, 'Highlight', {
                startPage: PAGE_NUMBER,
                startSpan: textSpan,
                endPage: PAGE_NUMBER,
                endSpan: textSpan,
            });
            await clearTextSelection(page);
            const highlight = await waitForNewEntity(page, 'text-markup', beforeHighlight);
            const highlightSaveMs = await saveWithinBudget(page, 'Highlight save');

            const rectangle = await drawRectangle(page);
            const rectangleSaveMs = await saveWithinBudget(page, 'Rectangle save');

            const text = `large pdf additive text box ${Date.now()}`;
            const textBoxId = await createCanonicalTextBoxWithPointer(
                page,
                text,
                {
                    x: 0.6,
                    y: 0.7,
                },
                PAGE_NUMBER,
            );
            const textBoxSaveMs = await saveWithinBudget(page, 'Text box save');

            const beforeNote = await readCanonicalEntities(page);
            await createStickyNoteWithPointer(page, 'large PDF move witness', { x: 0.72, y: 0.24 }, PAGE_NUMBER);
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            const note = await waitForNewEntity(page, 'note', beforeNote);
            await saveWithinBudget(page, 'Note save before move');
            await clickAnnotationTool(page, 'Select');
            const noteSelector = `.editor-pane.is-active .pdf-annotation-editor-note[data-annotation-id="${note.id}"]`;
            const clearPoint = await page.$eval('.editor-pane.is-active .page_container[data-page="1"]', (element) => {
                const rect = element.getBoundingClientRect();
                return { x: rect.left + rect.width * 0.24, y: rect.top + rect.height * 0.76 };
            });
            await page.mouse.click(clearPoint.x, clearPoint.y);
            await page.waitForFunction(
                (selector) => !document.querySelector(selector)?.classList.contains('is-selected'),
                {},
                noteSelector,
            );
            const beforeMove = await page.$eval(noteSelector, (element) => {
                const noteElement = element as HTMLElement;
                const bounds = noteElement.getBoundingClientRect();
                return {
                    x: bounds.left + bounds.width / 2,
                    y: bounds.top + bounds.height / 2,
                    left: noteElement.style.left,
                    top: noteElement.style.top,
                };
            });
            await page.mouse.move(beforeMove.x, beforeMove.y);
            await page.mouse.down();
            await page.mouse.move(beforeMove.x + 110, beforeMove.y + 70, { steps: 8 });
            await page.mouse.up();
            await page.waitForFunction(
                (selector, left) => (document.querySelector<HTMLElement>(selector)?.style.left ?? left) !== left,
                {},
                noteSelector,
                beforeMove.left,
            );
            const moved = await page.$eval(noteSelector, (element) => ({
                left: (element as HTMLElement).style.left,
                top: (element as HTMLElement).style.top,
            }));
            await saveWithinBudget(page, 'Moved note save');

            const timings = {
                highlightSaveMs,
                rectangleSaveMs,
                textBoxSaveMs,
            };
            console.info(`[large-pdf additive saves] ${JSON.stringify(timings)}`);
            // The first save lands while the document's opening read is still
            // running. It reads back only its own page, as later saves do; the
            // whole document is read once the save lets go.
            expect(highlightSaveMs, JSON.stringify(timings)).toBeLessThan(PAGE_LOCAL_READBACK_SAVE_MS);
            expect(rectangleSaveMs, JSON.stringify(timings)).toBeLessThan(PAGE_LOCAL_READBACK_SAVE_MS);
            expect(textBoxSaveMs, JSON.stringify(timings)).toBeLessThan(PAGE_LOCAL_READBACK_SAVE_MS);
            // A save that lands before the open-time read of the whole document
            // finishes must still leave every annotation of the document listed.
            await waitForWholeAnnotationInventory(page);
            const savedCount = await readPanelAnnotationCount(page);
            expect(savedCount, 'The annotations panel shows a count after the saves').not.toBeNull();

            await waitForCrashCheckpointPath(session.name, realpathSync(documentPath));
            const restarted = await sessionFixture.restart({
                clean: false,
                hard: true,
            });
            expect(restarted).not.toBeNull();
            const restartedPage = restarted!.page;
            await waitForRestoredDocument(restartedPage, documentPath);
            await expectCleanAnnotationHydration(restartedPage);
            await restartedPage.waitForFunction(
                (position) =>
                    Array.from(
                        document.querySelectorAll<HTMLElement>(
                            '.editor-pane.is-active .page_container[data-page="1"] .pdf-annotation-editor-note',
                        ),
                    ).some(
                        (element) =>
                            Math.abs(parseFloat(element.style.left) - parseFloat(position.left)) < 0.1 &&
                            Math.abs(parseFloat(element.style.top) - parseFloat(position.top)) < 0.1,
                    ),
                {},
                moved,
            );
            await openAnnotationsTab(restartedPage, 30_000);
            await expect.poll(() => readPanelAnnotationCount(restartedPage), { timeout: 60_000 }).toBe(savedCount);
            await expect
                .poll(
                    async () => {
                        const entities = await readCanonicalEntities(restartedPage);
                        return {
                            highlight: entities.some((entity) => entity.id === highlight.id && entity.kind === 'text-markup'),
                            // A shape is saved under its stable key, which a reopened document names it by.
                            rectangle: entities.some(
                                (entity) => entity.kind === 'shape' && [rectangle.id, `evb-shape:${rectangle.id}`].includes(entity.id),
                            ),
                            textBox: entities.some((entity) => entity.id === textBoxId && entity.text === text),
                        };
                    },
                    { timeout: 60_000 },
                )
                .toEqual({
                    highlight: true,
                    rectangle: true,
                    textBox: true,
                });
        },
        LARGE_PDF_TIMEOUT_MS * 2,
    );
});
