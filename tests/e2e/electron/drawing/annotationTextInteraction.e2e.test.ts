import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { Page } from 'puppeteer-core';
import { PDFDocument, StandardFonts } from 'pdf-lib';
import { createCanvas, loadImage } from '@napi-rs/canvas';
import { describe, expect, it, onTestFinished } from 'vitest';
import { createBlankFixturePdf, createMultiPageTextFixturePdf, readPdfAnnotationSummary } from '@tests/e2e/electron/helpers/fixtures';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {
    clickAnnotationTool,
    clickVisibleAnnotationControl,
    setAnnotationKeepActiveWithPointer,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    openPdfInApp,
    openDocumentSidebarTab,
    openAnnotationsTab,
    waitForPdfLoaded,
    waitForViewerInteractive,
    saveViaWindowHandle,
    setupScrollToPage,
} from '@tests/e2e/electron/helpers/viewerCore';
import { callWorkspaceCommand, readWorkspaceStateValues } from '@tests/e2e/electron/helpers/workspaceExpose';

const BOX = '.editor-pane.is-active .pdf-annotation-editor-text-box[data-annotation-kind="text-box"]';

const MARKUP = '.editor-pane.is-active .workspace-host[data-workspace-active="true"] g[data-annotation-kind="text-markup"]';

interface ISelectionRect {
    left: number;
    top: number;
    width: number;
    height: number;
}

// The page picture is painted before its text layer is attached, so a painted
// page alone does not mean that its text can be measured or selected.
async function waitForSelectableText(page: Page) {
    await waitForViewerInteractive(page);
    await page.waitForSelector(
        '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .text-layer[data-pdf-text-layer-ready="true"] span',
    );
}

async function markupSelectionPoints(page: Page) {
    await waitForSelectableText(page);
    await page.evaluate(async () => {
        await document.fonts.ready;
        await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
    });
    return page.evaluate(() => {
        const spans = [
            ...document.querySelectorAll<HTMLElement>(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .text-layer span',
            ),
        ].filter((candidate) => {
            const rect = candidate.getBoundingClientRect();
            return (
                candidate.firstChild instanceof Text &&
                (candidate.textContent?.length ?? 0) > 10 &&
                rect.top > 150 &&
                rect.bottom < innerHeight - 200 &&
                rect.right < innerWidth
            );
        });
        const first = spans[0]?.firstChild;
        const last = spans[1]?.firstChild;
        if (!(first instanceof Text) || !(last instanceof Text)) {
            throw new Error('Two visible text lines are required');
        }
        if (spans[0]?.closest('.page_container') !== spans[1]?.closest('.page_container')) {
            throw new Error('Markup selection needs two visible lines on the same page');
        }
        const range = document.createRange();
        // A partial heading followed by a differently sized line matches the
        // reported recording and catches geometry built from unselected text.
        const offset = Math.floor(first.length * 0.35);
        range.setStart(first, offset);
        range.setEnd(first, offset + 1);
        const start = range.getBoundingClientRect();
        range.setStart(last, last.length - 1);
        range.setEnd(last, last.length);
        const end = range.getBoundingClientRect();
        range.setStart(first, 0);
        range.setEnd(first, 1);
        const expandedStart = range.getBoundingClientRect();
        return {
            expandedStart: {
                x: expandedStart.left + 0.5,
                y: expandedStart.top + expandedStart.height / 2,
            },
            start: {
                x: start.left + 0.5,
                y: start.top + start.height / 2,
            },
            end: {
                x: end.right - 0.5,
                y: end.top + end.height / 2,
            },
        };
    });
}

async function dragMarkupSelection(
    page: Page,
    points: Pick<Awaited<ReturnType<typeof markupSelectionPoints>>, 'start' | 'end'>,
    captureBeforeRelease: boolean,
) {
    await page.mouse.move(points.start.x, points.start.y);
    const hit = await page.evaluate((point) => {
        const target = document.elementFromPoint(point.x, point.y);
        const container = target?.closest('.page_container');
        return {
            textLayer: Boolean(target?.closest('.text-layer')),
            pageNumber: container?.getAttribute('data-page'),
            top: container?.getBoundingClientRect().top,
        };
    }, points.start);
    expect(hit.textLayer, 'Markup drag must start on the rendered text layer').toBe(true);
    await page.mouse.down();
    const topAfterPress = await page.$eval(
        `.page_container[data-page="${hit.pageNumber}"]`,
        (element) => element.getBoundingClientRect().top,
    );
    expect(topAfterPress, 'Starting text selection must not move the page under the pointer').toBeCloseTo(hit.top!, 0);
    await page.mouse.move(points.end.x, points.end.y, { steps: 16 });
    if (!captureBeforeRelease) {
        await page.mouse.up();
    }
    const selected = await page.evaluate(() => {
        const selection = document.getSelection();
        if (!selection?.rangeCount) {
            throw new Error(
                `Mouse drag did not select text: ${document.querySelector('.editor-pane.is-active .workspace-host[data-workspace-active="true"] .pdfViewer')?.className}`,
            );
        }
        const range = selection.getRangeAt(0);
        const rects = [
            ...document.querySelectorAll<HTMLElement>(
                '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .text-layer span',
            ),
        ].flatMap((span) => {
            const node = span.firstChild;
            if (!(node instanceof Text) || !range.intersectsNode(node)) {
                return [];
            }
            const start = range.startContainer === node ? range.startOffset : 0;
            const end = range.endContainer === node ? range.endOffset : node.length;
            if (end <= start) {
                return [];
            }
            const part = document.createRange();
            part.setStart(node, start);
            part.setEnd(node, end);
            const pageRect = span.closest('.page_container')!.getBoundingClientRect();
            return [...part.getClientRects()]
                .filter((rect) => rect.width > 0 && rect.height > 0)
                .map((rect) => ({
                    left: (rect.left - pageRect.left) / pageRect.width,
                    top: (rect.top - pageRect.top) / pageRect.height,
                    width: rect.width / pageRect.width,
                    height: rect.height / pageRect.height,
                }));
        });
        return {
            text: selection.toString(),
            rects,
        };
    });
    if (captureBeforeRelease) {
        await page.mouse.up();
    }
    return selected;
}

async function expectMarkupGeometry(page: Page, expected: ISelectionRect[], compareUnion = false) {
    const actual = await page.$$eval(`${MARKUP} [data-annotation-hit-target]`, (elements) =>
        elements.map((element) => ({
            left: Number(element.getAttribute('x')),
            top: Number(element.getAttribute('y')),
            width: Number(element.getAttribute('width')),
            height: Number(element.getAttribute('height')),
        })),
    );
    if (compareUnion) {
        // Compare covered area, allowing the saved union to partition overlapping
        // line boxes without requiring the original rectangle representation.
        const rectangles = [...actual, ...expected];
        const xs = [...new Set(rectangles.flatMap((rect) => [rect.left, rect.left + rect.width]))].sort((a, b) => a - b);
        const ys = [...new Set(rectangles.flatMap((rect) => [rect.top, rect.top + rect.height]))].sort((a, b) => a - b);
        const contains = (rects: ISelectionRect[], x: number, y: number) =>
            rects.some((rect) => x > rect.left && x < rect.left + rect.width && y > rect.top && y < rect.top + rect.height);
        let changedArea = 0;
        let coveredArea = 0;
        for (let column = 1; column < xs.length; column += 1) {
            for (let row = 1; row < ys.length; row += 1) {
                const x = (xs[column - 1]! + xs[column]!) / 2;
                const y = (ys[row - 1]! + ys[row]!) / 2;
                const area = (xs[column]! - xs[column - 1]!) * (ys[row]! - ys[row - 1]!);
                const expectedContains = contains(expected, x, y);
                if (expectedContains) {
                    coveredArea += area;
                }
                if (contains(actual, x, y) !== expectedContains) {
                    changedArea += area;
                }
            }
        }
        expect(changedArea, 'Merged geometry must cover exactly the selected text area').toBeLessThan(0.00001);
        const paintedArea = actual.reduce((area, rect) => area + rect.width * rect.height, 0);
        expect(paintedArea - coveredArea, 'Saved highlight rectangles must not paint the same area twice').toBeLessThan(0.00001);
        return;
    }
    const byPosition = (left: ISelectionRect, right: ISelectionRect) => left.top - right.top || left.left - right.left;
    actual.sort(byPosition);
    const expectedByPosition = [...expected].sort(byPosition);
    expect(actual).toHaveLength(expected.length);
    for (const [index, rect] of actual.entries()) {
        for (const key of ['left', 'top', 'width', 'height'] as const) {
            expect(rect[key], `quad ${index} ${key}`).toBeCloseTo(expectedByPosition[index]![key], 4);
        }
    }
}

async function highlightPaintColor(page: Page) {
    await page.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    const bounds = await page.$$eval(`${MARKUP} [data-annotation-hit-target]`, (elements) => {
        const visible = elements
            .map((element) => element.getBoundingClientRect())
            .map((rect) => ({
                left: Math.max(0, Math.ceil(rect.left + 2)),
                top: Math.max(92, Math.ceil(rect.top + 2)),
                right: Math.min(innerWidth, Math.floor(rect.right - 2)),
                bottom: Math.min(innerHeight - 30, Math.floor(rect.bottom - 2)),
            }))
            .find((rect) => rect.right > rect.left && rect.bottom > rect.top);
        if (!visible) {
            throw new Error('Highlight must have a visible hit area');
        }
        return {
            left: visible.left,
            top: visible.top,
            width: visible.right - visible.left,
            height: visible.bottom - visible.top,
        };
    });
    const image = await loadImage(Buffer.from(await page.screenshot()));
    const canvas = createCanvas(image.width, image.height);
    const context = canvas.getContext('2d');
    context.drawImage(image, 0, 0);
    const pixels = context.getImageData(bounds.left, bounds.top, bounds.width, bounds.height).data;
    const colors = new Map<string, number>();
    for (let index = 0; index < pixels.length; index += 4) {
        const r = pixels[index]!;
        const g = pixels[index + 1]!;
        const b = pixels[index + 2]!;
        if (r > 175 && g > 95 && r - b > 45 && g - b > 20) {
            const key = `${r},${g},${b}`;
            colors.set(key, (colors.get(key) ?? 0) + 1);
        }
    }
    const color = [...colors].sort((a, b) => b[1] - a[1])[0]?.[0];
    expect(color, 'A visible yellow highlight is required for the overlap comparison').toBeTruthy();
    return color;
}

async function frame(page: Page, selector = BOX) {
    return page.$eval(selector, (element) => {
        const rect = element.getBoundingClientRect();
        const style = getComputedStyle(element);
        return {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            fontSize: Number.parseFloat(style.fontSize),
            border: style.borderTopStyle,
            focused: element.contains(document.activeElement),
            text: element.textContent?.trim(),
        };
    });
}

async function modifiedKey(page: Page, key: 'Enter' | 'KeyZ' | 'KeyS') {
    const modifier = process.platform === 'darwin' ? 'Meta' : 'Control';
    await page.keyboard.down(modifier);
    await page.keyboard.press(key);
    await page.keyboard.up(modifier);
}

async function placementPoint(page: Page) {
    return page.$eval('.editor-pane.is-active .workspace-host[data-workspace-active="true"] .page_container[data-page="1"]', (element) => {
        const rect = element.getBoundingClientRect();
        const left = Math.max(rect.left, 340);
        const top = Math.max(rect.top, 150);
        const right = Math.min(rect.right, innerWidth - 30);
        const bottom = Math.min(rect.bottom, innerHeight - 50);
        const point = {
            x: left + (right - left) * 0.2,
            y: top + (bottom - top) * 0.35,
        };
        if (!element.contains(document.elementFromPoint(point.x, point.y))) {
            throw new Error('Text placement point is obstructed');
        }
        return point;
    });
}

async function startText(page: Page) {
    await clickAnnotationTool(page, 'Text');
    const point = await placementPoint(page);
    await page.mouse.click(point.x, point.y);
    await page.waitForSelector(`${BOX} [contenteditable="true"]`, { visible: true });
    expect((await frame(page)).focused).toBe(true);
}

async function waitForTextControlsLayout(page: Page) {
    // A late font swap changes the measured text width and moves its handles.
    // Aim only after the same font used by the rendered text is ready.
    await page.evaluate(async () => {
        await document.fonts.load('22px "EVB Annotation Sans"');
        await document.fonts.ready;
        await new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve())));
    });
}

describe('Electron E2E - text interaction contract', () => {
    const sessions = createElectronE2ESessionFixture({
        restartBeforeEach: true,
        sessionName: () => `e2e-text-interaction-${Date.now()}`,
    });

    async function openFixture(keepActive = false, zoom = 2.62, source?: string) {
        const session = sessions.getSession();
        await session.page.setViewport({
            width: 1920,
            height: 1080,
            deviceScaleFactor: 1,
        });
        const generated = await createBlankFixturePdf(`text-interaction-${Date.now()}.pdf`);
        const directory = mkdtempSync(join(tmpdir(), 'evb-text-interaction-'));
        const path = join(directory, 'document.pdf');
        copyFileSync(source ?? process.env.EVB_TEXT_INTERACTION_FIXTURE ?? generated, path);
        onTestFinished(async () => {
            try {
                await sessions.getSession().page.evaluate(async () => {
                    interface IViewerVNode {
                        component?: {
                            subTree?: IViewerVNode;
                            exposed?: { commitPdfEditorsForSave?: () => Promise<void> } | null;
                        };
                        children?: IViewerVNode[] | string;
                        ssContent?: IViewerVNode;
                        ssFallback?: IViewerVNode;
                    }
                    let complete: (() => Promise<void>) | undefined;
                    const seen = new Set<IViewerVNode>();
                    const visit = (vnode: IViewerVNode | undefined) => {
                        if (!vnode || seen.has(vnode) || complete) {
                            return;
                        }
                        seen.add(vnode);
                        const owner = vnode.component;
                        if (owner) {
                            complete = owner.exposed?.commitPdfEditorsForSave;
                            visit(owner.subTree);
                        }
                        if (Array.isArray(vnode.children)) {
                            vnode.children.forEach(visit);
                        }
                        visit(vnode.ssContent);
                        visit(vnode.ssFallback);
                    };
                    visit(document.querySelector<HTMLElement & { _vnode?: IViewerVNode }>('#__nuxt')?._vnode);
                    if (!complete) {
                        throw new Error('The loaded viewer must settle its editors before fixture cleanup');
                    }
                    await complete();
                });
            } finally {
                rmSync(generated, { force: true });
                rmSync(directory, {
                    recursive: true,
                    force: true,
                });
            }
        });
        await openPdfInApp(session.page, path);
        await waitForPdfLoaded(session.page);
        await waitForViewerInteractive(session.page);
        await openAnnotationsTab(session.page);
        await setAnnotationKeepActiveWithPointer(session.page, keepActive);
        await callWorkspaceCommand(session.page, 'restoreViewState', [
            {
                currentPage: null,
                zoom: null,
                zoomMode: null,
                continuousScroll: null,
                viewMode: null,
                viewRotation: 0,
            },
        ]);
        await callWorkspaceCommand(session.page, 'setCustomZoomFromDisplay', [zoom]);
        await session.page.waitForFunction(
            (percent) => document.querySelector('.zoom-controls-display-value')?.textContent?.trim() === percent,
            {},
            `${Math.round(zoom * 100)}%`,
        );
        if (source && process.env.EVB_MARKUP_FIXTURE_PAGE) {
            const pageNumber = Number(process.env.EVB_MARKUP_FIXTURE_PAGE);
            await setupScrollToPage(session.page, pageNumber);
            await session.page.waitForSelector(
                `.editor-pane.is-active .workspace-host[data-workspace-active="true"] .page_container[data-page="${pageNumber}"] .text-layer span`,
            );
        }
        await waitForViewerInteractive(session.page);
        return {
            session,
            page: session.page,
            path,
        };
    }

    it('merges overlapping highlights through undo, save, and reopen', async () => {
        const textFixture = await createMultiPageTextFixturePdf(`markup-overlap-${Date.now()}.pdf`, 1);
        onTestFinished(() => rmSync(textFixture, { force: true }));
        const zoom = process.env.EVB_TEXT_INTERACTION_FIXTURE ? 3.8 : 2.92;
        const { page, path } = await openFixture(false, zoom, process.env.EVB_TEXT_INTERACTION_FIXTURE ?? textFixture);
        const initialAnnotations = await readPdfAnnotationSummary(path);
        await clickAnnotationTool(page, 'Highlight');
        const points = await markupSelectionPoints(page);
        const initialSelection = await dragMarkupSelection(page, points, true);
        await page.waitForSelector(MARKUP);
        await expectMarkupGeometry(page, initialSelection.rects, true);
        const before = await highlightPaintColor(page);
        // Merge into an already saved annotation to exercise its stable PDF
        // identity and the native geometry rewrite, not only draft creation.
        await saveViaWindowHandle(page, 30_000);
        if (process.env.EVB_MARKUP_EVIDENCE_DIR) {
            copyFileSync(path, join(process.env.EVB_MARKUP_EVIDENCE_DIR, 'first-saved.pdf'));
        }

        await clickAnnotationTool(page, 'Highlight');
        const expandedPoints = await markupSelectionPoints(page);
        const expandedSelection = await dragMarkupSelection(
            page,
            {
                ...expandedPoints,
                start: expandedPoints.expandedStart,
            },
            true,
        );
        await page.waitForFunction(
            (selector) => document.querySelectorAll(selector).length === 1 && getSelection()?.rangeCount === 0,
            {},
            MARKUP,
        );
        await expectMarkupGeometry(page, expandedSelection.rects, true);
        expect(await highlightPaintColor(page), 'Re-highlighting text must not make it darker').toBe(before);
        if (process.env.EVB_MARKUP_EVIDENCE_DIR) {
            await page.screenshot({ path: join(process.env.EVB_MARKUP_EVIDENCE_DIR, 'overlap-selected.png') });
        }
        const cards =
            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .note-item[data-annotation-kind="text-markup"] .note-item-text';
        await expect
            .poll(() => page.$eval(cards, (row) => row.textContent?.replace(/\s+/gu, '')))
            .toBe(expandedSelection.text.replace(/\s+/gu, ''));
        const texts = await page.$$eval(cards, (rows) => rows.map((row) => row.textContent?.trim()));
        expect(texts).toHaveLength(1);
        expect(texts.every((text) => text && !text.toLowerCase().includes('no text'))).toBe(true);
        await page.mouse.click(points.start.x, points.start.y - 120);
        expect(await page.$$eval(cards, (rows) => rows.map((row) => row.textContent?.trim()))).toEqual(texts);
        expect(await highlightPaintColor(page), 'Blurring the selection must keep the highlight visible').toBe(before);
        if (process.env.EVB_MARKUP_EVIDENCE_DIR) {
            await page.screenshot({ path: join(process.env.EVB_MARKUP_EVIDENCE_DIR, 'overlap.png') });
        }
        await clickVisibleAnnotationControl(page, '.toolbar-action--undo button:not(:disabled)');
        await page.waitForFunction((selector) => document.querySelectorAll(selector).length === 1, {}, MARKUP);
        await expectMarkupGeometry(page, initialSelection.rects, true);
        await expect
            .poll(() => page.$eval(cards, (row) => row.textContent?.replace(/\s+/gu, '')))
            .toBe(initialSelection.text.replace(/\s+/gu, ''));
        expect(await highlightPaintColor(page)).toBe(before);
        await clickVisibleAnnotationControl(page, '.toolbar-action--redo button:not(:disabled)');
        await page.waitForFunction((selector) => document.querySelectorAll(selector).length === 1, {}, MARKUP);
        await expectMarkupGeometry(page, expandedSelection.rects, true);
        expect(await highlightPaintColor(page)).toBe(before);
        await saveViaWindowHandle(page, 30_000);
        if (process.env.EVB_MARKUP_EVIDENCE_DIR) {
            copyFileSync(path, join(process.env.EVB_MARKUP_EVIDENCE_DIR, 'merged-saved.pdf'));
        }

        expect(await readPdfAnnotationSummary(path)).toEqual({
            total: initialAnnotations.total + 1,
            bySubtype: {
                ...initialAnnotations.bySubtype,
                Highlight: (initialAnnotations.bySubtype.Highlight ?? 0) + 1,
            },
        });
        const restarted = await sessions.restart({ hard: true });
        const reopened = restarted.page;
        await reopened.setViewport({
            width: 1920,
            height: 1080,
            deviceScaleFactor: 1,
        });
        await openPdfInApp(reopened, path);
        await waitForPdfLoaded(reopened);
        await waitForViewerInteractive(reopened);
        await openAnnotationsTab(reopened);
        await callWorkspaceCommand(reopened, 'setCustomZoomFromDisplay', [zoom]);
        await reopened.waitForFunction(
            (percent) => document.querySelector('.zoom-controls-display-value')?.textContent?.trim() === percent,
            {},
            `${Math.round(zoom * 100)}%`,
        );
        await waitForViewerInteractive(reopened);
        await reopened.evaluate(async () => {
            await document.fonts.ready;
        });
        if (process.env.EVB_MARKUP_FIXTURE_PAGE) {
            await setupScrollToPage(reopened, Number(process.env.EVB_MARKUP_FIXTURE_PAGE));
        }
        await waitForViewerInteractive(reopened);
        await reopened.waitForSelector(MARKUP);
        expect(await reopened.$$(MARKUP)).toHaveLength(1);
        await expectMarkupGeometry(reopened, expandedSelection.rects, true);
        if (process.env.EVB_MARKUP_EVIDENCE_DIR) {
            await reopened.screenshot({ path: join(process.env.EVB_MARKUP_EVIDENCE_DIR, 'overlap-reopened.png') });
        }
        await expect.poll(() => highlightPaintColor(reopened)).toBe(before);
        await expect.poll(() => reopened.$$eval(cards, (rows) => rows.map((row) => row.textContent?.trim()))).toEqual(texts);
    });

    it('keeps a drag that starts beside a line on that line after an earlier selection', async () => {
        // An issue card: a label followed by more lines, as in the owner's report.
        const cardFixture = join(mkdtempSync(join(tmpdir(), 'evb-margin-drag-')), 'card.pdf');
        onTestFinished(() => rmSync(cardFixture, { force: true }));
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const sheet = pdf.addPage([612, 792]);
        for (const [index, line] of [
            'Card heading for the margin drag',
            'issue model 2',
            'Project 106k issues',
            'Open in Web Issue Tracker',
            'Reporter Example Person',
        ].entries()) {
            sheet.drawText(line, {
                x: 72,
                y: 700 - index * 40,
                size: 16,
                font,
            });
        }
        writeFileSync(cardFixture, await pdf.save());
        const { page } = await openFixture(true, 2.58, cardFixture);
        await waitForSelectableText(page);
        const lines = await page.evaluate(() =>
            Object.fromEntries(
                ['Card heading', 'issue model 2'].map((text) => {
                    const span = [
                        ...document.querySelectorAll<HTMLElement>(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .text-layer span',
                        ),
                    ].find((candidate) => candidate.textContent?.includes(text));
                    const rect = span?.getBoundingClientRect();
                    if (!rect) {
                        throw new Error(`No text layer span for ${text}`);
                    }
                    return [
                        text,
                        {
                            left: rect.left,
                            right: rect.right,
                            top: rect.top,
                            bottom: rect.bottom,
                        },
                    ];
                }),
            ),
        );
        const drag = async (
            from: {
                x: number;
                y: number;
            },
            to: {
                x: number;
                y: number;
            },
        ) => {
            await page.mouse.move(from.x, from.y);
            await page.mouse.down();
            await page.mouse.move(to.x, to.y, { steps: 16 });
            await page.mouse.up();
            return page.evaluate(() => window.getSelection()?.toString() ?? '');
        };
        const heading = lines['Card heading']!;
        const label = lines['issue model 2']!;
        // An earlier drag leaves the page's selection machinery primed.
        expect(
            await drag(
                {
                    x: heading.left + 2,
                    y: (heading.top + heading.bottom) / 2,
                },
                {
                    x: heading.right - 2,
                    y: (heading.top + heading.bottom) / 2,
                },
            ),
        ).toContain('Card heading');
        // Press in the margin just left of the label and drag onto it.
        const selected = await drag(
            {
                x: label.left - 4,
                y: (label.top + label.bottom) / 2,
            },
            {
                x: label.right - 2,
                y: (label.top + label.bottom) / 2,
            },
        );
        expect(selected.trim().length).toBeGreaterThan(0);
        expect('issue model 2').toContain(selected.trim());
    });

    it('annotates text inside a search result without dropping the decorated text nodes', async () => {
        const textFixture = await createMultiPageTextFixturePdf(`markup-search-${Date.now()}.pdf`, 1);
        onTestFinished(() => rmSync(textFixture, { force: true }));
        const { page } = await openFixture(true, 2, textFixture);
        await openDocumentSidebarTab(page, 'Search');
        await page.type('.editor-pane.is-active .workspace-host[data-workspace-active="true"] .document-search-bar input', 'sample');
        await clickVisibleAnnotationControl(
            page,
            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .search-run-button',
        );
        const matchSelector = '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .text-layer .pdf-search-highlight';
        await page.waitForSelector(matchSelector, { visible: true });
        await openAnnotationsTab(page);
        await clickAnnotationTool(page, 'Highlight');
        await page.waitForSelector(matchSelector, { visible: true });
        await waitForViewerInteractive(page);
        const points = await page.$eval(matchSelector, (element) => {
            const node = element.firstChild;
            if (!(node instanceof Text)) {
                throw new Error('Search result has no text node');
            }
            const range = document.createRange();
            range.setStart(node, 0);
            range.setEnd(node, node.length);
            const rect = range.getBoundingClientRect();
            return {
                start: {
                    x: rect.left + 0.5,
                    y: rect.top + rect.height / 2,
                },
                end: {
                    x: rect.right - 0.5,
                    y: rect.top + rect.height / 2,
                },
            };
        });
        const expected = await dragMarkupSelection(page, points, true);
        expect(expected.text).toBe('sample');
        await page.waitForSelector(MARKUP, { timeout: 3_000 });
        expect(await page.evaluate(() => document.getSelection()?.rangeCount)).toBe(0);
        await expectMarkupGeometry(page, expected.rects);
        await openAnnotationsTab(page);
        await expect
            .poll(() =>
                page.$eval(
                    '.editor-pane.is-active .workspace-host[data-workspace-active="true"] .note-item[data-annotation-kind="text-markup"] .note-item-text',
                    (element) => element.textContent?.trim(),
                ),
            )
            .toBe('sample');
    });

    it('commits a mouse drag when capture is lost immediately before pointerup', async () => {
        const { page } = await openFixture(false, 2.92);
        await startText(page);
        await page.keyboard.type('Released mouse');
        await waitForTextControlsLayout(page);
        const before = await frame(page);
        const grip = '.editor-pane.is-active [data-pdf-annotation-move-handle]';
        const start = await page.$eval(grip, (element) => {
            const rect = element.getBoundingClientRect();
            const x = rect.x + rect.width / 2;
            const y = rect.y + rect.height / 2;
            if (!element.contains(document.elementFromPoint(x, y))) {
                throw new Error('Text move grip is obstructed');
            }
            return {
                x,
                y,
            };
        });
        const end = {
            x: start.x - 180,
            y: start.y + 30,
        };
        await page.mouse.move(start.x, start.y);
        await page.mouse.down();
        await page.mouse.move(end.x, end.y, { steps: 8 });
        const preview = await frame(page);
        expect(preview.x - before.x).toBeCloseTo(-180, 0);
        expect(preview.width).toBeCloseTo(before.width, 0);
        expect(preview.height).toBeCloseTo(before.height, 0);
        const cdp = await page.createCDPSession();
        // macOS can report released buttons on the final move before pointerup.
        // Chromium then drops capture before delivering that move and release.
        await cdp.send('Input.dispatchMouseEvent', {
            type: 'mouseMoved',
            x: end.x,
            y: end.y,
            button: 'none',
            buttons: 0,
        });
        await page.mouse.up();
        await cdp.detach();
        const released = await frame(page);
        expect(released.x).toBeCloseTo(preview.x, 0);
        expect(released.y).toBeCloseTo(preview.y, 0);
        await modifiedKey(page, 'KeyZ');
        await expect.poll(async () => (await frame(page)).x).toBeCloseTo(before.x, 0);
        const undone = await frame(page);
        expect(undone.x).toBeCloseTo(before.x, 0);
        expect(undone.text).toBe('Released mouse');
    });

    it('saves after every new text box was discarded and can still undo the deletion', async () => {
        const { page, path } = await openFixture();
        const original = readFileSync(path);
        const summary = await readPdfAnnotationSummary(path);
        for (const text of ['First discarded text', 'Second discarded text']) {
            await startText(page);
            await page.keyboard.type(text);
            await modifiedKey(page, 'Enter');
            await page.waitForFunction(
                (selector) => {
                    const box = document.querySelector(selector);
                    return (
                        box &&
                        !box.querySelector('[contenteditable="true"]') &&
                        document.activeElement === box.closest('[data-pdf-annotation-editor-surface]')
                    );
                },
                {},
                BOX,
            );
            await page.keyboard.press('Backspace');
            await page.waitForFunction((selector) => !document.querySelector(selector), {}, BOX);
        }
        await saveViaWindowHandle(page, 30_000);
        expect(readFileSync(path)).toEqual(original);
        const state = await readWorkspaceStateValues<{ dirtyState: { hasPendingUnsavedChanges: boolean } }>(page, ['dirtyState']);
        expect(state.dirtyState.hasPendingUnsavedChanges).toBe(false);
        await modifiedKey(page, 'KeyZ');
        await page.waitForSelector(BOX, { visible: true });
        expect((await frame(page)).text).toBe('Second discarded text');
        await saveViaWindowHandle(page, 30_000);
        expect((await readPdfAnnotationSummary(path)).bySubtype.FreeText ?? 0).toBe((summary.bySubtype.FreeText ?? 0) + 1);
    });
});
