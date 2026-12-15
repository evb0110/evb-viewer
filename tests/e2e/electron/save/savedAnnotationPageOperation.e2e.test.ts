import { mkdtemp, readFile, rm, mkdir, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import type { IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import type { Page } from 'puppeteer-core';
import { PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFRawStream, PDFString } from 'pdf-lib';
import { expect, it } from 'vitest';
import { createMultiPageTextFixturePdf, readPdfMetadataWithQpdf } from '@tests/e2e/electron/helpers/fixtures';
import { startElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {
    clickAnnotationTool,
    clickLatestVisibleNoteWindowClose,
    createCanonicalTextBoxWithPointer,
    createStickyNoteWithPointer,
    createTextMarkupWithPointer,
    selectAllFocusedAnnotationText,
    waitForNoOpenNoteWindows,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    goToPageViaToolbar,
    openDocumentSidebarTab,
    saveViaVisibleToolbar,
    waitForToolbarCurrentPage,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { clickAsUser, clickFoundAsUser, revealForPointer } from '@tests/e2e/electron/helpers/userInput';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import { getActiveWorkspaceWorkingCopyPath, readDocumentBytes } from '@tests/e2e/electron/helpers/electronApiHelpers';

// Tagged books remain editable; saved subsets retain only the selected pages and their tags.
it('preserves tagged pages through real page deletion input', async () => {
    const evidence = resolve('.devkit/extract-structure', process.env.EVB_STRUCTURE_PROOF_PHASE ?? 'after', 'delete');
    await mkdir(evidence, { recursive: true });
    const book = await PDFDocument.load(await readFile(resolve('tests/fixtures/electron/pdf-preservation/tagged.pdf')));
    const scan = await book.embedPng(await readFile(resolve('tests/fixtures/browser/rtl-ocr/pointed-hebrew-scan.png')));
    for (const [index, page] of book.getPages().entries()) {
        page.drawImage(scan, {
            x: 0,
            y: 0,
            width: 200,
            height: 200,
        });
        page.drawText(`Scanned book page ${index + 1}`, {
            x: 10,
            y: 10,
            size: 10,
            opacity: 0,
        });
    }
    const tagged = await book.save();
    const ordinary = await readFile(resolve('tests/fixtures/electron/generated-text.pdf'));
    const inputPath = join(evidence, 'input.pdf');
    const extractedPath = join(evidence, 'extracted.pdf');
    await writeFile(inputPath, tagged);
    await writeFile(extractedPath, ordinary);
    const original = await readFile(inputPath);
    let session: IElectronE2ESession | undefined;
    try {
        session = await startElectronE2ESession('e2e-tagged-refusal-delete', {
            clean: true,
            initialOpenPaths: [inputPath],
            extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: extractedPath },
        });
        const { page } = session;
        await waitForViewerInteractive(page);
        await openDocumentSidebarTab(page, 'Pages');
        await clickAsUser(page, '.editor-pane.is-active .workspace-host[data-workspace-active="true"] [data-thumbnail-page="1"]', {
            button: 'right',
        });
        const label = 'Delete Pages';
        await clickFoundAsUser(
            page,
            (text: string) =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                    (element) => element.textContent?.trim() === text,
                ),
            label,
            { description: label },
        );
        await page.waitForFunction(
            () =>
                (window as IE2EWindow).__evbTestApi?.readActiveWorkspaceStateValues(['isPageOperationInProgress'])
                    .isPageOperationInProgress === false,
        );
        expect(await page.$$eval('.app-toast-failure', (elements) => elements.map((element) => element.textContent).join('\n'))).toBe('');
        await waitForViewerInteractive(page);
        await page.waitForSelector(
            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .page_container--rendered canvas',
            { visible: true },
        );
        await page.screenshot({ path: join(evidence, 'result.png') });
        const saved = await PDFDocument.load(await readDocumentBytes(page));
        expect(saved.getPageCount()).toBe(1);
        expect(await readFile(inputPath)).toEqual(original);
        const imageBytes = (pdf: PDFDocument) =>
            pdf.context
                .enumerateIndirectObjects()
                .map(([, object]) => object)
                .filter(
                    (object): object is PDFRawStream =>
                        object instanceof PDFRawStream && object.dict.get(PDFName.of('Subtype')) === PDFName.of('Image'),
                )
                .map((object) => Buffer.from(object.getContents()).toString('base64'));
        expect(imageBytes(saved)).toEqual(expect.arrayContaining(imageBytes(book)));
        // Nothing of the removed page may stay readable in an older revision.
        const actualTexts = saved.context
            .enumerateIndirectObjects()
            .flatMap(([, object]) =>
                object instanceof PDFDict ? [object.lookupMaybe(PDFName.of('ActualText'), PDFString, PDFHexString)?.decodeText()] : [],
            );
        expect(actualTexts).not.toContain('ORIGINAL-1');
        const root = saved.catalog.lookup(PDFName.of('StructTreeRoot'), PDFDict);
        expect(root.lookup(PDFName.of('K'), PDFArray).size()).toBe(1);
    } finally {
        await session?.stop();
    }
});

async function readAnnotations(path: string) {
    const pdf = await PDFDocument.load(await readFile(path));
    const annotations = pdf.getPages().flatMap((page, index) => {
        const entries = page.node.Annots();
        return (
            entries?.asArray().flatMap((entry) => {
                const annotation = pdf.context.lookupMaybe(entry, PDFDict);
                if (!annotation) {
                    return [];
                }
                const text = annotation.get(PDFName.of('Contents'));
                const subtype = String(annotation.get(PDFName.of('Subtype')));
                if (subtype === '/Popup') {
                    return [];
                }
                return [
                    {
                        page: index + 1,
                        subtype,
                        text: text instanceof PDFString || text instanceof PDFHexString ? text.decodeText() : '',
                        rect: annotation
                            .lookupMaybe(PDFName.of('Rect'), PDFArray)
                            ?.asArray()
                            .map((value) => Number(String(value))),
                    },
                ];
            }) ?? []
        );
    });
    return {
        count: pdf.getPageCount(),
        annotations,
    };
}

async function selectTextBox(page: Page, text: string, count = 1) {
    await clickAnnotationTool(page, 'Select');
    await clickFoundAsUser(
        page,
        (expected: string) =>
            Array.from(
                document.querySelectorAll<HTMLElement>(
                    '.editor-pane.is-active .pdf-annotation-editor-layer [data-annotation-kind="text-box"]',
                ),
            ).find((element) => element.textContent?.trim() === expected),
        text,
        {
            description: text,
            count,
        },
    );
}

it('materializes edits, deletion and a moved saved note before deleting an earlier page', async () => {
    const path = await createMultiPageTextFixturePdf('saved-annotation-page-operation.pdf', 8);
    const stateDirectory = await mkdtemp(join(tmpdir(), 'saved-annotation-page-operation-'));
    let session: IElectronE2ESession | undefined;
    try {
        session = await startElectronE2ESession('e2e-saved-annotation-page-operation', {
            initialOpenPaths: [path],
            extraEnv: { EVB_APP_STATE_DIR: join(stateDirectory, 'initial') },
        });
        const page = session.page;
        await waitForViewerInteractive(page);
        await goToPageViaToolbar(page, 5);
        await createCanonicalTextBoxWithPointer(
            page,
            'Before edit',
            {
                x: 0.32,
                y: 0.24,
            },
            5,
        );
        await createCanonicalTextBoxWithPointer(
            page,
            'Remove this box',
            {
                x: 0.32,
                y: 0.47,
            },
            5,
        );
        await createStickyNoteWithPointer(
            page,
            'Keep this note',
            {
                x: 0.6,
                y: 0.4,
            },
            5,
            { allowClearPointSearch: true },
        );
        await clickLatestVisibleNoteWindowClose(page);
        await waitForNoOpenNoteWindows(page);
        await saveViaVisibleToolbar(page);
        const baseline = await readAnnotations(path);
        expect(baseline.annotations).toHaveLength(3);
        const savedNote = baseline.annotations.find((annotation) => annotation.text === 'Keep this note');
        expect(savedNote?.subtype).toBe('/Text');

        await selectTextBox(page, 'Before edit', 2);
        await page.waitForSelector('.pdf-annotation-editor-text-box.is-editing [contenteditable="true"]');
        await selectAllFocusedAnnotationText(page);
        await page.keyboard.type('After edit');
        const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
        await page.keyboard.down(modifier);
        await page.keyboard.press('Enter');
        await page.keyboard.up(modifier);
        await selectTextBox(page, 'Remove this box');
        await page.keyboard.press('Delete');
        // Finish the deletion before the independent note move changes selection.
        await page.waitForFunction(
            () =>
                !Array.from(
                    document.querySelectorAll<HTMLElement>(
                        '.editor-pane.is-active .pdf-annotation-editor-layer [data-annotation-kind="text-box"]',
                    ),
                ).some((element) => element.textContent?.trim() === 'Remove this box'),
        );

        const marker = await revealForPointer(page, '.editor-pane.is-active .pdf-annotation-editor-note');
        await page.mouse.move(marker.x, marker.y);
        await page.mouse.down();
        await page.mouse.move(marker.x + 40, marker.y + 30, { steps: 8 });
        await page.mouse.up();
        if (await page.$('.note-window__close')) {
            await clickLatestVisibleNoteWindowClose(page);
        }
        await goToPageViaToolbar(page, 5);
        await createTextMarkupWithPointer(page, 'Highlight', 0, 5);
        await clickAnnotationTool(page, 'Select');

        await openDocumentSidebarTab(page, 'Pages');
        await clickAsUser(page, '.editor-pane.is-active [data-thumbnail-page="2"]', { button: 'right' });
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                    (element) => element.textContent?.trim() === 'Delete Pages',
                ),
            null,
            { description: 'Delete page 2' },
        );
        await page.waitForFunction(() => {
            const api = (window as IE2EWindow).__evbTestApi;
            return (
                api?.readActiveWorkspaceStateValues(['isPageOperationInProgress']).isPageOperationInProgress === false &&
                (document.querySelector('.page-controls-total')?.textContent?.trim() === '7' ||
                    document.querySelector('.app-toast-failure'))
            );
        });
        expect(await page.$('.app-toast-failure')).toBeNull();
        expect(await page.$eval('.page-controls-total', (element) => element.textContent?.trim())).toBe('7');
        await saveViaVisibleToolbar(page);
        const saved = await readAnnotations(path);
        expect(saved.count).toBe(7);
        expect(saved.annotations).toHaveLength(3);
        expect(
            saved.annotations.map(({ page: number, subtype, text }) => ({
                number,
                subtype,
                text,
            })),
        ).toEqual(
            expect.arrayContaining([
                {
                    number: 4,
                    subtype: '/FreeText',
                    text: 'After edit',
                },
                {
                    number: 4,
                    subtype: '/Text',
                    text: 'Keep this note',
                },
                {
                    number: 4,
                    subtype: '/Highlight',
                    text: '',
                },
            ]),
        );
        expect(saved.annotations.find((annotation) => annotation.text === 'Keep this note')?.rect).not.toEqual(savedNote?.rect);

        await session.stop();
        session = await startElectronE2ESession('e2e-saved-annotation-page-operation-reopen', {
            initialOpenPaths: [path],
            extraEnv: { EVB_APP_STATE_DIR: join(stateDirectory, 'reopen') },
        });
        await waitForViewerInteractive(session.page);
        await clickAsUser(session.page, '.page-controls button[aria-label^="First Page"]');
        await waitForToolbarCurrentPage(session.page, 1);
        for (let number = 2; number <= 4; number += 1) {
            await clickAsUser(session.page, '.page-controls button[aria-label^="Next Page"]');
            await waitForToolbarCurrentPage(session.page, number);
        }
        await waitForViewerInteractive(session.page);
        const rendered = await session.page.evaluate(() =>
            Array.from(document.querySelectorAll<HTMLElement>('.pdf-annotation-editor-layer [data-annotation-kind]'))
                .filter((element) => element.closest<HTMLElement>('.page_container')?.dataset.page === '4')
                .map((element) => ({
                    kind: element.dataset.annotationKind,
                    text: element.textContent?.trim(),
                })),
        );
        expect(rendered).toEqual(
            expect.arrayContaining([
                {
                    kind: 'text-box',
                    text: 'After edit',
                },
                expect.objectContaining({ kind: 'note' }),
                expect.objectContaining({ kind: 'text-markup' }),
            ]),
        );
        expect(await readAnnotations(path)).toEqual(saved);
    } finally {
        await session?.stop();
        await rm(stateDirectory, {
            recursive: true,
            force: true,
        });
    }
});

it('recovers object damage for Delete with one Undo, Redo and a saved surviving page', async () => {
    const directory = await mkdtemp(join(tmpdir(), 'damaged-delete-'));
    const input = join(directory, 'damaged.pdf');
    const original = await readFile(resolve('native/pdf-page-ops/tests/fixtures/damaged-recovery/object-identity.pdf'));
    await writeFile(input, original);
    let session: IElectronE2ESession | undefined;
    try {
        session = await startElectronE2ESession('e2e-damaged-delete', { clean: true, initialOpenPaths: [input] });
        const { page } = session;
        await waitForViewerInteractive(page);
        const workingPath = await getActiveWorkspaceWorkingCopyPath(page);
        expect((await PDFDocument.load(await readDocumentBytes(page, workingPath))).getPageCount()).toBe(2);
        await openDocumentSidebarTab(page, 'Pages');
        await clickAsUser(page, '.editor-pane.is-active [data-thumbnail-page="1"]', { button: 'right' });
        await clickFoundAsUser(
            page,
            () =>
                Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find(
                    (element) => element.textContent?.trim() === 'Delete Pages',
                ),
            undefined,
            { description: 'Delete Pages' },
        );
        const waitPages = async (count: number) => {
            await page.waitForFunction(
                (expected) => {
                    const state = (window as IE2EWindow).__evbTestApi?.getActiveToolbarSnapshot();
                    return (
                        (state?.totalPages === expected &&
                            !state.isPageOperationInProgress &&
                            !state.documentBusy &&
                            !state.isHistoryBusy) ||
                        document.querySelector('.app-toast-failure') !== null
                    );
                },
                {},
                count,
            );
            expect(await page.evaluate(() => (window as IE2EWindow).__evbTestApi?.getActiveToolbarSnapshot()?.totalPages)).toBe(count);
        };
        await waitPages(1);
        expect(await readFile(input)).toEqual(original);
        const action = async (name: string) =>
            clickFoundAsUser(
                page,
                (label) =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('button')).find(
                        (button) => button.getAttribute('aria-label') === label && !button.disabled,
                    ),
                name,
                { description: name },
            );
        await action('Undo');
        await waitPages(2);
        expect(await page.evaluate(() => (window as IE2EWindow).__evbTestApi?.getActiveToolbarSnapshot()?.canUndo)).toBe(false);
        // The repair is internal: one Undo returns directly to both original pages.
        expect((await PDFDocument.load(await readDocumentBytes(page, workingPath))).getPageCount()).toBe(2);
        // Undo can keep the surviving page in view. Visit the restored page
        // rather than relying on an offscreen text layer being rendered.
        await waitForViewerInteractive(page);
        await clickAsUser(page, '.editor-pane.is-active [data-thumbnail-page="1"]');
        await waitForToolbarCurrentPage(page, 1);
        await page.waitForFunction(() =>
            Array.from(document.querySelectorAll('.editor-pane.is-active .page_container[data-page="1"] .text-layer span')).some((span) =>
                span.textContent?.includes('First page'),
            ),
        );
        await action('Redo');
        await waitPages(1);
        await waitForViewerInteractive(page);
        await page.waitForFunction(() =>
            Array.from(document.querySelectorAll('.editor-pane.is-active .text-layer span')).some((span) =>
                span.textContent?.includes('Second page'),
            ),
        );
        expect(await readFile(input)).toEqual(original);
        await saveViaVisibleToolbar(page);
        const saved = await readFile(input);
        expect(saved).not.toEqual(original);
        expect((await PDFDocument.load(saved)).getPageCount()).toBe(1);
        await readPdfMetadataWithQpdf(input);
        await session.resetForE2E();
        await session.command('openPdf', [input]);
        await waitForViewerInteractive(page);
        await waitPages(1);
        await page.waitForFunction(() =>
            Array.from(document.querySelectorAll('.editor-pane.is-active .text-layer span')).some((span) =>
                span.textContent?.includes('Second page'),
            ),
        );
    } catch (error) {
        await session?.captureFailureArtifacts('damaged-delete');
        throw error;
    } finally {
        await session?.stop();
        await rm(directory, { recursive: true, force: true });
    }
});
