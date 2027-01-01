import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFNumber, PDFString, StandardFonts } from 'pdf-lib';
import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import { pdfViewerDomSelectors } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import { chooseViewerFile } from './browserViewer';
import {
    addNote,
    clickCenter,
    collectConsoleProblems,
    lifecycle,
    noteTexts,
    openPdfFromChooser,
    readDownloadBytes,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';

interface IAxNode {
    readonly nodeId: string;
    readonly ignored?: boolean;
    readonly role?: { readonly value?: string };
    readonly name?: { readonly value?: string };
    readonly childIds?: readonly string[];
}

interface IPaneIdRefAudit {
    readonly duplicateIds: string[];
    readonly crossPaneRefs: string[];
    readonly danglingRefs: string[];
    readonly paneCounts: Array<{
        readonly markedContentCount: number;
        readonly structTreeCount: number;
        readonly linkAnchorCount: number;
        readonly resolvedOwnPaneRefs: number;
        readonly logicalLinkIds: string[];
        readonly domLinkIds: string[];
    }>;
    readonly structTreeFocusableCount: number;
}

async function buildTwoPageTaggedPdf(label: string): Promise<Buffer> {
    const pdf = await PDFDocument.create();
    const font = await pdf.embedFont(StandardFonts.Helvetica);
    const page1 = pdf.addPage([420, 320]);
    const page2 = pdf.addPage([420, 320]);
    const ctx = pdf.context;

    const p1Stream = ctx.flateStream(
        `/H1 <</MCID 0>> BDC BT /F1 14 Tf 40 270 Td (${label} Heading) Tj ET EMC\n` +
            `/P <</MCID 1>> BDC BT /F1 12 Tf 40 230 Td (${label} Body Copy) Tj ET EMC\n` +
            `/Link <</MCID 2>> BDC BT /F1 12 Tf 40 190 Td (Jump to ${label} Page Two) Tj ET EMC\n` +
            `/Figure <</MCID 3>> BDC BT /F1 12 Tf 40 140 Td (${label} Diagram Caption) Tj ET EMC\n`,
    );
    page1.node.set(PDFName.of('Contents'), ctx.register(p1Stream));
    page1.node.set(PDFName.of('Resources'), ctx.obj({ Font: ctx.obj({ F1: font.ref }) }));

    const p2Stream = ctx.flateStream(`/P <</MCID 0>> BDC BT /F1 14 Tf 40 260 Td (${label} Second Page) Tj ET EMC\n`);
    page2.node.set(PDFName.of('Contents'), ctx.register(p2Stream));
    page2.node.set(PDFName.of('Resources'), ctx.obj({ Font: ctx.obj({ F1: font.ref }) }));

    // Internal destination link on page 1 pointing to page 2 + widget (unmounted when renderForms:false) + Form XObject OBJR.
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

    return Buffer.from(await pdf.save({ useObjectStreams: false }));
}

async function auditSplitPanesDom(page: Page): Promise<IPaneIdRefAudit> {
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
                .filter(([, elements]) => elements.length > 1 && elements.some((el) => Boolean(el.closest(pageContainerSelector))))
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
                    const candidates = [root, ...Array.from(root.querySelectorAll<HTMLElement>('[aria-owns], [aria-describedby]'))];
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
                const anchors = Array.from(pane.querySelectorAll<HTMLAnchorElement>(`:is(${annotationLayerSelector}) .linkAnnotation a`));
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
                paneCounts,
                structTreeFocusableCount,
            };
        },
        {
            pageContainerSelector: pdfViewerDomSelectors.pageContainer,
            textLayerSelector: pdfViewerDomSelectors.textLayer,
            annotationLayerSelector: pdfViewerDomSelectors.annotationLayer,
        },
    );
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

describe('browser split-pane tagged PDF accessibility identity scope (R05)', () => {
    it('scopes annotation and marked-content DOM IDs across split panes, two documents reusing object IDs, keyboard activation, zoom, and Chromium AX tree', async () => {
        const docABuffer = await buildTwoPageTaggedPdf('Alpha');
        const docBBuffer = await buildTwoPageTaggedPdf('Beta');

        const context = await lifecycle.browser.newContext({ viewport: { width: 1600, height: 900 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        try {
            await openPdfFromChooser(page, {
                name: 'tagged-alpha.pdf',
                mimeType: 'application/pdf',
                buffer: docABuffer,
            });
            await page.locator(`${pdfViewerDomSelectors.renderedPageContainer} .structTree`).first().waitFor({ state: 'attached' });

            // Split Right to show the exact same Rust-backed tagged PDF in two panes.
            await clickCenter(page, '.editor-pane.is-active .tab.is-active[data-tab-id]', 'right');
            await page.getByRole('menuitem', { name: 'Split Right', exact: true }).click();
            await expect.poll(() => page.locator('.editor-pane').count()).toBe(2);
            await page
                .locator('.editor-pane')
                .first()
                .locator(`${pdfViewerDomSelectors.renderedPageContainer} canvas`)
                .first()
                .waitFor({ state: 'visible' });
            await page
                .locator('.editor-pane')
                .last()
                .locator(`${pdfViewerDomSelectors.renderedPageContainer} canvas`)
                .first()
                .waitFor({ state: 'visible' });

            let splitAudit!: IPaneIdRefAudit;
            await expect
                .poll(async () => {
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
                    const audit = await auditSplitPanesDom(page);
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
                })
                .toBe(true);

            expect(splitAudit.duplicateIds).toEqual([]);
            expect(splitAudit.crossPaneRefs).toEqual([]);
            expect(splitAudit.danglingRefs).toEqual([]);
            expect(splitAudit.structTreeFocusableCount).toBe(0);
            expect(splitAudit.paneCounts[0]!.logicalLinkIds).toEqual(splitAudit.paneCounts[1]!.logicalLinkIds);
            expect(splitAudit.paneCounts[0]!.domLinkIds[0]).not.toBe(splitAudit.paneCounts[1]!.domLinkIds[0]);

            // Inspect real Chromium AX tree via CDP (pre-order traversal via childIds):
            // both panes expose heading, link (reparented via aria-owns), and figure in tagged reading order.
            const cdp = await context.newCDPSession(page);
            try {
                await expect
                    .poll(async () => {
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
                            .map((node, index) => (node.role?.value === 'figure' && node.name?.value === 'Alpha Diagram Alt' ? index : -1))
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
                    })
                    .toBe(true);
            } finally {
                await cdp.detach();
            }

            // Keyboard activation on Pane B's link navigates Pane B to page 2 while Pane A stays on page 1.
            const paneALink = page
                .locator('.editor-pane')
                .first()
                .locator(`${pdfViewerDomSelectors.annotationLayer} .linkAnnotation a`)
                .first();
            const paneBLink = page
                .locator('.editor-pane')
                .last()
                .locator(`${pdfViewerDomSelectors.annotationLayer} .linkAnnotation a`)
                .first();
            expect(await paneALink.getAttribute('aria-label')).toBe('Alpha Jump Link');
            expect(await paneBLink.getAttribute('aria-label')).toBe('Alpha Jump Link');
            await paneBLink.focus();
            await page.keyboard.press('Enter');
            await expect
                .poll(async () =>
                    page
                        .locator('.editor-pane')
                        .last()
                        .evaluate((pane) => {
                            const viewer = pane.querySelector<HTMLElement>('.pdfViewer');
                            return viewer ? viewer.scrollTop : 0;
                        }),
                )
                .toBeGreaterThan(100);

            // Zoom in Pane B and verify IDREFs remain scoped and non-dangling.
            await page.locator('.editor-pane').last().locator('.tab').first().click();
            await page.getByRole('button', { name: 'Zoom In', exact: true }).first().click();
            await expect
                .poll(async () => {
                    const zoomedAudit = await auditSplitPanesDom(page);
                    return (
                        zoomedAudit.duplicateIds.length === 0 &&
                        zoomedAudit.crossPaneRefs.length === 0 &&
                        zoomedAudit.danglingRefs.length === 0
                    );
                })
                .toBe(true);

            // Now open a SECOND distinct tagged PDF reusing identical PDF object IDs in Pane B via a new tab.
            await page.locator('.editor-pane').last().getByRole('button', { name: 'New Tab', exact: true }).click();
            await chooseViewerFile(
                page,
                {
                    name: 'tagged-beta.pdf',
                    mimeType: 'application/pdf',
                    buffer: docBBuffer,
                },
                'Open File',
            );

            await expect
                .poll(async () => {
                    const labels = await page.evaluate((annotationLayerSelector) => {
                        const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                        return panes.map((pane) =>
                            Array.from(pane.querySelectorAll<HTMLAnchorElement>(`:is(${annotationLayerSelector}) .linkAnnotation a`)).map(
                                (anchor) => anchor.getAttribute('aria-label'),
                            ),
                        );
                    }, pdfViewerDomSelectors.annotationLayer);
                    return labels[0]?.includes('Alpha Jump Link') === true && labels[1]?.includes('Beta Jump Link') === true;
                })
                .toBe(true);

            // Close the background Alpha tab in Pane B so Pane A holds Alpha and Pane B holds Beta.
            await page
                .locator('.editor-pane')
                .last()
                .locator('.tab')
                .first()
                .getByRole('button', { name: 'Close Tab', exact: true })
                .click();

            let twoDocAudit!: IPaneIdRefAudit;
            await expect
                .poll(async () => {
                    const ready = await page.evaluate((pageContainerSelector) => {
                        const panes = Array.from(document.querySelectorAll<HTMLElement>('.editor-pane'));
                        return (
                            panes.length === 2 &&
                            panes.every((pane) => pane.querySelectorAll('.tab').length === 1) &&
                            panes.every((pane) => {
                                const p1 = pane.querySelector<HTMLElement>(`${pageContainerSelector}[data-page="1"]`);
                                return p1?.dataset.pageLayerReadiness === 'ready';
                            })
                        );
                    }, pdfViewerDomSelectors.pageContainer);
                    if (!ready) {
                        return false;
                    }
                    const audit = await auditSplitPanesDom(page);
                    if (
                        audit.paneCounts.length === 2 &&
                        audit.paneCounts.every((pane) => pane.structTreeCount >= 1 && pane.linkAnchorCount >= 1)
                    ) {
                        twoDocAudit = audit;
                        return true;
                    }
                    return false;
                })
                .toBe(true);

            expect(twoDocAudit.duplicateIds).toEqual([]);
            expect(twoDocAudit.crossPaneRefs).toEqual([]);
            expect(twoDocAudit.danglingRefs).toEqual([]);
            expect(twoDocAudit.paneCounts[0]!.logicalLinkIds).toEqual(twoDocAudit.paneCounts[1]!.logicalLinkIds);
            expect(twoDocAudit.paneCounts[0]!.domLinkIds[0]).not.toBe(twoDocAudit.paneCounts[1]!.domLinkIds[0]);

            // Verify Chromium AX tree exposes BOTH Alpha and Beta documents distinctly in pre-order.
            const cdpTwoDoc = await context.newCDPSession(page);
            try {
                const { nodes } = (await cdpTwoDoc.send('Accessibility.getFullAXTree')) as { nodes: IAxNode[] };
                const activeNodes = walkAxPreOrder(nodes);
                expect(activeNodes.some((node) => node.role?.value === 'link' && node.name?.value === 'Alpha Jump Link')).toBe(true);
                expect(activeNodes.some((node) => node.role?.value === 'link' && node.name?.value === 'Beta Jump Link')).toBe(true);
                expect(activeNodes.some((node) => node.role?.value === 'heading' && node.name?.value?.includes('Alpha Heading'))).toBe(
                    true,
                );
                expect(activeNodes.some((node) => node.role?.value === 'heading' && node.name?.value?.includes('Beta Heading'))).toBe(true);
            } finally {
                await cdpTwoDoc.detach();
            }

            // Also verify real tagged table fixture in split panes.
            const tableBuffer = readFileSync(resolve('tests/fixtures/pdf-text/tagged-prose-table.pdf'));
            await openPdfFromChooser(page, {
                name: 'tagged-prose-table.pdf',
                mimeType: 'application/pdf',
                buffer: tableBuffer,
            });
            await page
                .locator(`${pdfViewerDomSelectors.renderedPageContainer} .structTree [role="table"]`)
                .first()
                .waitFor({ state: 'attached' });
            await clickCenter(page, '.editor-pane.is-active .tab.is-active[data-tab-id]', 'right');
            await page.getByRole('menuitem', { name: 'Split Right', exact: true }).click();
            await expect.poll(() => page.locator('.editor-pane').count()).toBe(2);
            await page
                .locator('.editor-pane')
                .first()
                .locator(`${pdfViewerDomSelectors.renderedPageContainer} canvas`)
                .first()
                .waitFor({ state: 'visible' });
            await page
                .locator('.editor-pane')
                .last()
                .locator(`${pdfViewerDomSelectors.renderedPageContainer} canvas`)
                .first()
                .waitFor({ state: 'visible' });
            let tableAudit!: IPaneIdRefAudit;
            await expect
                .poll(async () => {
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
                    const audit = await auditSplitPanesDom(page);
                    if (
                        audit.paneCounts.length === 2 &&
                        audit.paneCounts.every((pane) => pane.structTreeCount >= 1 && pane.resolvedOwnPaneRefs >= 20)
                    ) {
                        tableAudit = audit;
                        return true;
                    }
                    return false;
                })
                .toBe(true);

            expect(tableAudit.duplicateIds).toEqual([]);
            expect(tableAudit.crossPaneRefs).toEqual([]);
            expect(tableAudit.danglingRefs).toEqual([]);

            const cdpTable = await context.newCDPSession(page);
            try {
                await expect
                    .poll(async () => {
                        const { nodes } = (await cdpTable.send('Accessibility.getFullAXTree')) as { nodes: IAxNode[] };
                        const activeNodes = walkAxPreOrder(nodes);
                        const tables = activeNodes.filter((node) => node.role?.value === 'table');
                        const cells = activeNodes.filter((node) => node.role?.value === 'cell');
                        return tables.length >= 2 && cells.length >= 16;
                    })
                    .toBe(true);
            } finally {
                await cdpTable.detach();
            }

            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    });

    it('shares live edits, undo, dirty state, save, and page deletion across split panes while keeping the sibling pane on its page', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        for (let pageNumber = 1; pageNumber <= 4; pageNumber += 1) {
            pdf.addPage([612, 792]).drawText(`Split shared page ${String(pageNumber)}`, { x: 48, y: 720, font, size: 18 });
        }
        const source = Buffer.from(await pdf.save());

        const context = await lifecycle.browser.newContext({ viewport: { width: 1600, height: 900 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        try {
            await openPdfFromChooser(page, {
                name: 'split-shared-edits.pdf',
                mimeType: 'application/pdf',
                buffer: source,
            });
            await settleActiveOpen(page);

            await clickCenter(page, '.editor-pane.is-active .tab.is-active[data-tab-id]', 'right');
            await page.getByRole('menuitem', { name: 'Split Right', exact: true }).click();
            await expect.poll(() => page.locator('.editor-pane').count()).toBe(2);
            const leftPane = page.locator('.editor-pane').first();
            const rightPane = page.locator('.editor-pane').last();
            await leftPane.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });
            await rightPane.locator('.page_container--rendered canvas').first().waitFor({ state: 'visible' });

            // Move the right pane to page 3 while the left pane stays on page 1.
            await rightPane.locator('.tab.is-active').click();
            await page.locator('.page-controls-display').click();
            const pageInput = page.locator('.page-controls-inline-input');
            await pageInput.fill('3');
            await pageInput.press('Enter');
            await expect
                .poll(() => rightPane.locator('.page_container[data-page="3"] .text-layer').innerText())
                .toContain('Split shared page 3');

            // Add a sticky note in the left pane and verify shared dirty state + live note in the right pane.
            await leftPane.locator('.tab.is-active').click();
            const undoneNote = 'Shared split note to undo';
            await addNote(page, undoneNote, { x: 180, y: 200 });
            await expect.poll(() => leftPane.locator('.tab.is-active.is-dirty').count()).toBe(1);
            await expect.poll(() => rightPane.locator('.tab.is-active.is-dirty').count()).toBe(1);

            await rightPane.locator('.tab.is-active').click();
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await page.getByRole('tab', { name: /Annotations/u }).click();
            await expect.poll(() => rightPane.locator('.notes-panel').innerText()).toContain(undoneNote);

            // Undo from the right pane removes the note from both panes (first undo clears text, second removes the note).
            for (let attempt = 0; attempt < 4; attempt += 1) {
                if ((await leftPane.locator('.pdf-annotation-editor-note').count()) === 0) {
                    break;
                }
                await page.locator('#editor-global-toolbar-host button[aria-label^="Undo"]:not([disabled])').first().click();
            }
            await expect.poll(() => rightPane.locator('.notes-panel').innerText()).not.toContain(undoneNote);
            await expect.poll(() => leftPane.locator('.pdf-annotation-editor-note').count()).toBe(0);

            // Place a note on page 3 in the right pane, then delete page 1 from the left pane.
            const keptNote = 'Shared note kept on page 3';
            await page.getByRole('button', { name: 'Place a note on the page.', exact: true }).click();
            await rightPane
                .locator('.page_container--rendered[data-page="3"]:not([aria-busy="true"])')
                .first()
                .click({
                    position: { x: 180, y: 220 },
                });
            await page.getByRole('textbox', { name: 'Write annotation note', exact: true }).fill(keptNote);
            await page.getByRole('button', { name: 'Minimize note', exact: true }).click();
            await expect.poll(() => rightPane.locator('.notes-panel').innerText()).toContain(keptNote);

            const readCenterPage = (pane: ReturnType<Page['locator']>) =>
                pane.evaluate((node) => {
                    const viewer = node.querySelector<HTMLElement>('#pdf-viewer');
                    const rect = viewer?.getBoundingClientRect();
                    if (!rect) {
                        return null;
                    }
                    const centerY = rect.top + rect.height / 2;
                    const match = Array.from(node.querySelectorAll<HTMLElement>('#pdf-viewer .page_container[data-page]')).find(
                        (container) => {
                            const box = container.getBoundingClientRect();
                            return box.height > 0 && box.top <= centerY && box.bottom >= centerY;
                        },
                    );
                    return match ? Number(match.dataset.page) : null;
                });

            await expect.poll(() => page.locator('.page-controls-current-primary').textContent()).toBe('3');
            await expect.poll(() => readCenterPage(rightPane)).toBe(3);

            await leftPane.locator('.tab.is-active').click();
            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await leftPane.getByRole('tab', { name: 'Pages', exact: true }).click();
            await leftPane.locator('[data-thumbnail-page="1"]').first().click({ button: 'right' });
            expect(await leftPane.locator('.app-sidebar-shell').evaluate((sidebar) => sidebar.scrollLeft)).toBe(0);
            await page.getByRole('menuitem', { name: 'Delete Pages', exact: true }).click();

            await expect.poll(() => page.locator('.page-controls-total').textContent()).toBe('3');
            await expect.poll(() => rightPane.locator('.page_container[data-page="4"]').count()).toBe(0);
            // Right pane stays anchored on its original page 3 content (now page 2 after deleting page 1).
            await expect.poll(() => readCenterPage(rightPane)).toBe(2);
            await rightPane.locator('.tab.is-active').click();
            await expect.poll(() => page.locator('.page-controls-current-primary').textContent()).toBe('2');
            await expect
                .poll(() => rightPane.locator('.page_container[data-page="2"] .text-layer').innerText())
                .toContain('Split shared page 3');

            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            const [download] = await Promise.all([
                page.waitForEvent('download'),
                page.getByRole('menuitem', { name: /^Save As/u }).click(),
            ]);
            const saved = await PDFDocument.load(await readDownloadBytes(download));
            expect(saved.getPageCount()).toBe(3);
            expect(noteTexts(saved, '/Text')).toContain(keptNote);
            const page2Notes = saved
                .getPage(1)
                .node.lookup(PDFName.of('Annots'), PDFArray)
                .asArray()
                .map((ref) =>
                    saved.context.lookup(ref, PDFDict).lookupMaybe(PDFName.of('Contents'), PDFString, PDFHexString)?.decodeText(),
                );
            expect(page2Notes).toContain(keptNote);
            expect(problems).toEqual([]);
        } finally {
            await context.close();
        }
    });
});
