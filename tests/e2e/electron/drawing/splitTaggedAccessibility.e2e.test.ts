import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { PDFDocument, PDFName, PDFNumber, PDFString, StandardFonts } from 'pdf-lib';
import type { Page } from 'puppeteer-core';
import { afterEach, describe, expect, it } from 'vitest';
import { pdfViewerDomSelectors } from '@app/modules/pdf-viewer/dom/pdfViewerDom';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { waitForPdfLoaded, waitForViewerInteractive } from '@tests/e2e/electron/helpers/viewerCore';
import { splitActiveTabFromTabMenu } from '@tests/e2e/electron/helpers/workspaceTabs';

const TIMEOUT_MS = 180_000;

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

let session: IElectronE2ESession | null = null;
let tempDir: string | null = null;

afterEach(async () => {
    await session?.stop({ preserveArtifacts: true });
    session = null;
    if (tempDir) {
        await rm(tempDir, { recursive: true, force: true });
        tempDir = null;
    }
});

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

describe('Electron E2E - split-pane tagged PDF accessibility identity scope (R05)', () => {
    it(
        'scopes annotation and marked-content IDs in split panes, verifies Electron AX reading order, and activates links via keyboard',
        async () => {
            const stamp = Date.now();
            tempDir = await mkdtemp(join(tmpdir(), 'evb-r05-e2e-'));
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

            // Verify real Electron Chromium AX tree pre-order (heading < link < figure in both panes).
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

            // Focus Pane B's native link anchor and activate with Enter: Pane B scrolls to page 2 independently.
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
