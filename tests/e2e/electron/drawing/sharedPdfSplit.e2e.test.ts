import { appendFile, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { delay } from 'es-toolkit/promise';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts } from 'pdf-lib';
import type { Page } from 'puppeteer-core';
import { afterEach, describe, expect, it, onTestFinished } from 'vitest';
import { pdfViewerDomSelectors } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import {
    createCanonicalAnnotationSurfaceFixturePdf,
    createMultiPageTextFixturePdf,
    createOutlinePageLabelFixturePdf,
    fixtureBookmark,
    readPdfMetadataWithQpdf,
    readPdfPageSnapshots,
    readPdfTextAnnotationRecords,
} from '@tests/e2e/electron/helpers/fixtures';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { createCanonicalTextBoxWithPointer, selectAllFocusedAnnotationText } from '@tests/e2e/electron/helpers/viewerAnnotations';
import { clickAsUser, clickFoundAsUser, activateMenuItemAsUser } from '@tests/e2e/electron/helpers/userInput';
import {
    goToPageViaToolbar,
    openAnnotationsTab,
    openDocumentSidebarTab,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { activatePaneByTab, createNewWorkspaceTab, splitActiveTabFromTabMenu } from '@tests/e2e/electron/helpers/workspaceTabs';
import {
    requireWorkspaceCommand,
    getLatestAutomationEventId,
    waitForAutomationEvent,
    type IWorkspaceExposeProbeWindow,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import { sessionDir } from '@scripts/electron-run/electronRunSessionPaths';

// Issue #845, owner-approved design R5: Split shows one document in two views.
// The views share annotations, undo, dirty state and save; each keeps its own
// page, scroll position and zoom. Every action below is trusted mouse or
// keyboard input, and every check reads what a person sees in a pane: the
// status bar, the tab, the page layout, the rendered annotation, the
// annotations list, a dialog, and finally the saved bytes.

const TIMEOUT_MS = 240_000;
const SETTLE_TIMEOUT_MS = 20_000;
// Behavior contract R3: the anchor stays put within device-pixel rounding.
const ANCHOR_TOLERANCE_PX = 1;

interface IPoint {
    x: number;
    y: number;
}

interface IPaneView {
    showsStart: boolean;
    active: boolean;
    /** The window's status bar belongs to the active pane; other panes read null. */
    statusPath: string | null;
    saveDotLabel: string | null;
    /** Rendered width of the page at the viewport center: the pane's zoom as a person sees it. */
    pageWidthPx: number | null;
    tabLabel: string | null;
    tabDirty: boolean;
    centerPage: number | null;
    centerOffsetPx: number | null;
    renderedTexts: string[];
    listedTexts: string[];
    /** The text layer of the page at the viewport center, once it is ready. */
    centerText: string | null;
    /** The highest page number the pane lays out: its page count. */
    pageCount: number;
}

let session: IElectronE2ESession | null = null;

// T4: a page edit is visible in every linked view, including its painted rail.

afterEach(async () => {
    await session?.stop({ preserveArtifacts: true });
    session = null;
});

function paneSelector(paneId: string) {
    return `.editor-pane[data-editor-pane-id="${paneId}"]`;
}

async function centerOf(page: Page, selector: string): Promise<IPoint> {
    const point = await page.$eval(selector, (element) => {
        const rect = element.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0
            ? {
                  x: rect.left + rect.width / 2,
                  y: rect.top + rect.height / 2,
              }
            : null;
    });
    if (!point) {
        throw new Error(`${selector} has no visible box`);
    }
    return point;
}

async function clickToolbarButton(page: Page, label: string) {
    await clickFoundAsUser(
        page,
        (name: string) =>
            Array.from(document.querySelectorAll<HTMLButtonElement>('#editor-global-toolbar-host button[aria-label]')).find((button) => {
                const ariaLabel = button.getAttribute('aria-label') ?? '';
                return (ariaLabel === name || ariaLabel.startsWith(`${name} (`)) && !button.disabled;
            }),
        label,
        { description: `toolbar ${label}` },
    );
}

async function paneIds(page: Page) {
    return page.$$eval('.editor-pane', (panes) => panes.map((pane) => (pane as HTMLElement).dataset.editorPaneId ?? ''));
}

function readPaneView(page: Page, paneId: string): Promise<IPaneView> {
    return page.$eval(paneSelector(paneId), (pane) => {
        const textOf = (element: Element | null | undefined) => element?.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim() ?? null;
        const viewport = pane.querySelector<HTMLElement>('#pdf-viewer');
        const viewportRect = viewport?.getBoundingClientRect() ?? null;
        const centerY = viewportRect ? viewportRect.top + viewportRect.height / 2 : 0;
        const centerPage = viewportRect
            ? (Array.from(pane.querySelectorAll<HTMLElement>('#pdf-viewer .page_container[data-page]')).find((container) => {
                  const rect = container.getBoundingClientRect();
                  return rect.height > 0 && rect.top <= centerY && rect.bottom >= centerY;
              }) ?? null)
            : null;
        const tab = pane.querySelector<HTMLElement>('.tab.is-active[data-tab-id]');
        const active = pane.classList.contains('is-active');
        const status = document.querySelector('#editor-global-status-host');
        return {
            showsStart: Array.from(pane.querySelectorAll<HTMLElement>('.start-open-panel')).some(
                (panel) => panel.getBoundingClientRect().width > 0,
            ),
            active,
            statusPath: active ? textOf(status?.querySelector('.status-bar-path')) || null : null,
            saveDotLabel: active ? (status?.querySelector('.status-save-dot-button')?.getAttribute('aria-label') ?? null) : null,
            pageWidthPx: centerPage ? centerPage.getBoundingClientRect().width : null,
            tabLabel: textOf(tab?.querySelector('.tab-label')),
            tabDirty: tab?.classList.contains('is-dirty') ?? false,
            centerPage: centerPage ? Number(centerPage.dataset.page) : null,
            centerOffsetPx: centerPage ? centerY - centerPage.getBoundingClientRect().top : null,
            renderedTexts: Array.from(pane.querySelectorAll('.pdf-annotation-editor-layer [data-annotation-kind="text-box"]'))
                .map((element) => textOf(element) ?? '')
                .filter(Boolean),
            listedTexts: Array.from(pane.querySelectorAll('.notes-list .note-item'))
                .map((element) => textOf(element) ?? '')
                .filter(Boolean),
            centerText: textOf(centerPage?.querySelector('.text-layer[data-pdf-text-layer-ready="true"]')) || null,
            pageCount: Math.max(
                0,
                ...Array.from(pane.querySelectorAll<HTMLElement>('#pdf-viewer .page_container[data-page]')).map(
                    (container) => Number(container.dataset.page) || 0,
                ),
            ),
        };
    });
}

/** Waits until the pane shows what `accept` requires, then returns that view. */
async function waitForPaneView(page: Page, paneId: string, label: string, accept: (view: IPaneView) => boolean) {
    const deadline = Date.now() + SETTLE_TIMEOUT_MS;
    let view = await readPaneView(page, paneId);
    while (!accept(view) && Date.now() < deadline) {
        await delay(100);
        view = await readPaneView(page, paneId);
    }
    if (!accept(view)) {
        throw new Error(`${label}: ${JSON.stringify(view)}`);
    }
    return view;
}

/** Like waitForPaneView, once the view has also stopped moving. */
async function waitForSteadyPaneView(page: Page, paneId: string, label: string, accept: (view: IPaneView) => boolean) {
    const deadline = Date.now() + SETTLE_TIMEOUT_MS;
    let previous = await waitForPaneView(page, paneId, label, accept);
    while (Date.now() < deadline) {
        // Two readings a painted frame apart: a scroll still in flight moves between them.
        await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
        const view = await waitForPaneView(page, paneId, label, accept);
        if (view.centerPage === previous.centerPage && view.centerOffsetPx === previous.centerOffsetPx) {
            return view;
        }
        previous = view;
    }
    throw new Error(`${label}: the view did not come to rest: ${JSON.stringify(previous)}`);
}

interface IPlacement {
    centerPage: number | null;
    centerOffsetPx: number | null;
    pageWidthPx: number | null;
}

function placementOf(view: IPaneView): IPlacement {
    return {
        centerPage: view.centerPage,
        centerOffsetPx: view.centerOffsetPx,
        pageWidthPx: view.pageWidthPx,
    };
}

function sameWidth(left: number | null, right: number | null) {
    return left !== null && right !== null && Math.abs(left - right) <= ANCHOR_TOLERANCE_PX;
}

function keepsPlacement(view: IPaneView, placement: IPlacement) {
    return (
        view.centerPage === placement.centerPage &&
        sameWidth(view.pageWidthPx, placement.pageWidthPx) &&
        view.centerOffsetPx !== null &&
        placement.centerOffsetPx !== null &&
        Math.abs(view.centerOffsetPx - placement.centerOffsetPx) <= ANCHOR_TOLERANCE_PX
    );
}

function containsAll(texts: string[], expected: string[]) {
    return expected.every((text) => texts.some((candidate) => candidate.includes(text)));
}

function containsNone(texts: string[], unexpected: string[]) {
    return unexpected.every((text) => texts.every((candidate) => !candidate.includes(text)));
}

function countSaveEvents(page: Page, afterEventId: number) {
    return page.evaluate(
        (after: number) =>
            (window as IWorkspaceExposeProbeWindow).__evbTestApi
                ?.getAutomationEvents?.()
                .filter((event) => event.type === 'save-committed' && event.id > after).length ?? 0,
        afterEventId,
    );
}

// At least one step, so the view has a custom zoom that a narrower pane keeps
// (a fit mode re-fits when the pane width changes, behavior contract R3).
async function zoomInUntilPageFillsViewport(page: Page, paneId: string) {
    for (let step = 0; step < 12; step += 1) {
        const fills =
            step > 0 &&
            (await page.$eval(paneSelector(paneId), (pane) => {
                const viewport = pane.querySelector<HTMLElement>('#pdf-viewer');
                const firstPage = pane.querySelector<HTMLElement>('#pdf-viewer .page_container[data-page]');
                return Boolean(
                    viewport && firstPage && firstPage.getBoundingClientRect().height > viewport.getBoundingClientRect().height * 1.2,
                );
            }));
        if (fills) {
            return;
        }
        const before = await readPaneView(page, paneId);
        await clickToolbarButton(page, 'Zoom In');
        await waitForPaneView(
            page,
            paneId,
            'Zoom In enlarges the page',
            (view) => (view.pageWidthPx ?? 0) > (before.pageWidthPx ?? Infinity) + ANCHOR_TOLERANCE_PX,
        );
    }
    throw new Error('Zoom In never made a page taller than the viewport');
}

/**
 * Undoes a text box edit from the active view. As in a single view, that is
 * two transactions: the first empties the box, the second removes it.
 */
async function undoTextBoxEdit(page: Page, activePane: string, otherPane: string, text: string) {
    const before = await readPaneView(page, activePane);
    await clickToolbarButton(page, 'Undo');
    await waitForPaneView(
        page,
        activePane,
        `the first undo empties the ${text} box`,
        (view) => containsNone(view.listedTexts, [text]) && view.listedTexts.length === before.listedTexts.length,
    );
    await clickToolbarButton(page, 'Undo');
    for (const paneId of [activePane, otherPane]) {
        await waitForPaneView(
            page,
            paneId,
            `the second undo removes the ${text} box from ${paneId}`,
            (view) => containsNone(view.renderedTexts, [text]) && view.listedTexts.length === before.listedTexts.length - 1,
        );
    }
}

/** Numbers every page of the active pane's document through its Pages panel. */
// Selects the focused field's text. On macOS a synthetic Cmd+A does not run
// Select All by itself, so the key carries the editing command.
async function selectAllInFocusedField(page: Page) {
    const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
    await page.keyboard.down(modifier);
    try {
        await page.keyboard.press('KeyA', { commands: ['selectAll'] });
    } finally {
        await page.keyboard.up(modifier);
    }
}

async function numberPagesWithPrefix(page: Page, paneId: string, prefix: string) {
    await openDocumentSidebarTab(page, 'Pages');
    const prefixInput = `${paneSelector(paneId)} #page-label-prefix-input`;
    const disclosure = `${paneSelector(paneId)} .pdf-sidebar-pages-disclosure`;
    if ((await page.$eval(disclosure, (button) => button.getAttribute('aria-expanded'))) !== 'true') {
        await clickAsUser(page, disclosure);
    }
    await clickAsUser(page, prefixInput);
    await page.waitForFunction(
        (selector: string) => document.activeElement === document.querySelector(selector),
        { timeout: SETTLE_TIMEOUT_MS },
        prefixInput,
    );
    // Replace whatever prefix the field still shows.
    await selectAllInFocusedField(page);
    await page.keyboard.type(prefix);
    await page.waitForFunction(
        (selector: string, expected: string) => document.querySelector<HTMLInputElement>(selector)?.value === expected,
        { timeout: SETTLE_TIMEOUT_MS },
        prefixInput,
        prefix,
    );
    await clickAsUser(page, `${paneSelector(paneId)} .pdf-sidebar-pages-primary-button`);
    await waitForPaneView(page, paneId, 'numbering the pages leaves unsaved changes', (view) => view.tabDirty);
}

function thumbnailSelector(paneId: string, pageNumber: number) {
    return `${paneSelector(paneId)} .pdf-thumbnails [data-thumbnail-page="${pageNumber}"]`;
}

function thumbnailSelectionToggleSelector(paneId: string, pageNumber: number) {
    return `${thumbnailSelector(paneId, pageNumber)} .pdf-thumbnail-selection-toggle`;
}

function readSelectedThumbnailPages(page: Page, paneId: string) {
    return page.$$eval(`${paneSelector(paneId)} .pdf-thumbnails [data-thumbnail-page]`, (rows) =>
        rows
            .filter((row) => row.querySelector('.pdf-thumbnail-selection-toggle[aria-pressed="true"]') !== null)
            .map((row) => Number((row as HTMLElement).dataset.thumbnailPage))
            .filter((pageNumber) => Number.isInteger(pageNumber))
            .sort((left, right) => left - right),
    );
}

async function waitForSelectedThumbnailPages(page: Page, paneId: string, expected: number[], label: string) {
    const expectedKey = expected.join(',');
    try {
        await page.waitForFunction(
            (selector: string, key: string) => {
                const selected = Array.from(document.querySelectorAll<HTMLElement>(selector))
                    .filter((row) => row.querySelector('.pdf-thumbnail-selection-toggle[aria-pressed="true"]') !== null)
                    .map((row) => Number(row.dataset.thumbnailPage))
                    .filter((pageNumber) => Number.isInteger(pageNumber))
                    .sort((left, right) => left - right);
                return selected.join(',') === key;
            },
            { timeout: SETTLE_TIMEOUT_MS },
            `${paneSelector(paneId)} .pdf-thumbnails [data-thumbnail-page]`,
            expectedKey,
        );
    } catch (error) {
        throw new Error(`${label}: expected [${expectedKey}], got ${JSON.stringify(await readSelectedThumbnailPages(page, paneId))}`, {
            cause: error,
        });
    }
}

async function clickSelectionBarAction(page: Page, paneId: string, label: string) {
    await clickFoundAsUser(
        page,
        ({ selector, action }: { selector: string; action: string }) =>
            Array.from(document.querySelectorAll<HTMLButtonElement>(`${selector} .page-selection-bar-button[aria-label]`)).find(
                (button) => button.getAttribute('aria-label') === action && !button.disabled && button.getBoundingClientRect().width > 0,
            ),
        {
            selector: paneSelector(paneId),
            action: label,
        },
        { description: `${paneId} selection bar ${label}` },
    );
}

async function readVisibleToasts(page: Page) {
    return page.$$eval('.app-toast', (toasts) =>
        toasts.filter((toast) => toast.getBoundingClientRect().width > 0).map((toast) => (toast as HTMLElement).innerText.trim()),
    );
}

function bookmarkRowsSelector(paneId: string) {
    return `${paneSelector(paneId)} .pdf-bookmark-item-row, ${paneSelector(paneId)} .document-bookmark-item__row`;
}

/** The bookmark titles a pane's Bookmarks panel shows, in order. */
function readBookmarkTitles(page: Page, paneId: string) {
    return page.$$eval(bookmarkRowsSelector(paneId), (rows) =>
        rows.filter((row) => row.getBoundingClientRect().width > 0).map((row) => row.textContent?.trim() ?? ''),
    );
}

/** Waits until the pane's Bookmarks panel lists `includes` and, if given, exactly `count` rows. */
async function waitForBookmarkTitles(
    page: Page,
    paneId: string,
    label: string,
    expected: {
        includes?: string;
        count?: number;
    },
) {
    try {
        await page.waitForFunction(
            (selector: string, includes: string | null, count: number | null) => {
                const titles = Array.from(document.querySelectorAll(selector))
                    .filter((row) => row.getBoundingClientRect().width > 0)
                    .map((row) => row.textContent?.trim() ?? '');
                return (includes === null || titles.includes(includes)) && (count === null || titles.length === count);
            },
            { timeout: SETTLE_TIMEOUT_MS },
            bookmarkRowsSelector(paneId),
            expected.includes ?? null,
            expected.count ?? null,
        );
    } catch (error) {
        throw new Error(`${label}: ${JSON.stringify(await readBookmarkTitles(page, paneId))}`, { cause: error });
    }
    return readBookmarkTitles(page, paneId);
}

/** Renames a bookmark in a pane's Bookmarks panel through its context menu, as a person does. */
async function renameBookmark(page: Page, paneId: string, from: string, to: string) {
    const pane = paneSelector(paneId);
    await waitForBookmarkTitles(page, paneId, `the ${paneId} panel lists ${from}`, { includes: from });
    if (!(await page.$(`${pane} .pdf-bookmarks-tree`))) {
        await page.waitForSelector(`${pane} .document-bookmarks-toolbar__actions button`, {
            visible: true,
            timeout: SETTLE_TIMEOUT_MS,
        });
        await clickAsUser(page, `${pane} .document-bookmarks-toolbar__actions button`);
        await page.waitForSelector(`${pane} .pdf-bookmarks-tree`, { timeout: SETTLE_TIMEOUT_MS });
    }
    await clickFoundAsUser(
        page,
        ({ selector, title }: { selector: string; title: string }) =>
            Array.from(document.querySelectorAll<HTMLElement>(`${selector} .pdf-bookmark-item-row`)).find(
                (candidate) => candidate.textContent?.trim() === title,
            ),
        {
            selector: pane,
            title: from,
        },
        {
            description: `bookmark row ${from}`,
            button: 'right',
        },
    );
    await clickFoundAsUser(
        page,
        () =>
            Array.from(document.querySelectorAll<HTMLElement>('.bookmarks-context-menu .pdf-context-menu__action')).find(
                (action) => action.getBoundingClientRect().width > 0,
            ),
        null,
        { description: 'bookmark Rename' },
    );
    const input = `${pane} .pdf-bookmark-item-input`;
    await page.waitForFunction(
        (selector: string) => document.activeElement === document.querySelector(selector),
        { timeout: SETTLE_TIMEOUT_MS },
        input,
    );
    await selectAllInFocusedField(page);
    await page.keyboard.type(to);
    await page.keyboard.press('Enter');
    await waitForBookmarkTitles(page, paneId, `the ${paneId} panel shows the renamed bookmark`, { includes: to });
}

async function saveFromToolbar(page: Page, pdfPath: string) {
    const saveBaseline = await getLatestAutomationEventId(page);
    await clickToolbarButton(page, 'Save');
    await waitForAutomationEvent(page, 'save-committed', {
        afterEventId: saveBaseline,
        path: pdfPath,
        timeoutMs: 60_000,
    });
}

interface IDraftSaveWindow extends Window {
    __draftSavePublication?: {
        path: string | null;
        release: () => void;
    };
}

const ACTIVE_PANE = '.editor-pane.is-active';
const ACTIVE_WORKSPACE = `${ACTIVE_PANE} .workspace-host[data-workspace-active="true"]`;
const NOTE_CARD = '.notes-list .note-item[data-annotation-kind="note"] .note-item-content';
const NOTE_DRAFT = `${ACTIVE_WORKSPACE} textarea.note-window__textarea`;
const TEXT_BOX = '.pdf-annotation-editor-layer [data-annotation-kind="text-box"]';
const DRAFT_A = 'Draft A captured by Save';
const DRAFT_B = 'Draft B typed during Save';
const SAVE_TIMEOUT_MS = 60_000;
const DROP_INPUT_TIMEOUT_MS = 5_000;

async function holdDraftSavePublication(page: Page) {
    // Use the same native publication seam as savePipeline.e2e.test.ts. The
    // writer has already staged the real file from the captured edits here.
    await page.evaluate(() => {
        const target = window as IDraftSaveWindow;
        const publication = {
            path: null as string | null,
            release: () => {},
        };
        const held = new Promise<void>((resolve) => {
            publication.release = resolve;
        });
        target.__draftSavePublication = publication;
        target.__stagedPdfNativeMutationCommitBarrierForAutomation = async (artifact) => {
            publication.path = artifact.path;
            await held;
        };
    });
    return {
        async stagedPath() {
            const handle = await page.waitForFunction(() => (window as IDraftSaveWindow).__draftSavePublication?.path || false, {
                timeout: SAVE_TIMEOUT_MS,
            });
            try {
                const path = await handle.jsonValue();
                if (!path) {
                    throw new Error('Save did not stage a PDF');
                }
                return path;
            } finally {
                await handle.dispose();
            }
        },
        async release() {
            await page.evaluate(() => {
                const target = window as IDraftSaveWindow;
                target.__draftSavePublication?.release();
                delete target.__draftSavePublication;
                delete target.__stagedPdfNativeMutationCommitBarrierForAutomation;
            });
        },
    };
}

async function openDraftSaveFixture(caseName: string, extraEnv: Record<string, string> = {}) {
    const key = `draft-save-${caseName}-${Date.now()}`;
    const path = await createCanonicalAnnotationSurfaceFixturePdf(`${key}.pdf`);
    onTestFinished(() => rm(path, { force: true }));
    const started = await startElectronE2ESession(`e2e-${key}`, {
        clean: true,
        initialOpenPaths: [path],
        extraEnv,
    });
    session = started;
    await waitForPdfLoaded(started.page);
    await waitForViewerInteractive(started.page);
    return {
        ...started,
        path,
    };
}

async function openNoteDraft(page: Page) {
    await openAnnotationsTab(page);
    await clickAsUser(page, `${ACTIVE_WORKSPACE} ${NOTE_CARD}`, { count: 2 });
    await page.waitForSelector(NOTE_DRAFT, { visible: true, timeout: SETTLE_TIMEOUT_MS });
}

async function typeDraft(page: Page, selector: string, text: string) {
    await clickAsUser(page, selector);
    await selectAllFocusedAnnotationText(page);
    await page.keyboard.type(text);
    await expectVisibleDraft(page, selector, text);
    await page.waitForSelector(`${ACTIVE_PANE} .tab.is-active.is-dirty`, {
        visible: true,
        timeout: SETTLE_TIMEOUT_MS,
    });
}

async function expectVisibleDraft(page: Page, selector: string, text: string) {
    await page.waitForSelector(selector, { visible: true, timeout: SETTLE_TIMEOUT_MS });
    expect(
        await page.$eval(selector, (element) =>
            element instanceof HTMLTextAreaElement ? element.value : element.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim(),
        ),
        'visible draft',
    ).toBe(text);
}

async function expectSavedDraft(path: string, subtype: '/Text' | '/FreeText', expected: string) {
    const records = await readPdfTextAnnotationRecords(path);
    expect(
        records.filter((record) => record.subtype === subtype).map((record) => record.contents),
        `reopened ${subtype} Contents in ${basename(path)}`,
    ).toEqual([expected]);
}

async function saveDraftFromMenu(page: Page) {
    // The button reflects whether the focused editor has admitted the input
    // as a change. Invoke the actual File > Save accelerator with focus intact.
    await page.waitForSelector('button.save-split-primary:not(:disabled)', {
        visible: true,
        timeout: SETTLE_TIMEOUT_MS,
    });
    await activateMenuItemAsUser(page, { accelerator: 'CmdOrCtrl+S' });
}

async function waitForFirstNoteSave(page: Page, path: string, afterEventId: number) {
    // A background Save has no visible toolbar. Its completion event or
    // visible failure toast tells us when to read the destination.
    await page.waitForFunction(
        (pdfPath: string, after: number) => {
            const normalize = (value: string) => value.replaceAll('\\', '/').toLowerCase();
            const saved = window.__evbTestApi
                ?.getAutomationEvents()
                .some(
                    (event) =>
                        event.type === 'save-committed' &&
                        event.id > after &&
                        typeof event.detail.path === 'string' &&
                        normalize(event.detail.path) === normalize(pdfPath),
                );
            return (
                saved ||
                Array.from(document.querySelectorAll<HTMLElement>('.app-toast')).some(
                    (toast) =>
                        toast.getBoundingClientRect().width > 0 &&
                        toast.innerText.includes('The document changed before the save finished'),
                )
            );
        },
        { timeout: SAVE_TIMEOUT_MS },
        path,
        afterEventId,
    );
}

async function saveNewerDraft(page: Page, path: string, subtype: '/Text' | '/FreeText') {
    expect(await page.$(`${ACTIVE_PANE} .tab.is-active.is-dirty`), 'newer draft stays dirty').not.toBeNull();
    const saveBaseline = await getLatestAutomationEventId(page);
    await saveDraftFromMenu(page);
    await waitForAutomationEvent(page, 'save-committed', {
        afterEventId: saveBaseline,
        path,
        timeoutMs: SAVE_TIMEOUT_MS,
    });
    await expectSavedDraft(path, subtype, DRAFT_B);
    expect(await page.$(`${ACTIVE_PANE} .tab.is-active.is-dirty`), 'second Save clears the dirty dot').toBeNull();
}

async function copyDraftSave(path: string, count: 'first' | 'second') {
    // Use distinct paths so each viewer reopen reads the saved bytes afresh.
    const copy = join(dirname(path), `${count}-save-${basename(path)}`);
    onTestFinished(() => rm(copy, { force: true }));
    await writeFile(copy, await readFile(path));
    return copy;
}

async function expectDraftOnReopen(page: Page, path: string, subtype: '/Text' | '/FreeText', text: string) {
    const viewer = `${ACTIVE_WORKSPACE} [data-document-viewer-chassis-viewport][data-open-surface-phase="ready"]`;
    const fileName = basename(path);
    await waitForViewerInteractive(page, DROP_INPUT_TIMEOUT_MS);
    const point = await waitForViewerDropPoint(page, viewer);
    await page.mouse.move(point.x, point.y);
    const client = await page.createCDPSession();
    const delivery = await page.evaluateHandle(
        (selector: string, { x, y }: IPoint) => {
            const aimedTarget = document.elementFromPoint(x, y);
            if (!aimedTarget?.matches('[data-pdf-page-track]') || !aimedTarget.closest(selector)) {
                throw new Error('The PDF viewer gutter moved before the drag entered');
            }
            const received: Partial<
                Record<
                    string,
                    {
                        trusted: boolean;
                        aimed: boolean;
                        target: string | null;
                        types: string[];
                        files: string[];
                        consumed: boolean;
                    }
                >
            > = {};
            const observe = (event: DragEvent) => {
                const target = event.target;
                received[event.type] = {
                    trusted: event.isTrusted,
                    aimed: target === aimedTarget && !!aimedTarget.closest(selector),
                    target: target instanceof Element ? (target.getAttribute('class') ?? target.tagName) : null,
                    types: Array.from(event.dataTransfer?.types ?? []),
                    files: Array.from(event.dataTransfer?.files ?? [], (file) => file.name),
                    // The shell registers its capture listener before this observer.
                    consumed: event.defaultPrevented,
                };
            };
            const events = ['dragenter', 'dragover', 'drop'] as const;
            events.forEach((type) => window.addEventListener(type, observe, { capture: true, passive: true }));
            return {
                received,
                stop() {
                    events.forEach((type) => window.removeEventListener(type, observe, true));
                },
            };
        },
        viewer,
        point,
    );
    try {
        const data = {
            items: [],
            files: [path],
            dragOperationsMask: 1,
        };
        await client.send('Input.dispatchDragEvent', { type: 'dragEnter', ...point, data });
        await client.send('Input.dispatchDragEvent', { type: 'dragOver', ...point, data });
        const acceptedFileInput = {
            trusted: true,
            aimed: true,
            types: expect.arrayContaining(['Files']),
            consumed: true,
        };
        const { dragenter, dragover } = await delivery.evaluate((observer) => observer.received);
        expect(
            dragover,
            `the ready viewer consumed the trusted file dragover (last dragenter: ${JSON.stringify(dragenter)})`,
        ).toMatchObject(acceptedFileInput);
        await client.send('Input.dispatchDragEvent', { type: 'drop', ...point, data });
        expect(
            await delivery.evaluate((observer) => observer.received.drop),
            'the ready viewer consumed the trusted file drop',
        ).toMatchObject({
            ...acceptedFileInput,
            files: [fileName],
        });
    } finally {
        await delivery.evaluate((observer) => observer.stop());
        await delivery.dispose();
        await client.detach();
    }
    await page.waitForFunction(
        (selector: string, fileName: string) => document.querySelector(selector)?.textContent?.trim() === fileName,
        { timeout: SETTLE_TIMEOUT_MS },
        `${ACTIVE_PANE} .tab.is-active .tab-label`,
        fileName,
    );
    await waitForViewerInteractive(page);
    if (subtype === '/Text') {
        await openNoteDraft(page);
        await expectVisibleDraft(page, NOTE_DRAFT, text);
    } else {
        await expectVisibleDraft(page, `${ACTIVE_WORKSPACE} ${TEXT_BOX}`, text);
    }
}

async function waitForViewerDropPoint(page: Page, selector: string): Promise<IPoint> {
    const handle = await page
        .waitForFunction(
            (viewerSelector: string) => {
                const viewport = document.querySelector(viewerSelector);
                const track = viewport?.querySelector('[data-pdf-page-track]');
                if (!viewport || !track) {
                    return false;
                }
                const box = viewport.getBoundingClientRect();
                const trackBox = track.getBoundingClientRect();
                const { paddingLeft, paddingRight } = getComputedStyle(track);
                const gutterPoints = [
                    trackBox.left + Number.parseFloat(paddingLeft) / 2,
                    trackBox.right - Number.parseFloat(paddingRight) / 2,
                ];
                // Aim beside the page. Its text and annotation layers can swap after
                // Save, and Chromium emits dragenter instead of dragover at a new hit.
                for (const vertical of [0.5, 0.2, 0.8]) {
                    for (const x of gutterPoints) {
                        const y = box.top + box.height * vertical;
                        if (document.elementFromPoint(x, y) === track) {
                            return { x, y };
                        }
                    }
                }
                return false;
            },
            { timeout: DROP_INPUT_TIMEOUT_MS },
            selector,
        )
        .catch((cause) => {
            throw new Error('No exposed drop point in the ready viewer', { cause });
        });
    try {
        const point = await handle.jsonValue();
        if (!point) {
            throw new Error('No exposed drop point in the ready viewer');
        }
        return point;
    } finally {
        await handle.dispose();
    }
}

describe('#1601 step 3 Save publication', () => {
    it.each([{ scenario: 'in the same tab', switchTab: false }])(
        'keeps the newer note draft dirty $scenario',
        async ({ switchTab }) => {
            const fixture = await openDraftSaveFixture(switchTab ? 'switch' : 'note');
            const { page, path } = fixture;
            if (switchTab) {
                await createNewWorkspaceTab(fixture);
                await clickAsUser(page, `${ACTIVE_PANE} .tab:not(.is-active)[data-tab-id]`);
                await waitForViewerInteractive(page);
            }
            const noteTab = await page.$eval(
                `${ACTIVE_PANE} .tab.is-active[data-tab-id]`,
                (tab) => `[data-tab-id="${(tab as HTMLElement).dataset.tabId}"]`,
            );
            await openNoteDraft(page);
            await typeDraft(page, NOTE_DRAFT, DRAFT_A);
            const saveBaseline = await getLatestAutomationEventId(page);
            const publication = await holdDraftSavePublication(page);
            try {
                await saveDraftFromMenu(page);
                await expectSavedDraft(await publication.stagedPath(), '/Text', DRAFT_A);
                await expectSavedDraft(path, '/Text', 'Store-owned note');
                await typeDraft(page, NOTE_DRAFT, DRAFT_B);
                if (switchTab) {
                    const otherTab = `${ACTIVE_PANE} .tab[data-tab-id]:not(${noteTab})`;
                    await clickAsUser(page, otherTab);
                    await page.waitForSelector(`${otherTab}.is-active`, { visible: true, timeout: SETTLE_TIMEOUT_MS });
                }
            } finally {
                await publication.release();
            }
            await waitForFirstNoteSave(page, path, saveBaseline);
            const firstSave = await copyDraftSave(path, 'first');
            if (switchTab) {
                await clickAsUser(page, `${ACTIVE_PANE} .tab${noteTab}`);
                await page.waitForSelector(`${ACTIVE_PANE} .tab${noteTab}.is-active`, { visible: true, timeout: SETTLE_TIMEOUT_MS });
            }
            await expectVisibleDraft(page, NOTE_DRAFT, DRAFT_B);
            await saveNewerDraft(page, path, '/Text');
            const secondSave = await copyDraftSave(path, 'second');
            await expectSavedDraft(firstSave, '/Text', DRAFT_A);
            await expectDraftOnReopen(page, firstSave, '/Text', DRAFT_A);
            await expectDraftOnReopen(page, secondSave, '/Text', DRAFT_B);
        },
        TIMEOUT_MS,
    );

    it(
        'keeps the note draft and refuses to quit when Save publication fails',
        async () => {
            const { page, path } = await openDraftSaveFixture('failed');
            await openNoteDraft(page);
            await typeDraft(page, NOTE_DRAFT, DRAFT_A);
            await activateMenuItemAsUser(page, { accelerator: 'CmdOrCtrl+Q' });
            const publication = await holdDraftSavePublication(page);
            const externalEdit = Buffer.from('\n% external edit during Save\n');
            const original = await readFile(path);
            try {
                await clickFoundAsUser(
                    page,
                    () =>
                        Array.from(document.querySelectorAll('[role="dialog"] button')).find(
                            (button) => button.textContent?.trim() === 'Save changes',
                        ),
                    null,
                    { description: 'Save changes before quitting' },
                );
                await expectSavedDraft(await publication.stagedPath(), '/Text', DRAFT_A);
                await typeDraft(page, NOTE_DRAFT, DRAFT_B);
                // Another writer changes the destination after staging. The real
                // publication must refuse to overwrite these bytes.
                await appendFile(path, externalEdit);
            } finally {
                await publication.release();
            }
            await page.waitForSelector('[aria-label="Last save failed"]', { visible: true, timeout: SAVE_TIMEOUT_MS });
            await page.waitForSelector('button.save-split-primary[aria-busy="false"]', {
                visible: true,
                timeout: SETTLE_TIMEOUT_MS,
            });
            expect(page.isClosed(), 'failed Save refuses to quit').toBe(false);
            expect(await readVisibleToasts(page)).toEqual(
                expect.arrayContaining([expect.stringContaining('The file changed on disk since you opened it.')]),
            );
            expect(await page.$(`${ACTIVE_PANE} .tab.is-active.is-dirty`), 'failed Save retains the dirty dot').not.toBeNull();
            await expectVisibleDraft(page, NOTE_DRAFT, DRAFT_B);
            await expect(readFile(path)).resolves.toEqual(Buffer.concat([original, externalEdit]));
            await expectSavedDraft(path, '/Text', 'Store-owned note');
        },
        TIMEOUT_MS,
    );
});

describe('shared PDF split', () => {
    it(
        'shows one document in two views with shared edits, undo, dirty state and save, and separate placement',
        async () => {
            const stamp = Date.now();
            const pdfPath = await createMultiPageTextFixturePdf(`shared-pdf-split-${stamp}.pdf`, 6);
            session = await startElectronE2ESession(`e2e-shared-pdf-split-${stamp}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            const { page } = session;
            await waitForPdfLoaded(page);
            await waitForViewerInteractive(page);

            // The source view reads page 2, zoomed in until a page is taller than
            // the viewport so the page at the viewport center is unambiguous.
            const [sourcePane] = await paneIds(page);
            await zoomInUntilPageFillsViewport(page, sourcePane!);
            await goToPageViaToolbar(page, 2);
            const atPageTop = await waitForSteadyPaneView(page, sourcePane!, 'source view reads page 2', (view) => view.centerPage === 2);
            // It reads partway down that page: Split keeps the reading point, not only the page (T4).
            const sourceViewport = await centerOf(page, `${paneSelector(sourcePane!)} #pdf-viewer`);
            await page.mouse.move(sourceViewport.x, sourceViewport.y);
            await page.mouse.wheel({ deltaY: 120 });
            const sourceView = await waitForSteadyPaneView(
                page,
                sourcePane!,
                'source view reads further down page 2',
                (view) => view.centerPage === 2 && (view.centerOffsetPx ?? 0) > (atPageTop.centerOffsetPx ?? 0) + 40,
            );

            // Split Right shows the same document at the source's page and zoom.
            await splitActiveTabFromTabMenu(page, 'right');
            const [leftPane, rightPane] = await paneIds(page);
            expect(leftPane).toBe(sourcePane);
            const sourcePlacement = placementOf(
                await waitForPaneView(
                    page,
                    leftPane!,
                    'the source view keeps page 2 through the split',
                    (view) => view.centerPage === 2 && sameWidth(view.pageWidthPx, sourceView.pageWidthPx),
                ),
            );
            const splitView = await waitForPaneView(
                page,
                rightPane!,
                `Split Right must show the source document at its reading point (source center ${String(sourceView.centerOffsetPx)}px into page 2)`,
                (view) =>
                    !view.showsStart &&
                    view.statusPath === sourceView.statusPath &&
                    view.tabLabel === sourceView.tabLabel &&
                    view.centerPage === 2 &&
                    view.centerOffsetPx !== null &&
                    sourceView.centerOffsetPx !== null &&
                    Math.abs(view.centerOffsetPx - sourceView.centerOffsetPx) <= ANCHOR_TOLERANCE_PX,
            );
            expect(
                sameWidth(splitView.pageWidthPx, sourcePlacement.pageWidthPx),
                `split page width ${String(splitView.pageWidthPx)} vs source ${String(sourcePlacement.pageWidthPx)}`,
            ).toBe(true);

            // An edit made in either view appears in both, and both views are dirty.
            const rightText = `SPLIT-RIGHT-${stamp}`;
            const leftText = `SPLIT-LEFT-${stamp}`;
            await createCanonicalTextBoxWithPointer(
                page,
                rightText,
                {
                    x: 0.3,
                    y: 0.3,
                },
                2,
            );
            await waitForPaneView(
                page,
                leftPane!,
                'right edit renders in the left view',
                (view) => containsAll(view.renderedTexts, [rightText]) && view.tabDirty,
            );
            await waitForPaneView(
                page,
                rightPane!,
                'right view is dirty after its edit',
                (view) => view.tabDirty && view.saveDotLabel === 'Save changes',
            );
            await activatePaneByTab(page, leftPane!);
            await createCanonicalTextBoxWithPointer(
                page,
                leftText,
                {
                    x: 0.6,
                    y: 0.6,
                },
                2,
            );
            await waitForPaneView(page, rightPane!, 'left edit renders in the right view', (view) =>
                containsAll(view.renderedTexts, [rightText, leftText]),
            );
            // Placing the text box scrolled the left view to its page; from here
            // on that is the placement it must keep.
            const leftPlacement = placementOf(await readPaneView(page, leftPane!));
            expect(leftPlacement.centerPage).toBe(2);

            // The views diverge: the right view moves to page 4 and zooms in again.
            await activatePaneByTab(page, rightPane!);
            await openAnnotationsTab(page);
            await goToPageViaToolbar(page, 4);
            const rightBeforeZoom = await readPaneView(page, rightPane!);
            await clickToolbarButton(page, 'Zoom In');
            const rightView = await waitForPaneView(
                page,
                rightPane!,
                'right view zooms on its own',
                (view) =>
                    view.centerPage === 4 && (view.pageWidthPx ?? 0) > (rightBeforeZoom.pageWidthPx ?? Infinity) + ANCHOR_TOLERANCE_PX,
            );
            const rightPlacement = placementOf(rightView);
            expect(sameWidth(rightPlacement.pageWidthPx, leftPlacement.pageWidthPx)).toBe(false);
            await waitForPaneView(page, leftPane!, 'left view keeps its page and zoom while the right view moves', (view) =>
                keepsPlacement(view, leftPlacement),
            );

            // Undo in the right view removes the left view's edit from both.
            await undoTextBoxEdit(page, rightPane!, leftPane!, leftText);
            await waitForPaneView(
                page,
                leftPane!,
                'undo from the right view keeps the right edit on the left',
                (view) => containsAll(view.renderedTexts, [rightText]) && containsAll(view.listedTexts, [rightText]),
            );
            await waitForPaneView(
                page,
                rightPane!,
                'undo from the right view keeps the right view in place',
                (view) => containsAll(view.listedTexts, [rightText]) && keepsPlacement(view, rightPlacement),
            );

            // Undo in the left view removes the right view's edit from both.
            await activatePaneByTab(page, leftPane!);
            await undoTextBoxEdit(page, leftPane!, rightPane!, rightText);
            await waitForPaneView(
                page,
                rightPane!,
                'undo from the left view leaves the right list empty in place',
                (view) => view.listedTexts.length === 0 && keepsPlacement(view, rightPlacement),
            );
            const afterUndo = await waitForPaneView(
                page,
                leftPane!,
                'undo from the left view leaves the left view empty in place',
                (view) => view.renderedTexts.length === 0 && view.listedTexts.length === 0 && keepsPlacement(view, leftPlacement),
            );
            expect((await readPaneView(page, rightPane!)).tabDirty).toBe(afterUndo.tabDirty);

            // New edits from both views, then Save from the right view writes once.
            const savedLeftText = `SAVED-LEFT-${stamp}`;
            const savedRightText = `SAVED-RIGHT-${stamp}`;
            await createCanonicalTextBoxWithPointer(
                page,
                savedLeftText,
                {
                    x: 0.4,
                    y: 0.4,
                },
                2,
            );
            await activatePaneByTab(page, rightPane!);
            await createCanonicalTextBoxWithPointer(
                page,
                savedRightText,
                {
                    x: 0.4,
                    y: 0.4,
                },
                4,
            );
            await waitForPaneView(
                page,
                leftPane!,
                'left view lists the right view edit on page 4',
                (view) =>
                    view.tabDirty && containsAll(view.renderedTexts, [savedLeftText]) && containsAll(view.listedTexts, [savedRightText]),
            );
            const leftBeforeSave = placementOf(await readPaneView(page, leftPane!));
            const rightBeforeSave = placementOf(await readPaneView(page, rightPane!));

            const saveBaseline = await getLatestAutomationEventId(page);
            await clickToolbarButton(page, 'Save');
            await waitForAutomationEvent(page, 'save-committed', {
                afterEventId: saveBaseline,
                path: pdfPath,
                timeoutMs: 60_000,
            });
            for (const paneId of [leftPane!, rightPane!]) {
                await waitForPaneView(
                    page,
                    paneId,
                    'both views are saved',
                    (view) => !view.tabDirty && (!view.active || view.saveDotLabel === 'All changes saved'),
                );
            }
            await waitForPaneView(page, leftPane!, 'left view keeps its place through Save', (view) =>
                keepsPlacement(view, leftBeforeSave),
            );
            await waitForPaneView(page, rightPane!, 'right view keeps its place through Save', (view) =>
                keepsPlacement(view, rightBeforeSave),
            );
            expect(await readVisibleToasts(page)).toEqual([]);
            expect(await countSaveEvents(page, saveBaseline), 'one Save writes the file once').toBe(1);

            const savedBytes = await readFile(pdfPath);
            const savedTexts = (await readPdfTextAnnotationRecords(pdfPath)).map((record) => record.contents);
            expect(savedTexts).toEqual(expect.arrayContaining([savedLeftText, savedRightText]));
            expect(savedTexts).not.toEqual(expect.arrayContaining([leftText]));
            expect(savedTexts).not.toEqual(expect.arrayContaining([rightText]));
            await readPdfMetadataWithQpdf(pdfPath);

            // Closing one view keeps the document, with its unsaved edit, in the other.
            const unsavedText = `UNSAVED-${stamp}`;
            await activatePaneByTab(page, leftPane!);
            await createCanonicalTextBoxWithPointer(
                page,
                unsavedText,
                {
                    x: 0.7,
                    y: 0.25,
                },
                2,
            );
            await waitForPaneView(page, rightPane!, 'right view is dirty after the left edit', (view) => view.tabDirty);
            const listedBeforeClose = [savedLeftText, savedRightText, unsavedText];
            await waitForPaneView(page, leftPane!, 'the left comments list shows every comment before the right view closes', (view) =>
                containsAll(view.listedTexts, listedBeforeClose),
            );
            await clickAsUser(page, `${paneSelector(rightPane!)} .tab.is-active[data-tab-id] .tab-close`);
            await page.waitForFunction(() => document.querySelectorAll('.editor-pane').length === 1, { timeout: SETTLE_TIMEOUT_MS });
            expect(await page.$$eval('[role="dialog"]', (dialogs) => dialogs.length), 'closing one view asks nothing').toBe(0);
            await waitForPaneView(
                page,
                leftPane!,
                'the remaining view keeps the document and its unsaved edit',
                (view) =>
                    !view.showsStart &&
                    view.statusPath === sourceView.statusPath &&
                    view.tabDirty &&
                    containsAll(view.renderedTexts, [savedLeftText, unsavedText]) &&
                    // Sweep #845 item 5: its comments list keeps every comment too.
                    containsAll(view.listedTexts, listedBeforeClose) &&
                    view.centerPage === leftPlacement.centerPage &&
                    sameWidth(view.pageWidthPx, leftPlacement.pageWidthPx),
            );

            // Closing the last view asks the normal unsaved-changes question.
            await clickAsUser(page, `${paneSelector(leftPane!)} .tab.is-active[data-tab-id] .tab-close`);
            await page.waitForFunction(
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"]')).some((dialog) =>
                        dialog.textContent?.includes('Close tab with unsaved changes?'),
                    ),
                { timeout: SETTLE_TIMEOUT_MS },
            );
            await clickFoundAsUser(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('[role="dialog"] button')).find(
                        (button) => button.textContent?.trim() === 'Discard changes',
                    ),
                null,
                { description: 'Discard changes' },
            );
            await waitForPaneView(page, leftPane!, 'discarding the last view closes the document', (view) => view.showsStart);
            expect(await readFile(pdfPath)).toEqual(savedBytes);
        },
        TIMEOUT_MS,
    );

    it(
        'saves page labels numbered in one view from the other view',
        async () => {
            const stamp = Date.now();
            const pdfPath = await createMultiPageTextFixturePdf(`shared-pdf-split-labels-${stamp}.pdf`, 6);
            session = await startElectronE2ESession(`e2e-shared-pdf-split-labels-${stamp}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            const { page } = session;
            await waitForPdfLoaded(page);
            await waitForViewerInteractive(page);
            await splitActiveTabFromTabMenu(page, 'right');
            const [leftPane, rightPane] = await paneIds(page);
            await waitForPaneView(
                page,
                rightPane!,
                'Split Right shows the document',
                (view) => !view.showsStart && view.centerPage !== null,
            );

            // The left view numbers every page P-1, P-2, ...
            await activatePaneByTab(page, leftPane!);
            await numberPagesWithPrefix(page, leftPane!, 'P-');

            // Using the right view keeps the numbering, and its Save writes it.
            await activatePaneByTab(page, rightPane!);
            await waitForPaneView(
                page,
                rightPane!,
                'the right view in use still has the unsaved numbering',
                (view) => view.active && view.tabDirty && view.saveDotLabel === 'Save changes',
            );
            const saveBaseline = await getLatestAutomationEventId(page);
            await clickToolbarButton(page, 'Save');
            await waitForAutomationEvent(page, 'save-committed', {
                afterEventId: saveBaseline,
                path: pdfPath,
                timeoutMs: 60_000,
            });
            const metadata = await readPdfMetadataWithQpdf(pdfPath);
            expect(metadata.pagelabels.map((label) => label.label?.['/P'])).toContain('u:P-');
        },
        TIMEOUT_MS,
    );

    // Sweep #845 item 1: the second view's Bookmarks panel, first opened after
    // a saved rename in the first view, must not bring back the old outline.
    it(
        'keeps a bookmark renamed and saved in one view when the other view opens its bookmarks and saves',
        async () => {
            const stamp = Date.now();
            const pdfPath = await createOutlinePageLabelFixturePdf(`shared-pdf-split-bookmarks-${stamp}.pdf`, [
                fixtureBookmark('First', 0),
                fixtureBookmark('Middle', 2),
                fixtureBookmark('Last', 3),
            ]);
            session = await startElectronE2ESession(`e2e-shared-pdf-split-bookmarks-${stamp}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            const { page } = session;
            await waitForPdfLoaded(page);
            await waitForViewerInteractive(page);
            await splitActiveTabFromTabMenu(page, 'right');
            const [leftPane, rightPane] = await paneIds(page);
            await waitForPaneView(
                page,
                rightPane!,
                'Split Right shows the document',
                (view) => !view.showsStart && view.centerPage !== null,
            );

            // The left view renames Middle and saves.
            await activatePaneByTab(page, leftPane!);
            await openDocumentSidebarTab(page, 'Bookmarks');
            await renameBookmark(page, leftPane!, 'Middle', 'Middle from left');
            await saveFromToolbar(page, pdfPath);
            await waitForPaneView(page, leftPane!, 'the left view is saved', (view) => !view.tabDirty);
            const titlesAfterLeftSave = (await readPdfMetadataWithQpdf(pdfPath)).outlines.map((item) => item.title);

            // The right view opens its Bookmarks panel for the first time, renames Last and saves.
            await activatePaneByTab(page, rightPane!);
            await openDocumentSidebarTab(page, 'Bookmarks');
            const rightOpenedTitles = await waitForBookmarkTitles(page, rightPane!, 'the right panel lists the outline', { count: 3 });
            await renameBookmark(page, rightPane!, 'Last', 'Last from right');
            await saveFromToolbar(page, pdfPath);

            const savedTitles = (await readPdfMetadataWithQpdf(pdfPath)).outlines.map((item) => item.title);
            expect({
                titlesAfterLeftSave,
                rightOpenedTitles,
                savedTitles,
            }).toEqual({
                titlesAfterLeftSave: ['First', 'Middle from left', 'Last'],
                rightOpenedTitles: ['First', 'Middle from left', 'Last'],
                savedTitles: ['First', 'Middle from left', 'Last from right'],
            });
        },
        TIMEOUT_MS,
    );

    // Sweep #845 item 3: each view keeps the annotation it selected, as it
    // keeps its own page and zoom.
    it(
        'keeps the other view on the page it reads when one view deletes an earlier page',
        async () => {
            const stamp = Date.now();
            const pdfPath = await createMultiPageTextFixturePdf(`shared-pdf-split-delete-${stamp}.pdf`, 6);
            session = await startElectronE2ESession(`e2e-shared-pdf-split-delete-${stamp}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            const { page } = session;
            await waitForPdfLoaded(page);
            await waitForViewerInteractive(page);
            await splitActiveTabFromTabMenu(page, 'right');
            const [leftPane, rightPane] = await paneIds(page);

            // The right view reads page 4 and selects original leaf 4 in its Pages rail.
            await waitForPaneView(
                page,
                rightPane!,
                'Split Right shows the document',
                (view) => !view.showsStart && view.centerPage !== null,
            );
            await goToPageViaToolbar(page, 4);
            await openDocumentSidebarTab(page, 'Pages');
            await clickAsUser(page, thumbnailSelectionToggleSelector(rightPane!, 4));
            await waitForSelectedThumbnailPages(page, rightPane!, [4], 'the right view selects original leaf 4');
            await zoomInUntilPageFillsViewport(page, rightPane!);
            const originalRight = await waitForSteadyPaneView(
                page,
                rightPane!,
                'the right view reads page 4',
                (view) => view.centerPage === 4 && view.centerText?.includes('Fixture 4/6') === true,
            );

            // The left view selects and deletes page 1 from its Pages bar at its own zoom.
            await activatePaneByTab(page, leftPane!);
            await zoomInUntilPageFillsViewport(page, leftPane!);
            await clickToolbarButton(page, 'Zoom In');
            await openDocumentSidebarTab(page, 'Pages');
            await clickAsUser(page, thumbnailSelector(leftPane!, 1));
            await waitForSteadyPaneView(
                page,
                leftPane!,
                'the left view reads the page it will delete',
                (view) => view.centerPage === 1 && view.centerText?.includes('Fixture 1/6') === true,
            );
            await clickAsUser(page, thumbnailSelectionToggleSelector(leftPane!, 1));
            await waitForSelectedThumbnailPages(page, leftPane!, [1], 'the left view selects original leaf 1');
            await clickSelectionBarAction(page, leftPane!, 'Delete Pages');
            await waitForPaneView(page, leftPane!, 'the left view has five pages', (view) => view.pageCount === 5);

            // The right view still shows what it was reading, now as page 3, and its
            // pressed selection toggle follows original leaf 4 to row 3.
            const rightView = await waitForPaneView(
                page,
                rightPane!,
                'the right view must keep showing original page 4, now page 3',
                (view) => view.pageCount === 5 && view.centerPage === 3 && view.centerText?.includes('Fixture 4/6') === true,
            );
            expect(rightView.centerPage).toBe(3);
            expect(sameWidth(rightView.pageWidthPx, originalRight.pageWidthPx)).toBe(true);
            await waitForSelectedThumbnailPages(page, rightPane!, [3], 'the right selection follows original leaf 4 to row 3');
            await waitForSelectedThumbnailPages(page, leftPane!, [], 'the deleted left selection clears');
            const leftAfterDelete = await waitForSteadyPaneView(
                page,
                leftPane!,
                'the left view reads its deletion fallback',
                (view) => view.pageCount === 5 && view.centerText?.includes('Fixture 2/6') === true,
            );

            await clickToolbarButton(page, 'Undo');
            const rightAfterUndo = await waitForSteadyPaneView(
                page,
                rightPane!,
                'undo keeps original page 4 in the right view',
                (view) => view.pageCount === 6 && view.centerPage === 4 && view.centerText?.includes('Fixture 4/6') === true,
            );
            await waitForSelectedThumbnailPages(page, rightPane!, [4], 'undo returns right selection to row 4');
            await waitForSelectedThumbnailPages(page, leftPane!, [], 'undo does not re-select the previously deleted left page');
            expect(sameWidth(rightAfterUndo.pageWidthPx, originalRight.pageWidthPx)).toBe(true);
            expect(
                Math.abs(
                    (rightAfterUndo.centerOffsetPx ?? 0) / (rightAfterUndo.pageWidthPx ?? 1) -
                        (originalRight.centerOffsetPx ?? 0) / (originalRight.pageWidthPx ?? 1),
                ),
            ).toBeLessThan(0.05);
            await waitForSteadyPaneView(
                page,
                leftPane!,
                'undo keeps original page 2 in the left view',
                (view) =>
                    view.pageCount === 6 &&
                    view.centerPage === 2 &&
                    view.centerText?.includes('Fixture 2/6') === true &&
                    sameWidth(view.pageWidthPx, leftAfterDelete.pageWidthPx),
            );

            await page.screenshot({ path: join(sessionDir(session.name), 'history-after-undo.png') });
            await activatePaneByTab(page, rightPane!);
            await goToPageViaToolbar(page, 5);
            const rightBeforeRedo = await waitForSteadyPaneView(
                page,
                rightPane!,
                'the right view now reads original page 5',
                (view) => view.centerPage === 5 && view.centerText?.includes('Fixture 5/6') === true,
            );
            await clickToolbarButton(page, 'Redo');
            const rightAfterRedo = await waitForSteadyPaneView(
                page,
                rightPane!,
                'redo maps the page read now to original page 5',
                (view) => view.pageCount === 5 && view.centerPage === 4 && view.centerText?.includes('Fixture 5/6') === true,
            );
            await waitForSelectedThumbnailPages(page, rightPane!, [3], 'redo maps right selection of leaf 4 back to row 3');
            expect(sameWidth(rightAfterRedo.pageWidthPx, originalRight.pageWidthPx)).toBe(true);
            expect(
                Math.abs(
                    (rightAfterRedo.centerOffsetPx ?? 0) / (rightAfterRedo.pageWidthPx ?? 1) -
                        (rightBeforeRedo.centerOffsetPx ?? 0) / (rightBeforeRedo.pageWidthPx ?? 1),
                ),
            ).toBeLessThan(0.05);
            await waitForSteadyPaneView(
                page,
                leftPane!,
                'redo independently keeps original page 2 in the left view',
                (view) =>
                    view.pageCount === 5 &&
                    view.centerPage === 1 &&
                    view.centerText?.includes('Fixture 2/6') === true &&
                    sameWidth(view.pageWidthPx, leftAfterDelete.pageWidthPx),
            );
            await page.screenshot({ path: join(sessionDir(session.name), 'history-after-redo.png') });

            // Deleting from the right Pages bar without re-selecting removes original leaf 4 (now row 3),
            // leaving original leaves [2, 3, 5, 6] in the saved bytes.
            await activatePaneByTab(page, rightPane!);
            await clickSelectionBarAction(page, rightPane!, 'Delete Pages');
            await waitForPaneView(page, rightPane!, 'the right view now has four pages', (view) => view.pageCount === 4);
            await waitForSelectedThumbnailPages(page, rightPane!, [], 'deleting the right selection clears it');
            await saveFromToolbar(page, pdfPath);
            const savedSnippets = (await readPdfPageSnapshots(pdfPath)).map((snapshot) => snapshot.textSnippet);
            expect(savedSnippets).toEqual([
                expect.stringContaining('Fixture 2/6'),
                expect.stringContaining('Fixture 3/6'),
                expect.stringContaining('Fixture 5/6'),
                expect.stringContaining('Fixture 6/6'),
            ]);
        },
        TIMEOUT_MS,
    );

    // T4 and A3: linked thumbnail selection tracks original leaves across insert,
    // same-count keyboard reorder, and sibling deletion of a selected leaf.
    // Sweep #845: opening the same file again from a view (Recent Files, a drop)
    // goes through openFileDirect and must not reload the shared, edited document.
    it(
        'keeps the unsaved edits in the other view when one view opens the same file again',
        async () => {
            const stamp = Date.now();
            const pdfPath = await createMultiPageTextFixturePdf(`shared-pdf-split-reopen-${stamp}.pdf`, 3);
            session = await startElectronE2ESession(`e2e-shared-pdf-split-reopen-${stamp}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            const { page } = session;
            await waitForPdfLoaded(page);
            await waitForViewerInteractive(page);
            await splitActiveTabFromTabMenu(page, 'right');
            const [leftPane, rightPane] = await paneIds(page);
            await waitForPaneView(
                page,
                rightPane!,
                'Split Right shows the document',
                (view) => !view.showsStart && view.centerPage !== null,
            );

            const edit = `REOPEN-${stamp}`;
            await createCanonicalTextBoxWithPointer(
                page,
                edit,
                {
                    x: 0.3,
                    y: 0.3,
                },
                1,
            );
            await waitForPaneView(
                page,
                leftPane!,
                'the edit renders in the left view and the tab is dirty',
                (view) => containsAll(view.renderedTexts, [edit]) && view.tabDirty,
            );

            // The right view, in use, opens the same path again. The open has taken
            // effect once that view shows its own clean document without the edit.
            await activatePaneByTab(page, rightPane!);
            await requireWorkspaceCommand(page, 'handleOpenFileDirectWithPersist', [pdfPath]);
            await waitForPaneView(
                page,
                rightPane!,
                'the right view settles on its own document',
                (view) => !view.showsStart && view.centerPage !== null && !view.tabDirty && !containsAll(view.renderedTexts, [edit]),
            );

            await waitForPaneView(
                page,
                leftPane!,
                'the left view keeps the edit and stays dirty',
                (view) => containsAll(view.renderedTexts, [edit]) && view.tabDirty,
            );
        },
        TIMEOUT_MS,
    );

    // Issue #932: Split from the tab menu while the tab's PDF is still opening
    // shows that PDF in the new pane once it opens, not an empty New Tab.

    it(
        '#2411 scopes annotation and marked-content IDs in split panes, preserves Electron AX reading order, and activates links via keyboard',
        async () => {
            interface IAxNode {
                readonly nodeId: string;
                readonly ignored?: boolean;
                readonly role?: { readonly value?: string };
                readonly name?: { readonly value?: string };
                readonly childIds?: readonly string[];
            }

            interface IPaneIdAudit {
                readonly duplicateIds: string[];
                readonly crossPaneRefs: string[];
                readonly danglingRefs: string[];
                readonly structTreeFocusableCount: number;
                readonly paneCounts: Array<{
                    readonly markedContentCount: number;
                    readonly structTreeCount: number;
                    readonly linkAnchorCount: number;
                    readonly resolvedOwnPaneRefs: number;
                    readonly logicalLinkIds: string[];
                    readonly domLinkIds: string[];
                }>;
            }

            async function buildTaggedPdfBytes(label: string): Promise<Uint8Array> {
                const pdf = await PDFDocument.create();
                const font = await pdf.embedFont(StandardFonts.Helvetica);
                const page1 = pdf.addPage([420, 320]);
                const page2 = pdf.addPage([420, 320]);
                const ctx = pdf.context;

                const p1Stream = ctx.flateStream(
                    `/H1 <</MCID 0>> BDC BT /F1 14 Tf 40 270 Td (${label} Heading) Tj ET EMC\n` +
                        `/P <</MCID 1>> BDC BT /F1 12 Tf 40 230 Td (${label} Paragraph) Tj ET EMC\n` +
                        `/Link <</MCID 2>> BDC BT /F1 12 Tf 40 190 Td (Open ${label} Page Two) Tj ET EMC\n` +
                        `/Figure <</MCID 3>> BDC BT /F1 12 Tf 40 140 Td (${label} Diagram) Tj ET EMC\n`,
                );
                page1.node.set(PDFName.of('Contents'), ctx.register(p1Stream));
                page1.node.set(PDFName.of('Resources'), ctx.obj({ Font: ctx.obj({ F1: font.ref }) }));

                const p2Stream = ctx.flateStream(`/P <</MCID 0>> BDC BT /F1 14 Tf 40 260 Td (${label} Second Page) Tj ET EMC\n`);
                page2.node.set(PDFName.of('Contents'), ctx.register(p2Stream));
                page2.node.set(PDFName.of('Resources'), ctx.obj({ Font: ctx.obj({ F1: font.ref }) }));

                const linkAnnotRef = ctx.register(
                    ctx.obj({
                        Type: 'Annot',
                        Subtype: 'Link',
                        Rect: [40, 180, 220, 204],
                        Dest: ctx.obj([page2.ref, PDFName.of('Fit')]),
                        StructParent: 1,
                    }),
                );
                const widgetAnnotRef = ctx.register(
                    ctx.obj({
                        Type: 'Annot',
                        Subtype: 'Widget',
                        FT: PDFName.of('Tx'),
                        T: PDFString.of('SharedWidget'),
                        Rect: [40, 90, 180, 112],
                        StructParent: 2,
                    }),
                );
                const nonAnnotXObjectRef = ctx.register(
                    ctx.flateStream('q 0 0 12 12 re f Q', {
                        Type: 'XObject',
                        Subtype: 'Form',
                        BBox: [0, 0, 12, 12],
                    }),
                );

                page1.node.set(PDFName.of('Annots'), ctx.obj([linkAnnotRef, widgetAnnotRef]));
                page1.node.set(PDFName.of('StructParents'), PDFNumber.of(0));
                page2.node.set(PDFName.of('StructParents'), PDFNumber.of(3));

                const h1Elem = ctx.obj({ Type: 'StructElem', S: 'H1', Pg: page1.ref, K: [0] });
                const h1ElemRef = ctx.register(h1Elem);
                const pElem = ctx.obj({ Type: 'StructElem', S: 'P', Pg: page1.ref, K: [1] });
                const pElemRef = ctx.register(pElem);
                const linkElem = ctx.obj({
                    Type: 'StructElem',
                    S: 'Link',
                    Alt: PDFString.of(`${label} Jump Link`),
                    Pg: page1.ref,
                    K: [PDFNumber.of(2), ctx.obj({ Type: 'OBJR', Pg: page1.ref, Obj: linkAnnotRef })],
                });
                const linkElemRef = ctx.register(linkElem);
                const formElem = ctx.obj({
                    Type: 'StructElem',
                    S: 'Form',
                    Alt: PDFString.of(`${label} Form Field`),
                    Pg: page1.ref,
                    K: [ctx.obj({ Type: 'OBJR', Pg: page1.ref, Obj: widgetAnnotRef })],
                });
                const formElemRef = ctx.register(formElem);
                const figElem = ctx.obj({
                    Type: 'StructElem',
                    S: 'Figure',
                    Alt: PDFString.of(`${label} Diagram Alt`),
                    Pg: page1.ref,
                    K: [PDFNumber.of(3), ctx.obj({ Type: 'OBJR', Pg: page1.ref, Obj: nonAnnotXObjectRef })],
                });
                const figElemRef = ctx.register(figElem);
                const p2Elem = ctx.obj({ Type: 'StructElem', S: 'P', Pg: page2.ref, K: [0] });
                const p2ElemRef = ctx.register(p2Elem);

                const docElem = ctx.obj({
                    Type: 'StructElem',
                    S: 'Document',
                    K: [h1ElemRef, pElemRef, linkElemRef, formElemRef, figElemRef, p2ElemRef],
                });
                const docElemRef = ctx.register(docElem);
                for (const elem of [h1Elem, pElem, linkElem, formElem, figElem, p2Elem]) {
                    elem.set(PDFName.of('P'), docElemRef);
                }

                const parentTreeRef = ctx.register(
                    ctx.obj({
                        Nums: [0, [h1ElemRef, pElemRef, linkElemRef, figElemRef], 1, linkElemRef, 2, formElemRef, 3, [p2ElemRef]],
                    }),
                );
                const rootRef = ctx.register(ctx.obj({ Type: 'StructTreeRoot', K: [docElemRef], ParentTree: parentTreeRef }));
                docElem.set(PDFName.of('P'), rootRef);
                pdf.catalog.set(PDFName.of('StructTreeRoot'), rootRef);
                pdf.catalog.set(PDFName.of('MarkInfo'), ctx.obj({ Marked: true }));

                return pdf.save({ useObjectStreams: false });
            }

            function walkAxPreOrder(nodes: readonly IAxNode[]): IAxNode[] {
                if (nodes.length === 0) {
                    return [];
                }
                const byId = new Map(nodes.map((node) => [node.nodeId, node] as const));
                const ordered: IAxNode[] = [];
                const visited = new Set<string>();
                const stack: IAxNode[] = [nodes[0]!];
                while (stack.length > 0) {
                    const current = stack.pop()!;
                    if (visited.has(current.nodeId)) {
                        continue;
                    }
                    visited.add(current.nodeId);
                    if (!current.ignored) {
                        ordered.push(current);
                    }
                    const children = current.childIds ?? [];
                    for (let index = children.length - 1; index >= 0; index -= 1) {
                        const child = byId.get(children[index]!);
                        if (child && !visited.has(child.nodeId)) {
                            stack.push(child);
                        }
                    }
                }
                return ordered;
            }

            async function auditElectronSplitPanes(page: Page): Promise<IPaneIdAudit> {
                return page.evaluate(
                    ({ pageContainerSelector, textLayerSelector, annotationLayerSelector }) => {
                        const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                        const idElements = new Map<string, HTMLElement[]>();
                        for (const element of document.querySelectorAll<HTMLElement>('[id]')) {
                            const list = idElements.get(element.id) ?? [];
                            list.push(element);
                            idElements.set(element.id, list);
                        }
                        const duplicateIds = Array.from(idElements.entries())
                            .filter(
                                ([, elements]) => elements.length > 1 && elements.some((el) => Boolean(el.closest(pageContainerSelector))),
                            )
                            .map(([id]) => id);
                        const crossPaneRefs: string[] = [];
                        const danglingRefs: string[] = [];
                        let structTreeFocusableCount = 0;

                        const paneCounts = panes.map((pane) => {
                            structTreeFocusableCount += pane.querySelectorAll('.structTree [tabindex]').length;
                            let resolvedOwnPaneRefs = 0;
                            const scopedRoots = pane.querySelectorAll<HTMLElement>(
                                `${pageContainerSelector} .structTree, ${pageContainerSelector} :is(${annotationLayerSelector})`,
                            );
                            for (const root of scopedRoots) {
                                const candidates = [
                                    root,
                                    ...Array.from(root.querySelectorAll<HTMLElement>('[aria-owns], [aria-describedby]')),
                                ];
                                for (const element of candidates) {
                                    for (const attr of ['aria-owns', 'aria-describedby'] as const) {
                                        const raw = element.getAttribute(attr);
                                        if (!raw) {
                                            continue;
                                        }
                                        for (const refId of raw.split(/\s+/u).filter(Boolean)) {
                                            const targets = idElements.get(refId) ?? [];
                                            if (targets.length === 0) {
                                                danglingRefs.push(`${attr}=${refId}`);
                                                continue;
                                            }
                                            const target = targets[0]!;
                                            if (targets.length > 1 || !pane.contains(target)) {
                                                crossPaneRefs.push(`${attr}=${refId}`);
                                            } else {
                                                resolvedOwnPaneRefs += 1;
                                            }
                                        }
                                    }
                                }
                            }
                            const anchors = Array.from(
                                pane.querySelectorAll<HTMLAnchorElement>(`:is(${annotationLayerSelector}) .linkAnnotation a`),
                            );
                            return {
                                markedContentCount: pane.querySelectorAll(`:is(${textLayerSelector}) .markedContent[id]`).length,
                                structTreeCount: pane.querySelectorAll('.structTree').length,
                                linkAnchorCount: anchors.length,
                                resolvedOwnPaneRefs,
                                logicalLinkIds: anchors.map((anchor) => anchor.dataset.elementId ?? ''),
                                domLinkIds: anchors.map((anchor) => anchor.id),
                            };
                        });

                        return {
                            duplicateIds,
                            crossPaneRefs,
                            danglingRefs,
                            structTreeFocusableCount,
                            paneCounts,
                        };
                    },
                    {
                        pageContainerSelector: pdfViewerDomSelectors.pageContainer,
                        textLayerSelector: pdfViewerDomSelectors.textLayerAny,
                        annotationLayerSelector: pdfViewerDomSelectors.annotationLayerAny,
                    },
                );
            }

            const stamp = Date.now();
            const tempDir = await mkdtemp(join(tmpdir(), 'evb-r05-e2e-'));
            onTestFinished(async () => {
                await rm(tempDir, { recursive: true, force: true });
            });
            const pdfPath = join(tempDir, `tagged-alpha-${stamp}.pdf`);
            await writeFile(pdfPath, await buildTaggedPdfBytes('Alpha'));

            session = await startElectronE2ESession(`e2e-r05-split-tagged-${stamp}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            const { page } = session;
            await waitForPdfLoaded(page);
            await waitForViewerInteractive(page);

            await splitActiveTabFromTabMenu(page, 'right');

            let splitAudit!: IPaneIdAudit;
            await expect
                .poll(
                    async () => {
                        const ready = await page.evaluate((pageContainerSelector) => {
                            const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                            return (
                                panes.length === 2 &&
                                panes.every((pane) => {
                                    const p1 = pane.querySelector<HTMLElement>(`${pageContainerSelector}[data-page="1"]`);
                                    return p1?.dataset.pageLayerReadiness === 'ready';
                                })
                            );
                        }, pdfViewerDomSelectors.pageContainer);
                        if (!ready) {
                            return false;
                        }
                        const audit = await auditElectronSplitPanes(page);
                        if (
                            audit.paneCounts.length === 2 &&
                            audit.paneCounts.every(
                                (pane) =>
                                    pane.markedContentCount >= 4 &&
                                    pane.structTreeCount >= 1 &&
                                    pane.linkAnchorCount >= 1 &&
                                    pane.resolvedOwnPaneRefs >= 5,
                            )
                        ) {
                            splitAudit = audit;
                            return true;
                        }
                        return false;
                    },
                    { timeout: 30_000 },
                )
                .toBe(true);

            expect(splitAudit.duplicateIds).toEqual([]);
            expect(splitAudit.crossPaneRefs).toEqual([]);
            expect(splitAudit.danglingRefs).toEqual([]);
            expect(splitAudit.structTreeFocusableCount).toBe(0);
            expect(splitAudit.paneCounts[0]!.logicalLinkIds).toEqual(splitAudit.paneCounts[1]!.logicalLinkIds);
            expect(splitAudit.paneCounts[0]!.domLinkIds[0]).not.toBe(splitAudit.paneCounts[1]!.domLinkIds[0]);

            const cdp = await page.createCDPSession();
            try {
                await expect
                    .poll(
                        async () => {
                            const { nodes } = (await cdp.send('Accessibility.getFullAXTree')) as { nodes: IAxNode[] };
                            const activeNodes = walkAxPreOrder(nodes);
                            const headingIndices = activeNodes
                                .map((node, index) =>
                                    node.role?.value === 'heading' && node.name?.value?.includes('Alpha Heading') ? index : -1,
                                )
                                .filter((index) => index >= 0);
                            const linkIndices = activeNodes
                                .map((node, index) => (node.role?.value === 'link' && node.name?.value === 'Alpha Jump Link' ? index : -1))
                                .filter((index) => index >= 0);
                            const figureIndices = activeNodes
                                .map((node, index) =>
                                    node.role?.value === 'figure' && node.name?.value === 'Alpha Diagram Alt' ? index : -1,
                                )
                                .filter((index) => index >= 0);
                            return (
                                headingIndices.length >= 2 &&
                                linkIndices.length >= 2 &&
                                figureIndices.length >= 2 &&
                                headingIndices[0]! < linkIndices[0]! &&
                                linkIndices[0]! < figureIndices[0]! &&
                                headingIndices[1]! < linkIndices[1]! &&
                                linkIndices[1]! < figureIndices[1]!
                            );
                        },
                        { timeout: 20_000 },
                    )
                    .toBe(true);
            } finally {
                await cdp.detach();
            }

            const beforeScroll = await page.evaluate(() => {
                const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                return panes.map((pane) => pane.querySelector<HTMLElement>('.pdfViewer')?.scrollTop ?? 0);
            });
            await page.evaluate((annotationLayerSelector) => {
                const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                const link = panes[1]?.querySelector<HTMLAnchorElement>(`:is(${annotationLayerSelector}) .linkAnnotation a`);
                link?.focus();
            }, pdfViewerDomSelectors.annotationLayerAny);
            await page.keyboard.press('Enter');

            await expect
                .poll(
                    async () =>
                        page.evaluate(() => {
                            const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                            const viewer = panes[1]?.querySelector<HTMLElement>('.pdfViewer');
                            return viewer ? viewer.scrollTop : 0;
                        }),
                    { timeout: 15_000 },
                )
                .toBeGreaterThan((beforeScroll[1] ?? 0) + 20);
            const paneAAfterScroll = await page.evaluate(() => {
                const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                return panes[0]?.querySelector<HTMLElement>('.pdfViewer')?.scrollTop ?? 0;
            });
            expect(paneAAfterScroll).toBe(beforeScroll[0] ?? 0);
        },
        TIMEOUT_MS,
    );
});
