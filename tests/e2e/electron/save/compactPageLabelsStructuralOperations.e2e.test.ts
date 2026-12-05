import {readDocumentBytes} from '@tests/e2e/electron/helpers/electronApiHelpers';
import {createHash} from 'node:crypto';
import {readFile, writeFile} from 'node:fs/promises';
import {PDFDocument, PDFName, PDFString} from 'pdf-lib';
import {afterEach, describe, expect, it} from 'vitest';
import type {IPdfPageLabelRange} from '@contracts/pdfPageLabels';
import type {IEvbTestApi} from '@app/types/evbTestApi';
import {createCompactPageLabelsFixturePdf, createMultiPageTextFixturePdf, readPdfPageSnapshots} from '@tests/e2e/electron/helpers/fixtures';
import {startElectronE2ESession, type IElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {readWorkspaceStateValues, getWorkspaceToolbarSnapshot, requireWorkspaceCommand} from '@tests/e2e/electron/helpers/workspaceExpose';
import {
    waitForPdfLoaded,
    waitForViewerInteractive,
    goToPageViaToolbar,
    openDocumentSidebarTab,
    clickToolbarButtonWhenEnabled,
    saveViaVisibleToolbar,
} from '@tests/e2e/electron/helpers/viewerCore';
import {clickAsUser, clickFoundAsUser, revealForPointer} from '@tests/e2e/electron/helpers/userInput';
import {clickAnnotationTool} from '@tests/e2e/electron/helpers/viewerAnnotations';

const PAGE_COUNT = 201;
const TEST_TIMEOUT_MS = 10 * 60 * 1_000;

const initialRanges: IPdfPageLabelRange[] = [
    {
        startPage: 1,
        style: 'r',
        prefix: '',
        startNumber: 1,
    },
    {
        startPage: 41,
        style: 'D',
        prefix: 'Main-',
        startNumber: 1,
    },
    {
        startPage: 101,
        style: 'R',
        prefix: '',
        startNumber: 1,
    },
    {
        startPage: 151,
        style: 'a',
        prefix: 'Appendix-',
        startNumber: 1,
    },
];

function toRoman(value: number) {
    const parts: Array<[number, string]> = [
        [1000, 'M'],
        [900, 'CM'],
        [500, 'D'],
        [400, 'CD'],
        [100, 'C'],
        [90, 'XC'],
        [50, 'L'],
        [40, 'XL'],
        [10, 'X'],
        [9, 'IX'],
        [5, 'V'],
        [4, 'IV'],
        [1, 'I'],
    ];
    let remaining = value;
    let result = '';
    for (const [unit, symbol] of parts) {
        while (remaining >= unit) {
            result += symbol;
            remaining -= unit;
        }
    }
    return result;
}

function toAlpha(value: number) {
    if (value < 1) {
        return '';
    }
    const letter = String.fromCharCode(65 + ((value - 1) % 26));
    const repeatCount = Math.floor((value - 1) / 26) + 1;
    return letter.repeat(repeatCount);
}

function labelForPage(page: number, ranges: readonly IPdfPageLabelRange[]) {
    const range = ranges.reduce((current, candidate) => (candidate.startPage <= page ? candidate : current));
    // A range without a numbering style labels its pages with the prefix alone.
    if (range.style === null) {
        return range.prefix;
    }
    const number = range.startNumber + page - range.startPage;
    const value =
        range.style === 'r'
            ? toRoman(number).toLowerCase()
            : range.style === 'R'
              ? toRoman(number)
              : range.style === 'a'
                ? toAlpha(number).toLowerCase()
                : range.style === 'A'
                  ? toAlpha(number)
                  : String(number);
    return `${range.prefix}${value}`;
}

function labelsFromRanges(totalPages: number, ranges: readonly IPdfPageLabelRange[]) {
    return Array.from({length: totalPages}, (_, index) => labelForPage(index + 1, ranges));
}

async function waitForLabels(session: IElectronE2ESession, expected: readonly string[]) {
    await expect
        .poll(
            async () => {
                let state: {
                    pageLabels?: string[] | Record<string, string> | null;
                    pageLabelRanges?: IPdfPageLabelRange[];
                    pageLabelsResolved?: boolean;
                };
                try {
                    state = await readWorkspaceStateValues<{
                        pageLabels?: string[] | Record<string, string> | null;
                        pageLabelRanges?: IPdfPageLabelRange[];
                        pageLabelsResolved?: boolean;
                    }>(session.page, ['pageLabels', 'pageLabelRanges', 'pageLabelsResolved']);
                } catch {
                    return null;
                }
                if (state.pageLabelsResolved !== true || state.pageLabels !== null) {
                    return null;
                }
                const ranges = state.pageLabelRanges ?? [];
                return labelsFromRanges(expected.length, ranges);
            },
            {timeout: 60_000},
        )
        .toEqual(expected);
}

async function waitForSemanticLabels(session: IElectronE2ESession, expected: readonly string[]) {
    await expect
        .poll(
            async () => {
                try {
                    const state = await readWorkspaceStateValues<{
                        pageLabels?: string[] | Record<string, string> | null;
                        pageLabelRanges?: IPdfPageLabelRange[];
                        totalPages?: number;
                        pageLabelsResolved?: boolean;
                    }>(session.page, ['pageLabels', 'pageLabelRanges', 'totalPages', 'pageLabelsResolved']);
                    if (state.pageLabelsResolved !== true) {
                        return false;
                    }
                    if (state.pageLabels === null) {
                        return labelsFromRanges(expected.length, state.pageLabelRanges ?? []);
                    }
                    const labels = Array.isArray(state.pageLabels)
                        ? state.pageLabels
                        : Object.values(state.pageLabels as Record<string, string>);
                    return labels.length === expected.length && state.totalPages === expected.length ? labels : false;
                } catch {
                    return false;
                }
            },
            {timeout: 60_000},
        )
        .toEqual(expected);
}

async function waitForPageOperation(session: IElectronE2ESession) {
    const readProgress = async () => {
        try {
            return (await readWorkspaceStateValues<{isPageOperationInProgress?: boolean}>(session.page, ['isPageOperationInProgress']))
                .isPageOperationInProgress;
        } catch {
            return undefined;
        }
    };
    await expect.poll(readProgress, {timeout: 20_000}).toBe(true);
    await new Promise((resolve) => setTimeout(resolve, 10_000));
}

async function waitForPageOperationComplete(session: IElectronE2ESession) {
    await expect
        .poll(
            async () => {
                try {
                    return (
                        await readWorkspaceStateValues<{isPageOperationInProgress?: boolean}>(session.page, ['isPageOperationInProgress'])
                    ).isPageOperationInProgress;
                } catch {
                    return undefined;
                }
            },
            {timeout: 60_000},
        )
        .toBe(false);
}

/**
 * A page operation stops reporting itself in progress before the viewer has
 * adopted the rewritten document, which can follow up to a second later under
 * load. The operation has finished once none is in progress and the document
 * has the page count it produces.
 */
async function waitForPageOperationResult(session: IElectronE2ESession, totalPages: number) {
    await expect
        .poll(
            async () => {
                try {
                    const state = await readWorkspaceStateValues<{
                        isPageOperationInProgress?: boolean;
                        totalPages?: number;
                    }>(session.page, ['isPageOperationInProgress', 'totalPages']);
                    return state.isPageOperationInProgress === false && state.totalPages === totalPages;
                } catch {
                    return false;
                }
            },
            {timeout: 60_000},
        )
        .toBe(true);
}

async function runCommand<T>(session: IElectronE2ESession, name: string, args: unknown[]) {
    if (['handleSave', 'handlePageDelete', 'handlePageReorder', 'handlePageMove'].includes(name)) {
        const value = await requireWorkspaceCommand<T>(session.page, name, args);
        if (name === 'handleSave') {
            return value;
        }
        await waitForPageOperation(session);
        await waitForPdfLoaded(session.page, 60_000);
        await waitForViewerInteractive(session.page, 60_000);
        return value;
    }
    const called = await session.page.evaluate(
        (payload: {args: unknown[]; name: string}) => {
            const api = (window as Window & {__evbTestApi?: IEvbTestApi}).__evbTestApi;
            if (!api) {
                return false;
            }
            void api.callActiveWorkspaceCommand(payload.name, payload.args).catch(() => undefined);
            return true;
        },
        {
            args,
            name,
        },
    );
    expect(called, `${name} should be exposed`).toBe(true);
    if (name !== 'handleSave') {
        await waitForPageOperation(session);
        await waitForPdfLoaded(session.page, 60_000);
        await waitForViewerInteractive(session.page, 60_000);
    }
    return null as T | null;
}

async function insertOnePageThroughWorkspace(session: IElectronE2ESession, sourcePath: string) {
    const afterPage = 200;
    const {page} = session;
    await goToPageViaToolbar(page, afterPage);
    await openDocumentSidebarTab(page, 'Pages');
    const selector = `.editor-pane.is-active [data-thumbnail-page="${afterPage}"]`;
    await revealForPointer(page, selector);
    const point = await page.$eval(selector, (element) => {
        const rect = element.getBoundingClientRect();
        const rail = element.closest('.pdf-thumbnails')!.getBoundingClientRect();
        return {
            x: rect.left + rect.width / 2,
            y: Math.min(rect.bottom, rail.bottom) - 8,
            middle: rect.top + rect.height / 2,
        };
    });
    expect(point.y, 'drop on the lower half to insert after the final page').toBeGreaterThan(point.middle);
    const client = await page.createCDPSession();
    try {
        for (const type of ['dragEnter', 'dragOver', 'drop'] as const) {
            await client.send('Input.dispatchDragEvent', {
                type,
                x: point.x,
                y: point.y,
                data: {
                    items: [],
                    files: [sourcePath],
                    dragOperationsMask: 1,
                },
            });
        }
    } finally {
        await client.detach();
    }
    await waitForPageOperationResult(session, afterPage + 1);
    return afterPage;
}

describe('Electron E2E, compact page labels through structural operations', () => {
    let session: IElectronE2ESession | null = null;

    let preserveFailureArtifacts = false;

    afterEach(async () => {
        await session?.stop({preserveArtifacts: preserveFailureArtifacts});
        session = null;
        preserveFailureArtifacts = false;
    });

    // C4: a refused edit is told once; I1/A3: it keeps bytes, edits and Undo.
    it('tells a refused page edit once and retains the document and pending edits', async ({onTestFailed}) => {
        onTestFailed(async (failure) => {
            preserveFailureArtifacts = true;
            await session?.captureFailureArtifacts(failure.task.name);
        }, 15_000);
        for (const variant of ['duplicate', 'unreadable'] as const) {
            const pdfPath = await createMultiPageTextFixturePdf(`page-refusal-${variant}-${Date.now()}.pdf`, 3);
            const pdf = await PDFDocument.load(await readFile(pdfPath));
            if (variant === 'duplicate') {
                pdf.catalog.set(
                    PDFName.of('PageLabels'),
                    pdf.context.obj({
                        Nums: [
                            0,
                            pdf.context.obj({S: 'r'}),
                            0,
                            pdf.context.obj({
                                S: 'r',
                                P: PDFString.of('x-'),
                            }),
                        ],
                    }),
                );
            } else {
                // Malformed single entries are skipped tolerantly (L-30); exceeding the number-tree depth budget fails unreadable.
                let deep = pdf.context.register(pdf.context.obj({Nums: [0, pdf.context.obj({S: 'r'})]}));
                for (let depth = 0; depth < 260; depth += 1) {
                    deep = pdf.context.register(pdf.context.obj({Kids: [deep]}));
                }
                pdf.catalog.set(PDFName.of('PageLabels'), deep);
            }
            pdf.setCreationDate(new Date('2026-01-01T00:00:00Z'));
            pdf.setModificationDate(new Date('2026-01-01T00:00:00Z'));
            await writeFile(pdfPath, await pdf.save());
            session = await startElectronE2ESession(`e2e-page-refusal-${variant}-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
                extraEnv: {EVB_RECORD_SESSION: '1'},
            });
            const {page} = session;
            await waitForPdfLoaded(page, 60_000);
            await waitForViewerInteractive(page, 60_000);
            const readState = () =>
                readWorkspaceStateValues<{
                    workingCopyPath?: string;
                    pageLabelsResolved?: boolean;
                    totalPages?: number;
                    dirtyState?: {hasPendingUnsavedChanges: boolean};
                }>(page, ['workingCopyPath', 'pageLabelsResolved', 'totalPages', 'dirtyState']);
            if (variant === 'duplicate') {
                await waitForSemanticLabels(session, ['x-i', 'x-ii', 'x-iii']);
            } else {
                await expect.poll(async () => (await readState()).pageLabelsResolved).toBe(false);
            }
            const workingPath = (await readState()).workingCopyPath;
            expect(workingPath).toBeTruthy();
            const originalBytes = await readFile(pdfPath);
            const workingBytes = await readDocumentBytes(page, workingPath!);
            const deleteSecondPage = async () => {
                await openDocumentSidebarTab(page, 'Pages');
                await clickAsUser(page, '.editor-pane.is-active [data-thumbnail-page="2"]', {button: 'right'});
                await clickFoundAsUser(
                    page,
                    () =>
                        Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                            (item) => item.textContent?.trim() === 'Delete Pages',
                        ),
                    null,
                    {description: 'Delete page 2'},
                );
            };
            const readToasts = () => page.$$eval('.app-toast-failure', (nodes) => nodes.map((node) => node.textContent?.trim() ?? ''));
            await deleteSecondPage();
            if (variant === 'duplicate') {
                await expect.poll(async () => (await readState()).totalPages, {timeout: 30_000}).toBe(2);
                await waitForSemanticLabels(session, ['x-i', 'x-iii']);
                expect(await readToasts()).toEqual([]);
                await saveViaVisibleToolbar(page, 60_000);
                expect((await readPdfPageSnapshots(pdfPath)).map((saved) => saved.textSnippet)).toEqual([
                    expect.stringContaining('E2E Multi Page Fixture 1/3'),
                    expect.stringContaining('E2E Multi Page Fixture 3/3'),
                ]);
                const controlSession = session;
                session = null;
                await controlSession.stop();
                continue;
            }
            await waitForPageOperationComplete(session);
            console.log(
                '[core65 refusal]',
                JSON.stringify({
                    fixtureSha256: createHash('sha256').update(originalBytes).digest('hex'),
                    state: await readState(),
                    toasts: await readToasts(),
                    originalUnchanged: originalBytes.equals(await readFile(pdfPath)),
                    workingUnchanged: workingBytes.equals(await readDocumentBytes(page, workingPath!)),
                }),
            );
            await expect.poll(readToasts, {timeout: 5_000}).toEqual([expect.stringContaining('Failed to delete pages')]);
            expect((await readToasts())[0]).toContain('Your edits remain open here.');
            expect((await readToasts())[0]).not.toContain('UnreadableStyle');
            expect((await readToasts())[0]).toContain('Error ID:');
            expect(await readFile(pdfPath)).toEqual(originalBytes);
            expect(await readDocumentBytes(page, workingPath!)).toEqual(workingBytes);
            await clickAsUser(page, '.app-toast-failure [data-slot="close"]');
            await page.waitForSelector('.app-toast-failure', {hidden: true});

            // Add a real pending mark, then repeat the refused edit. Preparation
            // must not publish it, discard it, or advance the user's history.
            await goToPageViaToolbar(page, 1);
            await clickAnnotationTool(page, 'Rectangle');
            const layer = '.editor-pane.is-active .page_container[data-page="1"] .pdf-annotation-editor-layer';
            const bounds = await page.$eval(layer, (element) => element.getBoundingClientRect().toJSON());
            const start = {
                x: bounds.left + bounds.width * 0.3,
                y: bounds.top + bounds.height * 0.3,
            };
            expect(
                await page.evaluate(
                    (point) => Boolean(document.elementFromPoint(point.x, point.y)?.closest('.pdf-annotation-editor-layer')),
                    start,
                ),
            ).toBe(true);
            await page.mouse.move(start.x, start.y);
            await page.mouse.down();
            await page.mouse.move(start.x + 70, start.y + 45, {steps: 6});
            await page.mouse.up();
            await clickAnnotationTool(page, 'Select');
            const mark = '.editor-pane.is-active [data-annotation-kind="shape"] [data-annotation-visual]';
            await page.waitForSelector(mark, {visible: true});
            await expect.poll(async () => (await readState()).dirtyState?.hasPendingUnsavedChanges).toBe(true);
            const dirtyHistory = await getWorkspaceToolbarSnapshot(page);
            const paintedMark = await page.$eval(mark, (element) => element.getBoundingClientRect().toJSON());
            await deleteSecondPage();
            await expect.poll(readToasts, {timeout: 10_000}).toEqual([expect.stringContaining('Failed to delete pages')]);
            await waitForPageOperationComplete(session);
            const retainedState = await readState();
            expect(retainedState.totalPages).toBe(3);
            expect(retainedState.dirtyState?.hasPendingUnsavedChanges).toBe(true);
            const retainedHistory = await getWorkspaceToolbarSnapshot(page);
            console.log(
                '[core65 pending retention]',
                JSON.stringify({
                    state: retainedState,
                    dirtyHistory,
                    retainedHistory,
                    originalUnchanged: originalBytes.equals(await readFile(pdfPath)),
                    workingUnchanged: workingBytes.equals(await readDocumentBytes(page, workingPath!)),
                }),
            );
            expect(retainedHistory?.canUndo).toBe(dirtyHistory?.canUndo);
            expect(retainedHistory?.canRedo).toBe(dirtyHistory?.canRedo);
            expect(await readFile(pdfPath)).toEqual(originalBytes);
            expect(await readDocumentBytes(page, workingPath!)).toEqual(workingBytes);
            expect(await page.$eval(mark, (element) => element.getBoundingClientRect().toJSON())).toEqual(paintedMark);
            await clickAsUser(page, '.app-toast-failure [data-slot="close"]');
            await clickToolbarButtonWhenEnabled(page, 'Undo');
            await page.waitForSelector(mark, {hidden: true});
            await clickToolbarButtonWhenEnabled(page, 'Redo');
            await page.waitForSelector(mark, {visible: true});
            expect((await readState()).totalPages).toBe(3);
        }
    }, 240_000);

    it(
        'keeps every compact label through mutations, save, and reopen',
        async () => {
            const pdfPath = await createCompactPageLabelsFixturePdf(`compact-page-labels-${Date.now()}.pdf`, PAGE_COUNT);
            const insertionSourcePath = await createMultiPageTextFixturePdf(`compact-page-labels-insert-${Date.now()}.pdf`, 1);
            let expected = labelsFromRanges(PAGE_COUNT, initialRanges);
            session = await startElectronE2ESession(`e2e-compact-page-labels-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForPdfLoaded(session.page, 60_000);
            await waitForViewerInteractive(session.page, 60_000);
            await waitForLabels(session, expected);

            await runCommand(session, 'handlePageRotate', [[1], 90]);
            await waitForPageOperationComplete(session);

            await runCommand(session, 'handlePageDelete', [[20]]);
            expected = expected.filter((_, index) => index !== 19);
            await waitForSemanticLabels(session, expected);
            const denseCheckpoint = await readWorkspaceStateValues<{
                pageLabels?: string[] | Record<string, string> | null;
                totalPages?: number;
            }>(session.page, ['pageLabels', 'totalPages']);
            expect(denseCheckpoint.totalPages).toBe(200);
            expect(denseCheckpoint.pageLabels).not.toBeNull();

            const reorder = Array.from({length: expected.length}, (_, index) => index + 1);
            [reorder[29], reorder[30]] = [reorder[30]!, reorder[29]!];
            expected = reorder.map((page) => expected[page - 1]!);
            await runCommand(session, 'handlePageReorder', [reorder]);

            await runCommand(session, 'handleCropPages', [
                [40],
                {
                    top: 5,
                    bottom: 5,
                    left: 5,
                    right: 5,
                },
            ]);

            const move = {
                pageCount: expected.length,
                startPage: 50,
                endPage: 50,
                insertAt: 120,
            };
            const moved = expected.splice(move.startPage - 1, 1)[0]!;
            expected.splice(move.insertAt - 1, 0, moved);
            await runCommand(session, 'handlePageMove', [move]);

            const insertionAfterPage = await insertOnePageThroughWorkspace(session, insertionSourcePath);
            // An unlabelled source page continues the destination Appendix alphabetic range.
            expected.splice(insertionAfterPage, 0, 'Appendix-zz');
            await waitForSemanticLabels(session, expected);

            await runCommand(session, 'handleSave', []);

            const savedSession = session;
            session = null;
            await savedSession.stop();
            session = await startElectronE2ESession(`e2e-compact-page-labels-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForPdfLoaded(session.page, 60_000);
            await waitForViewerInteractive(session.page, 60_000);
            await waitForSemanticLabels(session, expected);
            const finalState = await readWorkspaceStateValues<{
                pageLabels?: string[] | Record<string, string> | null;
                totalPages?: number;
            }>(session.page, ['pageLabels', 'totalPages']);
            expect(finalState.totalPages).toBe(201);
            expect(finalState.pageLabels).toBeNull();
        },
        TEST_TIMEOUT_MS,
    );
});
