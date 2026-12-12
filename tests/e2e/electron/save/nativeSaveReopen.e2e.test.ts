import { afterEach, describe, expect, it, onTestFinished } from 'vitest';
import { readFile, rm, symlink } from 'node:fs/promises';
import {
    createMultiPageTextFixturePdf,
    createOutlinePageLabelFixturePdf,
    readPdfMetadataWithQpdf,
    readPdfTextAnnotationRecords,
    readPdfAnnotationSummary,
} from '@tests/e2e/electron/helpers/fixtures';
import {
    openAnnotationsTab,
    openPdfInApp,
    saveViaWindowHandle,
    waitForActiveDocumentSource,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    clickAnnotationTool,
    createCanonicalTextBoxWithPointer,
    setAnnotationColor,
    selectAllFocusedAnnotationText,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import { callWorkspaceCommand, readWorkspaceStateValues, requireWorkspaceCommand } from '@tests/e2e/electron/helpers/workspaceExpose';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import type { evaluateInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { clickAsUser } from '@tests/e2e/electron/helpers/userInput';
import type { KeyInput } from 'puppeteer-core';
import type { IE2EWindow } from '@tests/e2e/electron/helpers/e2EWindow';
import type { TAnnotationResizeHandle } from '@app/modules/pdf-viewer/engine/annotation-editor-geometry/annotationEditorGeometry';

const NATIVE_SAVE_REOPEN_TIMEOUT_MS = 120_000;

interface ICanonicalAnnotationSnapshot {
    comments: Array<Record<string, unknown>>;
    shapes: Array<Record<string, unknown>>;
}

interface IDisplayRect {
    left: number;
    top: number;
    width: number;
    height: number;
}

interface IAnnotationDirtyState {
    annotationDirty?: boolean;
    fileDirty?: boolean;
    annotationDirtyEntityCount?: number;
    hasPendingUnsavedChanges?: boolean;
}

interface IQpdfOutline {
    title?: string;
    destpageposfrom1?: number;
    kids?: IQpdfOutline[];
}

function flattenQpdfOutlines(outlines: IQpdfOutline[]): Array<{
    title: string;
    page: number;
    depth: number;
}> {
    return outlines.flatMap((outline) => [
        ...(typeof outline.title === 'string' && typeof outline.destpageposfrom1 === 'number'
            ? [
                  {
                      title: outline.title,
                      page: outline.destpageposfrom1,
                      depth: 0,
                  },
              ]
            : []),
        ...flattenQpdfOutlines(outline.kids ?? []).map((item) => ({
            ...item,
            depth: item.depth + 1,
        })),
    ]);
}

async function waitForOpenedPdf(session: IElectronE2ESession, path: string) {
    // Startup events can predate the CDP attachment after a fresh-process
    // reopen. Verify the exact active source and rendered UI instead.
    await waitForActiveDocumentSource(session.page, path, 45_000);
    await waitForPdfLoaded(session.page, 45_000);
    await waitForViewerInteractive(session.page, 45_000);
}

function asRecord(value: unknown): Record<string, unknown> | null {
    return value !== null && typeof value === 'object' && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

function numberField(record: Record<string, unknown>, name: string) {
    const value = record[name];
    return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function stringField(record: Record<string, unknown>, name: string) {
    const value = record[name];
    return typeof value === 'string' ? value : null;
}

function roundGeometry(value: number) {
    return Math.round(value * 10_000) / 10_000;
}

function normalizedRect(value: unknown): IDisplayRect | null {
    const record = asRecord(value);
    if (!record) {
        return null;
    }
    const left = numberField(record, 'left');
    const top = numberField(record, 'top');
    const width = numberField(record, 'width');
    const height = numberField(record, 'height');
    return left === null || top === null || width === null || height === null
        ? null
        : {
              left: roundGeometry(left),
              top: roundGeometry(top),
              width: roundGeometry(width),
              height: roundGeometry(height),
          };
}

function normalizedPoints(value: unknown): unknown {
    if (!Array.isArray(value)) {
        return null;
    }
    return value.map((point) => {
        if (Array.isArray(point)) {
            return normalizedPoints(point);
        }
        const record = asRecord(point);
        if (!record) {
            return point;
        }
        const x = numberField(record, 'x');
        const y = numberField(record, 'y');
        return x === null || y === null
            ? point
            : {
                  x: roundGeometry(x),
                  y: roundGeometry(y),
              };
    });
}

function canonicalAnnotationFingerprint(snapshot: ICanonicalAnnotationSnapshot) {
    const comments = snapshot.comments
        .map((comment) => ({
            pageIndex: numberField(comment, 'pageIndex'),
            text: stringField(comment, 'text'),
            subtype: stringField(comment, 'subtype'),
            color: stringField(comment, 'color'),
            fillColor: stringField(comment, 'fillColor'),
            opacity: numberField(comment, 'opacity') === null ? null : roundGeometry(numberField(comment, 'opacity')!),
            strokeWidth: numberField(comment, 'strokeWidth') === null ? null : roundGeometry(numberField(comment, 'strokeWidth')!),
            markerRect: normalizedRect(comment.markerRect),
        }))
        .sort((left, right) => JSON.stringify(left).localeCompare(JSON.stringify(right)));
    const shapes = snapshot.shapes
        .map((shape) => ({
            pageIndex: numberField(shape, 'pageIndex'),
            pdfSubtype: stringField(shape, 'pdfSubtype'),
            x: numberField(shape, 'x') === null ? null : roundGeometry(numberField(shape, 'x')!),
            y: numberField(shape, 'y') === null ? null : roundGeometry(numberField(shape, 'y')!),
            width: numberField(shape, 'width') === null ? null : roundGeometry(numberField(shape, 'width')!),
            height: numberField(shape, 'height') === null ? null : roundGeometry(numberField(shape, 'height')!),
            x2: numberField(shape, 'x2') === null ? null : roundGeometry(numberField(shape, 'x2')!),
            y2: numberField(shape, 'y2') === null ? null : roundGeometry(numberField(shape, 'y2')!),
            color: stringField(shape, 'color'),
            fillColor: stringField(shape, 'fillColor'),
            opacity: numberField(shape, 'opacity') === null ? null : roundGeometry(numberField(shape, 'opacity')!),
            strokeWidth: numberField(shape, 'strokeWidth') === null ? null : roundGeometry(numberField(shape, 'strokeWidth')!),
            points: normalizedPoints(shape.points),
            strokes: normalizedPoints(shape.strokes),
        }))
        .sort((left, right) => JSON.stringify(left).localeCompare(JSON.stringify(right)));
    return JSON.stringify({
        comments,
        shapes,
    });
}

async function readCanonicalAnnotationSnapshot(page: Parameters<typeof evaluateInPage>[0]): Promise<ICanonicalAnnotationSnapshot> {
    return page.evaluate(async (): Promise<ICanonicalAnnotationSnapshot> => {
        const api = (window as IE2EWindow).__evbTestApi;
        const copyValue = (value: unknown): unknown => {
            if (Array.isArray(value)) {
                return value.map(copyValue);
            }
            if (value !== null && typeof value === 'object') {
                return Object.fromEntries(Object.entries(value).map(([key, nestedValue]) => [key, copyValue(nestedValue)]));
            }
            return value;
        };
        const state = api?.readActiveWorkspaceStateValues<{ annotationComments?: unknown[] }>(['annotationComments']);
        const shapeResult = await api?.callActiveWorkspaceCommand<unknown[]>('getAllShapes');
        const comments = Array.isArray(state?.annotationComments)
            ? state.annotationComments.flatMap((comment) => {
                  const copied = copyValue(comment);
                  return copied !== null && typeof copied === 'object' && !Array.isArray(copied) ? [copied as Record<string, unknown>] : [];
              })
            : [];
        const shapes = Array.isArray(shapeResult?.value)
            ? shapeResult.value.flatMap((shape) => {
                  const copied = copyValue(shape);
                  return copied !== null && typeof copied === 'object' && !Array.isArray(copied) ? [copied as Record<string, unknown>] : [];
              })
            : [];
        return {
            comments,
            shapes,
        };
    });
}

async function waitForTextBoxDisplay(page: Parameters<typeof evaluateInPage>[0]) {
    await page.waitForFunction(
        () => Boolean(document.querySelector('.editor-pane.is-active .page_container[data-page="1"] [data-annotation-kind="text-box"]')),
        { timeout: 20_000 },
    );
}

function findTextBoxComment(snapshot: ICanonicalAnnotationSnapshot, expectedText?: string) {
    return (
        snapshot.comments.find(
            (comment) =>
                stringField(comment, 'subtype') === 'FreeText' &&
                normalizedRect(comment.markerRect) !== null &&
                (expectedText === undefined || stringField(comment, 'text') === expectedText),
        ) ?? null
    );
}

function findTextBoxById(snapshot: ICanonicalAnnotationSnapshot, annotationId: string) {
    return (
        snapshot.comments.find(
            (comment) => stringField(comment, 'subtype') === 'FreeText' && stringField(comment, 'appAnnotationId') === annotationId,
        ) ?? null
    );
}

async function readPagePoint(page: Parameters<typeof evaluateInPage>[0], xRatio: number, yRatio: number) {
    return page.evaluate(
        (ratios: { x: number; y: number }) => {
            const pageContainer = document.querySelector<HTMLElement>('.editor-pane.is-active .page_container[data-page="1"]');
            if (!pageContainer) {
                return null;
            }
            pageContainer.scrollIntoView({
                block: 'center',
                inline: 'center',
            });
            const rect = pageContainer.getBoundingClientRect();
            return {
                x: rect.left + rect.width * ratios.x,
                y: rect.top + rect.height * ratios.y,
            };
        },
        {
            x: xRatio,
            y: yRatio,
        },
    );
}

async function readTextBoxScreenPoints(page: Parameters<typeof evaluateInPage>[0], handle: TAnnotationResizeHandle | null = null) {
    return page.evaluate((requestedHandle: TAnnotationResizeHandle | null) => {
        const pageContainer = document.querySelector<HTMLElement>('.editor-pane.is-active .page_container[data-page="1"]');
        const textBox = pageContainer?.querySelector<HTMLElement>('.pdf-annotation-editor-text-box[data-annotation-kind="text-box"]');
        if (!pageContainer || !textBox) {
            return null;
        }
        const pageRect = pageContainer.getBoundingClientRect();
        const boxRect = textBox.getBoundingClientRect();
        const handleElement = requestedHandle
            ? pageContainer.querySelector<HTMLElement>(`[data-pdf-annotation-resize-handle="${requestedHandle}"]`)
            : null;
        const handleRect = handleElement?.getBoundingClientRect();
        return {
            page: {
                left: pageRect.left,
                top: pageRect.top,
                right: pageRect.right,
                bottom: pageRect.bottom,
            },
            box: {
                left: boxRect.left,
                top: boxRect.top,
                right: boxRect.right,
                bottom: boxRect.bottom,
                width: boxRect.width,
                height: boxRect.height,
            },
            style: {
                color: window.getComputedStyle(textBox).color,
                fontSize: window.getComputedStyle(textBox).fontSize,
            },
            handle: handleRect
                ? {
                      x: handleRect.left + handleRect.width / 2,
                      y: handleRect.top + handleRect.height / 2,
                  }
                : null,
        };
    }, handle);
}

async function readTextBoxComputedStyle(page: Parameters<typeof evaluateInPage>[0], annotationId?: string) {
    return page.evaluate((id: string | null) => {
        const textBoxes = Array.from(
            document.querySelectorAll<HTMLElement>('.pdf-annotation-editor-text-box[data-annotation-kind="text-box"]'),
        );
        const textBox = id === null ? textBoxes[0] : textBoxes.find((candidate) => candidate.dataset.annotationId === id);
        if (!textBox) {
            return null;
        }
        const style = window.getComputedStyle(textBox);
        const scaleFactor = Number.parseFloat(style.getPropertyValue('--scale-factor')) || 1;
        const userUnit = Number.parseFloat(style.getPropertyValue('--user-unit')) || 1;
        const fontSizeCssPixels = Number.parseFloat(style.fontSize);
        return {
            // Resting glyphs live on the page canvas; the editor keeps its text color in the caret.
            color: style.caretColor,
            fontSize: Number.isFinite(fontSizeCssPixels) ? Number((fontSizeCssPixels / (scaleFactor * userUnit)).toFixed(3)) : null,
        };
    }, annotationId ?? null);
}

async function readTextBoxPaintedStyle(page: Parameters<typeof evaluateInPage>[0], annotationId: string, expectedColor: string) {
    const style = await readTextBoxComputedStyle(page, annotationId);
    if (!style) {
        return null;
    }
    const colorMatches = await page.evaluate(
        (expected: { id: string; color: string }) => {
            const textBox = Array.from(
                document.querySelectorAll<HTMLElement>(
                    '.editor-pane.is-active .pdf-annotation-editor-text-box[data-annotation-kind="text-box"]',
                ),
            ).find((entity) => entity.dataset.annotationId === expected.id);
            const canvas = textBox?.closest('.page_container')?.querySelector<HTMLCanvasElement>('.page_canvas__render-layer canvas');
            const context = canvas?.getContext('2d');
            if (!textBox || !canvas || !context) {
                return false;
            }
            const box = textBox.getBoundingClientRect();
            const bounds = canvas.getBoundingClientRect();
            if (box.width <= 0 || box.height <= 0 || bounds.width <= 0 || bounds.height <= 0) {
                return false;
            }
            const left = Math.max(0, Math.floor(((box.left - bounds.left) * canvas.width) / bounds.width));
            const top = Math.max(0, Math.floor(((box.top - bounds.top) * canvas.height) / bounds.height));
            const right = Math.min(canvas.width, Math.ceil(((box.right - bounds.left) * canvas.width) / bounds.width));
            const bottom = Math.min(canvas.height, Math.ceil(((box.bottom - bounds.top) * canvas.height) / bounds.height));
            if (right <= left || bottom <= top) {
                return false;
            }
            const rgb = expected.color
                .match(/^rgb\((\d+), (\d+), (\d+)\)$/u)
                ?.slice(1)
                .map(Number);
            if (!rgb) {
                throw new Error(`Expected an opaque text color, received ${expected.color}`);
            }
            const pixels = context.getImageData(left, top, right - left, bottom - top).data;
            for (let index = 0; index < pixels.length; index += 4) {
                if (pixels[index] === rgb[0] && pixels[index + 1] === rgb[1] && pixels[index + 2] === rgb[2] && pixels[index + 3] === 255) {
                    return true;
                }
            }
            return false;
        },
        {
            id: annotationId,
            color: expectedColor,
        },
    );
    return {
        ...style,
        color: colorMatches ? expectedColor : null,
    };
}

async function increaseSelectedTextBoxFontSize(page: Parameters<typeof evaluateInPage>[0]) {
    const fontSizeInput = await page.waitForSelector(
        '.editor-pane.is-active [data-annotation-inspector][data-target="selection"] input[aria-label="Text Size"]',
        {
            visible: true,
            timeout: 20_000,
        },
    );
    if (!fontSizeInput) {
        throw new Error('The selected text box font-size control was not mounted');
    }
    const currentSize = await fontSizeInput.evaluate((input) => Number((input as HTMLInputElement).value));
    expect(Number.isFinite(currentSize)).toBe(true);
    await clickAsUser(page, fontSizeInput, { count: 3 });
    await page.keyboard.type(String(currentSize + 1));
    await page.keyboard.press('Tab');
    await expect
        .poll(() => fontSizeInput.evaluate((input) => Number((input as HTMLInputElement).value)), { timeout: 20_000 })
        .toBe(currentSize + 1);
}

async function dragPointer(
    page: Parameters<typeof evaluateInPage>[0],
    start: {
        x: number;
        y: number;
    },
    end: {
        x: number;
        y: number;
    },
) {
    await page.mouse.move(start.x, start.y);
    await page.mouse.down();
    await page.mouse.move(end.x, end.y, { steps: 5 });
    await page.mouse.up();
}

async function pressModifiedKey(page: Parameters<typeof evaluateInPage>[0], key: KeyInput) {
    const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
    await page.keyboard.down(modifier);
    await page.keyboard.press(key);
    await page.keyboard.up(modifier);
}

async function runHistoryAction(page: Parameters<typeof evaluateInPage>[0], action: 'undo' | 'redo') {
    const result = await requireWorkspaceCommand<Record<string, unknown>>(page, 'runAgentAction', [`history.${action}`, {}]);
    expect(result?.ok).toBe(true);
}

async function readAnnotationDirtyState(page: Parameters<typeof evaluateInPage>[0]) {
    const values = await readWorkspaceStateValues<{ dirtyState?: IAnnotationDirtyState }>(page, ['dirtyState']);
    return values.dirtyState;
}

describe('Electron E2E - native save and reopen', () => {
    let session: IElectronE2ESession | null = null;

    afterEach(async () => {
        await session?.stop();
        session = null;
    });

    it(
        'saves annotation changes as a separate file and continues editing after fresh reopen',
        async () => {
            const sourcePath = await createMultiPageTextFixturePdf(`native-save-as-source-${Date.now()}.pdf`, 1);
            const destinationPath = sourcePath.replace(/\.pdf$/u, '-copy.pdf');
            onTestFinished(() => rm(destinationPath, { force: true }));
            const sourceBytes = await readFile(sourcePath);
            session = await startElectronE2ESession(`e2e-native-save-as-${Date.now()}`, {
                clean: true,
                extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: destinationPath },
                initialOpenPaths: [sourcePath],
            });
            await waitForOpenedPdf(session, sourcePath);
            await createCanonicalTextBoxWithPointer(session.page, 'Save As first text', {
                x: 0.25,
                y: 0.3,
            });
            await expect(callWorkspaceCommand<boolean>(session.page, 'handleSaveAs')).resolves.toEqual({
                called: true,
                value: true,
            });
            expect(await readFile(sourcePath)).toEqual(sourceBytes);
            expect(await readPdfTextAnnotationRecords(destinationPath)).toEqual(
                expect.arrayContaining([expect.objectContaining({ contents: 'Save As first text' })]),
            );
            const activePath = process.platform === 'win32' ? destinationPath : `${destinationPath}.alias.pdf`;
            if (activePath !== destinationPath) {
                await symlink(destinationPath, activePath);
                onTestFinished(() => rm(activePath, { force: true }));
            }
            await openPdfInApp(session.page, activePath);
            expect(await session.page.$$eval('.editor-pane.is-active .tab[data-tab-id]', (tabs) => tabs.length)).toBe(1);
            await clickAsUser(session.page, '.editor-pane.is-active .tab.is-active .tab-close');
            await openPdfInApp(session.page, destinationPath);
            await waitForOpenedPdf(session, destinationPath);
            await session.stop();
            session = await startElectronE2ESession(`e2e-native-save-as-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [destinationPath],
            });
            await waitForOpenedPdf(session, destinationPath);
            await createCanonicalTextBoxWithPointer(session.page, 'Save As second text', {
                x: 0.25,
                y: 0.55,
            });
            await saveViaWindowHandle(session.page);
            expect(await readPdfTextAnnotationRecords(destinationPath)).toEqual(
                expect.arrayContaining([
                    expect.objectContaining({ contents: 'Save As first text' }),
                    expect.objectContaining({ contents: 'Save As second text' }),
                ]),
            );
            expect(await readFile(sourcePath)).toEqual(sourceBytes);
        },
        NATIVE_SAVE_REOPEN_TIMEOUT_MS,
    );

    it(
        'creates, edits, resizes, moves, recolors, undoes, saves, and reopens a text box',
        async () => {
            const pdfPath = await createMultiPageTextFixturePdf(`native-save-reopen-${Date.now()}-created-text-box.pdf`, 1);

            session = await startElectronE2ESession(`e2e-native-save-reopen-created-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session, pdfPath);
            await openAnnotationsTab(session.page, 30_000);
            await clickAnnotationTool(session.page, 'Text');

            const creationPoint = await readPagePoint(session.page, 0.1, 0.52);
            expect(creationPoint).not.toBeNull();
            if (!creationPoint) {
                throw new Error('The empty fixture page was not mounted');
            }
            // An annotation deleted before its first save has no PDF object to delete.
            await session.page.mouse.click(creationPoint.x, creationPoint.y);
            const editorSelector = '.editor-pane.is-active .pdf-annotation-editor-text-box [contenteditable="true"]';
            await session.page.waitForSelector(editorSelector, {
                visible: true,
                timeout: 20_000,
            });
            await session.page.keyboard.type('Discard this unsaved text box');
            await pressModifiedKey(session.page, 'Enter');
            await clickAnnotationTool(session.page, 'Select');
            const throwawayTarget = await readTextBoxScreenPoints(session.page);
            if (!throwawayTarget) {
                throw new Error('The unsaved throwaway text box was not rendered');
            }
            await session.page.mouse.click(
                throwawayTarget.box.left + throwawayTarget.box.width / 2,
                throwawayTarget.box.top + throwawayTarget.box.height / 2,
            );
            await session.page.keyboard.press('Delete');
            await expect.poll(async () => (await readCanonicalAnnotationSnapshot(session!.page)).comments, { timeout: 20_000 }).toEqual([]);
            await clickAnnotationTool(session.page, 'Text');
            await session.page.mouse.click(creationPoint.x, creationPoint.y);
            await session.page.waitForSelector('.editor-pane.is-active .pdf-annotation-editor-text-box [contenteditable="true"]', {
                visible: true,
                timeout: 20_000,
            });

            const typedText = `Created canonical text box ${Date.now()}`;
            expect(
                await session.page.evaluate(
                    () => document.activeElement?.matches('.pdf-annotation-editor-text-box [contenteditable="true"]') ?? false,
                ),
            ).toBe(true);
            await selectAllFocusedAnnotationText(session.page);
            await session.page.keyboard.type(typedText);
            await expect
                .poll(
                    async () =>
                        session!.page.evaluate(
                            () =>
                                document.querySelector<HTMLElement>(
                                    '.editor-pane.is-active .pdf-annotation-editor-text-box [contenteditable="true"]',
                                )?.textContent ?? null,
                        ),
                    { timeout: 20_000 },
                )
                .toBe(typedText);
            await expect
                .poll(
                    async () =>
                        session!.page.evaluate(
                            () =>
                                document
                                    .querySelector<HTMLElement>(
                                        '.editor-pane.is-active .note-item[data-annotation-kind="text-box"] .note-item-text',
                                    )
                                    ?.textContent?.trim() ?? '',
                        ),
                    { timeout: 20_000 },
                )
                .toBe(typedText);
            expect(
                await session.page.evaluate(
                    () => document.activeElement?.matches('.pdf-annotation-editor-text-box [contenteditable="true"]') ?? false,
                ),
            ).toBe(true);
            await pressModifiedKey(session.page, 'Enter');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText) ?? {}, 'text'),
                    { timeout: 20_000 },
                )
                .toBe(typedText);

            const typedSnapshot = await readCanonicalAnnotationSnapshot(session.page);
            const typedComment = findTextBoxComment(typedSnapshot, typedText);
            expect(typedComment).not.toBeNull();
            if (!typedComment) {
                throw new Error('The created text box was not published to the canonical store');
            }
            const annotationId = stringField(typedComment, 'appAnnotationId');
            const originalRect = normalizedRect(typedComment.markerRect);
            const originalColor = stringField(typedComment, 'color');
            expect(annotationId).not.toBeNull();
            expect(originalRect).not.toBeNull();
            expect(originalColor).not.toBeNull();
            if (!annotationId || !originalRect || !originalColor) {
                throw new Error('The created text box did not expose its canonical identity, geometry, or color');
            }

            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId) ?? {}, 'text'),
                    { timeout: 20_000 },
                )
                .toBe('');
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId) ?? {}, 'text'),
                    { timeout: 20_000 },
                )
                .toBe(typedText);

            await clickAnnotationTool(session.page, 'Select');
            const selectionTarget = await readTextBoxScreenPoints(session.page);
            expect(selectionTarget).not.toBeNull();
            if (!selectionTarget) {
                throw new Error('The restored text box did not expose a selection target');
            }
            await session.page.mouse.click(
                selectionTarget.box.left + selectionTarget.box.width / 2,
                selectionTarget.box.top + selectionTarget.box.height / 2,
            );
            await session.page.waitForFunction(
                (id: string) =>
                    Array.from(
                        document.querySelectorAll<HTMLElement>('.pdf-annotation-editor-text-box[data-annotation-kind="text-box"]'),
                    ).some((entity) => entity.dataset.annotationId === id && entity.classList.contains('is-selected')),
                { timeout: 20_000 },
                annotationId,
            );

            const originalStyle = await readTextBoxComputedStyle(session.page, annotationId);
            expect(originalStyle).not.toBeNull();
            if (!originalStyle) {
                throw new Error('The selected text box did not expose its computed style');
            }
            await increaseSelectedTextBoxFontSize(session.page);
            await expect.poll(() => readTextBoxComputedStyle(session!.page, annotationId), { timeout: 20_000 }).not.toEqual(originalStyle);
            const resizedFontStyle = await readTextBoxComputedStyle(session.page, annotationId);
            expect(resizedFontStyle).not.toBeNull();
            if (!resizedFontStyle) {
                throw new Error('The selected text box font size was not readable');
            }
            expect(resizedFontStyle.fontSize).not.toBe(originalStyle.fontSize);

            await setAnnotationColor(session.page, '#ef4444');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText) ?? {}, 'color'),
                    { timeout: 20_000 },
                )
                .toBe('#ef4444');
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText) ?? {}, 'color'),
                    { timeout: 20_000 },
                )
                .toBe(originalColor);
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText) ?? {}, 'color'),
                    { timeout: 20_000 },
                )
                .toBe('#ef4444');

            const beforeResizeSnapshot = await readCanonicalAnnotationSnapshot(session.page);
            const beforeResizeComment = findTextBoxComment(beforeResizeSnapshot, typedText);
            const beforeResizeRect = normalizedRect(beforeResizeComment?.markerRect);
            const beforeResizeWidth = numberField(asRecord(beforeResizeComment?.markerRect) ?? {}, 'width');
            const beforeResizeScreen = await readTextBoxScreenPoints(session.page, 'se');
            const fontSizeBeforeResize = (await readTextBoxComputedStyle(session.page))?.fontSize ?? null;
            expect(beforeResizeRect).not.toBeNull();
            expect(beforeResizeScreen?.handle).not.toBeNull();
            expect(fontSizeBeforeResize).not.toBeNull();
            if (!beforeResizeRect || beforeResizeWidth === null || !beforeResizeScreen?.handle || fontSizeBeforeResize === null) {
                throw new Error('The selected text box resize handle was not mounted');
            }
            const resizeTarget = {
                x: Math.min(beforeResizeScreen.page.right - 6, beforeResizeScreen.handle.x + 48),
                y: Math.min(beforeResizeScreen.page.bottom - 6, beforeResizeScreen.handle.y + 36),
            };
            expect(Math.hypot(resizeTarget.x - beforeResizeScreen.handle.x, resizeTarget.y - beforeResizeScreen.handle.y)).toBeGreaterThan(
                8,
            );
            await dragPointer(session.page, beforeResizeScreen.handle, resizeTarget);
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect)
                            ?.width ?? 0,
                    { timeout: 20_000 },
                )
                .toBeGreaterThan(beforeResizeRect.width);
            const resizedSnapshot = await readCanonicalAnnotationSnapshot(session.page);
            const resizedComment = findTextBoxComment(resizedSnapshot, typedText);
            const resizedRect = normalizedRect(resizedComment?.markerRect);
            const resizedWidth = numberField(asRecord(resizedComment?.markerRect) ?? {}, 'width');
            expect(resizedRect).not.toBeNull();
            const fontSizeAfterResize = (await readTextBoxComputedStyle(session.page))?.fontSize ?? null;
            if (!resizedRect || resizedWidth === null || fontSizeAfterResize === null) {
                throw new Error('The resized text box was not published to the canonical store');
            }
            expect(fontSizeAfterResize).toBeGreaterThan(fontSizeBeforeResize);
            expect(fontSizeAfterResize).toBeCloseTo((fontSizeBeforeResize * resizedWidth) / beforeResizeWidth, 2);
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(beforeResizeRect);
            expect((await readTextBoxComputedStyle(session.page))?.fontSize).toBe(fontSizeBeforeResize);
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(resizedRect);
            expect((await readTextBoxComputedStyle(session.page))?.fontSize).toBe(fontSizeAfterResize);

            const beforeMoveSnapshot = await readCanonicalAnnotationSnapshot(session.page);
            const beforeMoveRect = normalizedRect(findTextBoxComment(beforeMoveSnapshot, typedText)?.markerRect);
            const beforeMoveScreen = await readTextBoxScreenPoints(session.page);
            expect(beforeMoveRect).not.toBeNull();
            expect(beforeMoveScreen).not.toBeNull();
            if (!beforeMoveRect || !beforeMoveScreen) {
                throw new Error('The resized text box was not mounted for moving');
            }
            const moveStart = {
                x: beforeMoveScreen.box.left + beforeMoveScreen.box.width / 2,
                y: beforeMoveScreen.box.top + beforeMoveScreen.box.height / 2,
            };
            const moveTarget = {
                x: Math.max(beforeMoveScreen.page.left + beforeMoveScreen.box.width / 2 + 6, moveStart.x - 32),
                y: Math.min(beforeMoveScreen.page.bottom - beforeMoveScreen.box.height / 2 - 6, moveStart.y + 24),
            };
            expect(moveStart.x - moveTarget.x).toBeGreaterThan(8);
            await dragPointer(session.page, moveStart, moveTarget);
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect)
                            ?.left ?? 0,
                    { timeout: 20_000 },
                )
                .toBeLessThan(beforeMoveRect.left);
            const movedSnapshot = await readCanonicalAnnotationSnapshot(session.page);
            const movedRect = normalizedRect(findTextBoxComment(movedSnapshot, typedText)?.markerRect);
            expect(movedRect).not.toBeNull();
            if (!movedRect) {
                throw new Error('The moved text box was not published to the canonical store');
            }
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(beforeMoveRect);
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(movedRect);

            // Walk the complete history back to the empty fixture and forward to
            // the saved state. This proves creation and text commit join the same
            // one-gesture-at-a-time history as style and geometry changes.
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(beforeMoveRect);
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(beforeResizeRect);
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId) ?? {}, 'color'),
                    { timeout: 20_000 },
                )
                .toBe(originalColor);
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(async () => readTextBoxComputedStyle(session!.page, annotationId), { timeout: 20_000 })
                .toEqual(originalStyle);
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId) ?? {}, 'text'),
                    { timeout: 20_000 },
                )
                .toBe('');
            await runHistoryAction(session.page, 'undo');
            await expect
                .poll(async () => findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId), { timeout: 20_000 })
                .toBeNull();

            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(async () => findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId), { timeout: 20_000 })
                .not.toBeNull();
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId) ?? {}, 'text'),
                    { timeout: 20_000 },
                )
                .toBe(typedText);
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(async () => readTextBoxComputedStyle(session!.page, annotationId), { timeout: 20_000 })
                .toEqual(resizedFontStyle);
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        stringField(findTextBoxById(await readCanonicalAnnotationSnapshot(session!.page), annotationId) ?? {}, 'color'),
                    { timeout: 20_000 },
                )
                .toBe('#ef4444');
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(resizedRect);
            await runHistoryAction(session.page, 'redo');
            await expect
                .poll(
                    async () =>
                        normalizedRect(findTextBoxComment(await readCanonicalAnnotationSnapshot(session!.page), typedText)?.markerRect),
                    { timeout: 20_000 },
                )
                .toEqual(movedRect);

            const finalSnapshot = await readCanonicalAnnotationSnapshot(session.page);
            const finalFingerprint = canonicalAnnotationFingerprint(finalSnapshot);
            const finalStyle = await readTextBoxComputedStyle(session.page, annotationId);
            expect(finalStyle).toEqual({
                color: 'rgb(239, 68, 68)',
                fontSize: fontSizeAfterResize,
            });
            await expect
                .poll(() => readTextBoxPaintedStyle(session!.page, annotationId, finalStyle?.color ?? ''), { timeout: 20_000 })
                .toEqual(finalStyle);
            await saveViaWindowHandle(session.page, 60_000);
            await expect
                .poll(() => readAnnotationDirtyState(session!.page), { timeout: 20_000 })
                .toMatchObject({
                    annotationDirty: false,
                    fileDirty: false,
                    annotationDirtyEntityCount: 0,
                    hasPendingUnsavedChanges: false,
                });
            expect((await readPdfAnnotationSummary(pdfPath)).bySubtype.FreeText).toBe(1);

            const savedSession = session;
            session = null;
            await savedSession.stop();
            session = await startElectronE2ESession(`e2e-native-save-reopen-created-fresh-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session, pdfPath);
            await waitForTextBoxDisplay(session.page);
            await expect
                .poll(async () => canonicalAnnotationFingerprint(await readCanonicalAnnotationSnapshot(session!.page)), { timeout: 20_000 })
                .toBe(finalFingerprint);
            await expect
                .poll(() => readTextBoxPaintedStyle(session!.page, annotationId, finalStyle?.color ?? ''), { timeout: 20_000 })
                .toEqual(finalStyle);
        },
        NATIVE_SAVE_REOPEN_TIMEOUT_MS,
    );

    it(
        'repairs a metadata-rich PDF with a dirty annotation and reopens the repaired result',
        async () => {
            const pdfPath = await createOutlinePageLabelFixturePdf(`native-repair-annotation-${Date.now()}.pdf`);
            session = await startElectronE2ESession(`e2e-native-repair-annotation-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session, pdfPath);
            const annotationId = await createCanonicalTextBoxWithPointer(session.page, 'Repair annotation survives', {
                x: 0.3,
                y: 0.35,
            });
            await session.page.waitForFunction(
                (id: string) =>
                    Array.from(
                        document.querySelectorAll<HTMLElement>(
                            '.editor-pane.is-active .pdf-annotation-editor-text-box[data-annotation-kind="text-box"]',
                        ),
                    ).some(
                        (entity) =>
                            entity.dataset.annotationId === id &&
                            entity.innerText === 'Repair annotation survives' &&
                            !entity.classList.contains('is-editing') &&
                            entity.getClientRects().length > 0,
                    ),
                { timeout: 20_000 },
                annotationId,
            );
            expect((await readAnnotationDirtyState(session.page))?.annotationDirty).toBe(true);

            await expect(callWorkspaceCommand<boolean>(session.page, 'handleRepairSave')).resolves.toEqual({
                called: true,
                value: true,
            });
            expect((await readAnnotationDirtyState(session.page))?.annotationDirty).toBe(false);
            expect(await readPdfTextAnnotationRecords(pdfPath)).toEqual(
                expect.arrayContaining([expect.objectContaining({ contents: 'Repair annotation survives' })]),
            );
            const repairedMetadata = await readPdfMetadataWithQpdf(pdfPath);
            expect(flattenQpdfOutlines(repairedMetadata.outlines).map((outline) => outline.title)).toEqual(['Parent', 'Child', 'Appendix']);
            expect(repairedMetadata.pagelabels.map((label) => label.label?.['/P'])).toEqual(
                expect.arrayContaining(['u:front-', 'u:chapter-']),
            );

            await session.stop();
            session = await startElectronE2ESession(`e2e-native-repair-annotation-fresh-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session, pdfPath);
            expect(await readPdfTextAnnotationRecords(pdfPath)).toEqual(
                expect.arrayContaining([expect.objectContaining({ contents: 'Repair annotation survives' })]),
            );
            const reopenedMetadata = await readPdfMetadataWithQpdf(pdfPath);
            expect(flattenQpdfOutlines(reopenedMetadata.outlines).map((outline) => outline.title)).toEqual(['Parent', 'Child', 'Appendix']);
            expect(reopenedMetadata.pagelabels.map((label) => label.label?.['/P'])).toEqual(
                expect.arrayContaining(['u:front-', 'u:chapter-']),
            );
        },
        NATIVE_SAVE_REOPEN_TIMEOUT_MS,
    );
});
