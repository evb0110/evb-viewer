import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { randomUUID } from 'node:crypto';
import { join, resolve } from 'node:path';
import { afterAll, describe, expect, it } from 'vitest';
import type { Page } from 'puppeteer-core';
import { PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFString } from 'pdf-lib';
import { verifyInteropRendering } from '@scripts/verify-interop-rendering.mjs';
import { inspectPdf } from '@scripts/verify-interop-corpus.mjs';
import { createElectronE2ESessionFixture } from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import { clickAsUser, revealForPointer } from '@tests/e2e/electron/helpers/userInput';
import {
    clickAnnotationTool,
    collectAnnotationOwnershipDebugState,
    createCanonicalTextBoxWithPointer,
    createStickyNoteWithPointer,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import { readPdfTextAnnotationRecords } from '@tests/e2e/electron/helpers/fixtures';
import { callWorkspaceCommand, waitForAutomationEvent, waitForSaveFrontierReady } from '@tests/e2e/electron/helpers/workspaceExpose';
import {
    clickVisibleToolbarButton,
    triggerOpenPathInApp,
    openDocumentSidebarTab,
    openPdfInApp,
    saveViaVisibleToolbar,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import { readDocumentBytes } from '@tests/e2e/electron/helpers/electronApiHelpers';
import { encryptFixturePdfWithExternalQpdf } from '@tests/e2e/electron/helpers/externalQpdf';

const CORPUS_DIRECTORY = resolve(process.cwd(), 'tests/fixtures/electron/interop');
const SYNTHETIC_FIXTURE = join(CORPUS_DIRECTORY, 'synthetic-annotation-interoperability.pdf');
const STOCK_FIXTURE = join(CORPUS_DIRECTORY, 'stock-pdfjs-save-of-synthetic.pdf');
const ACCEPTANCE_TIMEOUT_MS = 180_000;
const SAVE_TIMEOUT_MS = 60_000;
const EXPECTED_IMPORTED_KINDS = ['note', 'placed-image', 'shape', 'text-box', 'text-markup'];
const ACTIVE_WORKSPACE_SELECTOR = '.editor-pane.is-active .workspace-host[data-workspace-active="true"]';
const INTEROP_E2E_SCRATCH_ROOT = resolve(process.cwd(), '.devkit', 'artifacts');
const interopE2eFixtureDirectories: string[] = [];

const sessionFixture = createElectronE2ESessionFixture({
    restartBeforeEach: true,
    sessionName: () => `e2e-interop-vps-${Date.now()}`,
});

function copyFreshFixture(sourcePath: string, label: string) {
    mkdirSync(INTEROP_E2E_SCRATCH_ROOT, { recursive: true });
    const directory = mkdtempSync(join(INTEROP_E2E_SCRATCH_ROOT, `.issue-167-vps-input-${label}-`));
    interopE2eFixtureDirectories.push(directory);
    const destination = join(directory, 'document.pdf');
    copyFileSync(sourcePath, destination);
    return destination;
}

async function createGeneratedEncryptedFixture(sourcePath: string) {
    mkdirSync(INTEROP_E2E_SCRATCH_ROOT, { recursive: true });
    const directory = mkdtempSync(join(INTEROP_E2E_SCRATCH_ROOT, '.issue-167-vps-encrypted-'));
    interopE2eFixtureDirectories.push(directory);
    const destination = join(directory, 'encrypted-input.pdf');
    const password = `evb-interop-${process.pid}-${Date.now()}-${randomUUID()}`;
    await encryptFixturePdfWithExternalQpdf(sourcePath, destination, password, password);
    return {
        password,
        path: destination,
    };
}

afterAll(async () => {
    // Stop the Electron session before deleting a test-owned input. A queued
    // save can still be finishing after its automation wait has expired.
    await sessionFixture.stop({ preserveArtifacts: true });
    for (const directory of interopE2eFixtureDirectories) {
        rmSync(directory, {
            force: true,
            recursive: true,
        });
    }
});

async function expectImportedCanonicalKinds(page: Page) {
    await page.waitForFunction(
        (expectedKinds: string[], activeWorkspaceSelector: string) => {
            // Scope to the active tab's workspace host so reopen steps do not
            // match an earlier inactive tab whose static annotation layer is
            // already mounted in the DOM.
            const editorLayer = document.querySelector<HTMLElement>(
                `${activeWorkspaceSelector} .page_container[data-page="1"] .pdf-annotation-editor-layer`,
            );
            const kinds = Array.from(editorLayer?.querySelectorAll<HTMLElement>('[data-annotation-id][data-annotation-kind]') ?? [])
                .map((entity) => entity.dataset.annotationKind ?? '')
                .filter((kind, index, values) => values.indexOf(kind) === index)
                .sort();
            const staticLayer = document.querySelector<HTMLElement>(
                `${activeWorkspaceSelector} .page_container[data-page="1"] .annotation-layer`,
            );
            const staticNonLinkAnnotationCount = Array.from(
                staticLayer?.querySelectorAll<HTMLElement>('[data-annotation-id]') ?? [],
            ).filter((element) => !element.closest('.linkAnnotation')).length;
            const staticLinkHrefs = Array.from(staticLayer?.querySelectorAll<HTMLAnchorElement>('.linkAnnotation a[data-href]') ?? []).map(
                (link) => link.dataset.href ?? '',
            );
            return (
                kinds.join(',') === expectedKinds.slice().sort().join(',') &&
                staticNonLinkAnnotationCount > 0 &&
                staticLinkHrefs.includes('https://example.com/evb-interop-corpus')
            );
        },
        { timeout: SAVE_TIMEOUT_MS },
        EXPECTED_IMPORTED_KINDS,
        ACTIVE_WORKSPACE_SELECTOR,
    );
    const debug = await collectAnnotationOwnershipDebugState(page);
    expect([...new Set(debug.canonicalEntities.map((entity) => entity.kind))].sort()).toEqual(EXPECTED_IMPORTED_KINDS);
    expect(debug.legacyEditorLayerCount).toBe(0);
    expect(debug.staticNonLinkAnnotationCount).toBeGreaterThan(0);
    expect(debug.staticLinkHrefs).toContain('https://example.com/evb-interop-corpus');
    const comments = debug.workspaceState.annotationComments as Array<Record<string, unknown>> | undefined;
    const legacyNote = comments?.find((comment) => comment.text === 'Legacy note to edit');
    expect(legacyNote).toMatchObject({
        source: 'pdf',
        annotationKind: 'note',
        text: 'Legacy note to edit',
    });
    expect(debug.canonicalEntities).toContainEqual(
        expect.objectContaining({
            id: legacyNote?.appAnnotationId,
            kind: 'note',
        }),
    );
    return debug;
}

async function editImportedTextBox(page: Page) {
    const point = await page.evaluate((activeWorkspaceSelector: string) => {
        const entity = document.querySelector<HTMLElement>(
            `${activeWorkspaceSelector} .page_container[data-page="1"] [data-annotation-kind="text-box"]`,
        );
        if (!entity) {
            return null;
        }
        const rect = entity.getBoundingClientRect();
        return {
            x: rect.left + rect.width / 2,
            y: rect.top + rect.height / 2,
        };
    }, ACTIVE_WORKSPACE_SELECTOR);
    if (!point) {
        throw new Error('The committed corpus did not expose an imported text box');
    }
    await page.mouse.click(point.x, point.y);
    await page.waitForFunction(
        (activeWorkspaceSelector: string) =>
            document.querySelector(
                `${activeWorkspaceSelector} .page_container[data-page="1"] [data-annotation-kind="text-box"].is-selected`,
            ) !== null,
        { timeout: SAVE_TIMEOUT_MS },
        ACTIVE_WORKSPACE_SELECTOR,
    );
    await page.$eval(`${ACTIVE_WORKSPACE_SELECTOR} .page_container[data-page="1"] [data-pdf-annotation-editor-surface]`, (element) =>
        (element as HTMLElement).focus({ preventScroll: true }),
    );
    await page.keyboard.press('ArrowRight');
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => document.querySelector('.annotation-style-popover') === null, { timeout: SAVE_TIMEOUT_MS });
    await waitForSaveFrontierReady(page, SAVE_TIMEOUT_MS);
    const debug = await collectAnnotationOwnershipDebugState(page);
    expect(debug.annotationDirtyEntityCount).toBeGreaterThan(0);
}

async function openPasswordProtectedPdf(page: Page, path: string, password: string) {
    // The encrypted open cannot satisfy waitForPdfLoaded until the password
    // prompt has been answered. Trigger the transaction first, then drive the
    // shared password dialog and wait for the resulting PDF.
    await triggerOpenPathInApp(page, path, SAVE_TIMEOUT_MS);
    await page.waitForSelector('input[type="password"]', {
        timeout: SAVE_TIMEOUT_MS,
        visible: true,
    });
    await page.type('input[type="password"]', password);
    await page.keyboard.press('Enter');
    await waitForPdfLoaded(page, SAVE_TIMEOUT_MS);
    await waitForViewerInteractive(page, SAVE_TIMEOUT_MS);
}

async function saveDecryptedOutput(page: Page, path: string) {
    const savePromise = callWorkspaceCommand<boolean>(page, 'handleSave');
    await page.waitForSelector('.unencrypted-save-dialog', {
        timeout: SAVE_TIMEOUT_MS,
        visible: true,
    });
    await clickAsUser(page, '[data-testid="unencrypted-save-continue"]');
    await expect(savePromise).resolves.toEqual({
        called: true,
        value: true,
    });
    await waitForAutomationEvent(page, 'save-committed', {
        path,
        timeoutMs: SAVE_TIMEOUT_MS,
    });
}

describe('Electron E2E - VPS interoperability acceptance', () => {
    it(
        'imports, edits, saves, independently renders, and reopens the committed corpus twice',
        async () => {
            const session = sessionFixture.getSession();
            const fixturePath = copyFreshFixture(SYNTHETIC_FIXTURE, 'corpus');
            const artifactDirectory = join(process.cwd(), '.devkit/artifacts', `issue-167-vps-corpus-${Date.now()}`);

            await openPdfInApp(session.page, fixturePath, SAVE_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, SAVE_TIMEOUT_MS);
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);
            const initial = await expectImportedCanonicalKinds(session.page);
            expect(initial.canonicalEntities.length).toBeGreaterThanOrEqual(6);

            await editImportedTextBox(session.page);
            await saveViaVisibleToolbar(session.page, SAVE_TIMEOUT_MS, fixturePath);
            await verifyInteropRendering({
                artifactDirectory,
                corpusDirectory: CORPUS_DIRECTORY,
                inputPaths: [fixturePath],
            });
            const savedAnnotations = await inspectPdf(fixturePath);
            expect(savedAnnotations.annotations).toContainEqual(
                expect.objectContaining({
                    kind: 'note',
                    legacyFreeTextPopup: true,
                    name: 'interop-marker-edited-legacy-note',
                    subtype: 'FreeText',
                }),
            );

            const reopenOne = copyFreshFixture(fixturePath, 'reopen-one');
            await openPdfInApp(session.page, reopenOne, SAVE_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, SAVE_TIMEOUT_MS);
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);
            await expectImportedCanonicalKinds(session.page);

            const reopenTwo = copyFreshFixture(reopenOne, 'reopen-two');
            await openPdfInApp(session.page, reopenTwo, SAVE_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, SAVE_TIMEOUT_MS);
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);
            await expectImportedCanonicalKinds(session.page);

            const manifest = JSON.parse(readFileSync(join(CORPUS_DIRECTORY, 'corpus-manifest.json'), 'utf8'));
            expect(manifest.entries.every((entry: { status: string }) => entry.status === 'ready')).toBe(true);
        },
        ACCEPTANCE_TIMEOUT_MS,
    );

    it(
        'opens a generated encrypted corpus input and saves a password-free output',
        async () => {
            const session = sessionFixture.getSession();
            const encrypted = await createGeneratedEncryptedFixture(STOCK_FIXTURE);
            const artifactDirectory = join(process.cwd(), '.devkit/artifacts', `issue-167-vps-encrypted-${Date.now()}`);

            await openPasswordProtectedPdf(session.page, encrypted.path, encrypted.password);
            await expectImportedCanonicalKinds(session.page);
            const beforeEncryptedNotes = new Set(
                (await collectAnnotationOwnershipDebugState(session.page)).canonicalEntities
                    .filter((entity) => entity.kind === 'note')
                    .map((entity) => entity.id),
            );
            await createStickyNoteWithPointer(
                session.page,
                'generated encrypted input note',
                {
                    x: 0.15,
                    y: 0.8,
                },
                1,
                { allowClearPointSearch: true },
            );
            const placementHandle = await session.page.waitForFunction(
                (previousIds: string[], activeWorkspaceSelector: string) => {
                    const previous = new Set(previousIds);
                    const created = Array.from(
                        document.querySelectorAll<HTMLElement>(
                            `${activeWorkspaceSelector} .pdf-annotation-editor-layer [data-annotation-id][data-annotation-kind="note"]`,
                        ),
                    ).find((entity) => !previous.has(entity.dataset.annotationId ?? ''));
                    const pageContainer = created?.closest<HTMLElement>('.page_container');
                    if (!created || !pageContainer) {
                        return false;
                    }
                    const rect = created.getBoundingClientRect();
                    const pageRect = pageContainer.getBoundingClientRect();
                    return {
                        height: rect.height,
                        insidePage:
                            rect.left >= pageRect.left &&
                            rect.right <= pageRect.right &&
                            rect.top >= pageRect.top &&
                            rect.bottom <= pageRect.bottom,
                        pageNumber: pageContainer.dataset.page ?? null,
                        width: rect.width,
                    };
                },
                { timeout: SAVE_TIMEOUT_MS },
                [...beforeEncryptedNotes],
                ACTIVE_WORKSPACE_SELECTOR,
            );
            const placement = (await placementHandle.jsonValue()) as {
                height: number;
                insidePage: boolean;
                pageNumber: string | null;
                width: number;
            };
            await placementHandle.dispose();
            expect(placement.pageNumber).toBe('1');
            expect(placement.insidePage).toBe(true);
            expect(placement.width).toBeGreaterThan(0);
            expect(placement.height).toBeGreaterThan(0);
            await saveDecryptedOutput(session.page, encrypted.path);
            const renderResult = await verifyInteropRendering({
                artifactDirectory,
                corpusDirectory: CORPUS_DIRECTORY,
                inputPaths: [encrypted.path],
            });
            expect(renderResult.files).toHaveLength(1);
            expect(renderResult.files[0]?.qpdf.stdout).toContain('File is not encrypted');

            await openPdfInApp(session.page, encrypted.path, SAVE_TIMEOUT_MS);
            await waitForPdfLoaded(session.page, SAVE_TIMEOUT_MS);
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);
            await expectImportedCanonicalKinds(session.page);
        },
        ACCEPTANCE_TIMEOUT_MS,
    );
});

describe('Electron E2E - annotation save budgets and imported replies', () => {
    it(
        'explains an oversized imported identity without losing dirty edits or saved bytes',
        async () => {
            const { page } = sessionFixture.getSession();
            const fixture = copyFreshFixture(resolve('tests/fixtures/electron/reader-highlight-replies.pdf'), 'oversized-identity');
            const pdf = await PDFDocument.load(readFileSync(fixture));
            const annots = pdf.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray).asArray();
            const shape = annots
                .map((ref) => pdf.context.lookup(ref, PDFDict))
                .find((dict) => dict.lookup(PDFName.of('Subtype'), PDFName).asString() === '/Square')!;
            shape.set(PDFName.of('NM'), PDFHexString.fromText(`evb-shape:${'é'.repeat(1_100)}`));
            writeFileSync(fixture, await pdf.save({ useObjectStreams: false }));
            await openPdfInApp(page, fixture);
            await waitForPdfLoaded(page);
            const originalBytes = readFileSync(fixture);
            const workingBytes = await readDocumentBytes(page);
            await clickAnnotationTool(page, 'Select');
            const selector = `${ACTIVE_WORKSPACE_SELECTOR} .pdf-annotation-editor-layer [data-annotation-kind="shape"]`;
            const target = await page.waitForSelector(selector, { visible: true });
            await clickAsUser(page, target!);
            await page.waitForFunction((query: string) => document.querySelector(query)?.classList.contains('is-selected'), {}, selector);
            const start = await revealForPointer(page, target!);
            const before = await target!.boundingBox();
            await page.mouse.move(start.x, start.y);
            await page.mouse.down();
            await page.mouse.move(start.x + 35, start.y + 25, { steps: 12 });
            await page.mouse.up();
            await expect
                .poll(async () => {
                    const bounds = await target!.boundingBox();
                    return Math.abs(bounds!.x - before!.x) + Math.abs(bounds!.y - before!.y);
                })
                .toBeGreaterThan(10);
            expect(await page.$('.tab.is-dirty')).not.toBeNull();
            await clickVisibleToolbarButton(page, 'Save');
            await page.waitForSelector('.app-toast-failure', { visible: true });
            const description = await page.$eval('.app-toast-failure', (element) => element.textContent);
            expect(description).toMatch(/2048.*UTF-8|UTF-8.*2048/u);
            expect(description).toContain('another PDF editor');
            expect(description).toContain('Your edits remain open');
            expect(await page.$('.tab.is-dirty')).not.toBeNull();
            expect(readFileSync(fixture)).toEqual(originalBytes);
            expect(await readDocumentBytes(page)).toEqual(workingBytes);
            const artifactDirectory = resolve('.devkit/artifacts', `identity-refusal-${Date.now()}`);
            mkdirSync(artifactDirectory, { recursive: true });
            await page.screenshot({ path: join(artifactDirectory, 'refused-save.png') });
            copyFileSync(fixture, join(artifactDirectory, 'original.pdf'));
            writeFileSync(join(artifactDirectory, 'working.pdf'), await readDocumentBytes(page));
            console.log(`IDENTITY_REFUSAL_EVIDENCE ${artifactDirectory}`);
        },
        ACCEPTANCE_TIMEOUT_MS,
    );

    it(
        'imports cross-page replies under their parents and keeps them after save and reopen',
        async () => {
            const { page } = sessionFixture.getSession();
            const fixture = copyFreshFixture(resolve('tests/fixtures/electron/reader-highlight-replies.pdf'), 'reader-replies');
            const pdf = await PDFDocument.load(readFileSync(fixture));
            const firstPage = pdf.getPage(0);
            const annots = firstPage.node.lookup(PDFName.of('Annots'), PDFArray).asArray();
            const replyRef = annots.find(
                (ref) =>
                    pdf.context.lookup(ref, PDFDict).lookupMaybe(PDFName.of('Contents'), PDFString)?.decodeText() ===
                    'Reader reply on highlight',
            )!;
            const secondPage = pdf.addPage([612, 792]);
            firstPage.node.set(PDFName.of('Annots'), pdf.context.obj(annots.filter((ref) => ref !== replyRef)));
            secondPage.node.set(PDFName.of('Annots'), pdf.context.obj([replyRef]));
            pdf.context.lookup(replyRef, PDFDict).set(PDFName.of('P'), secondPage.ref);
            const statusDictionary = pdf.context.obj({
                Type: 'Annot',
                Subtype: 'Text',
                IRT: pdf.context.lookup(replyRef, PDFDict).get(PDFName.of('IRT'))!,
                P: firstPage.ref,
                Rect: [100, 100, 120, 120],
                Contents: PDFString.of(''),
                T: PDFString.of('Status reviewer'),
                State: PDFString.of('Accepted'),
                StateModel: PDFString.of('Review'),
            });
            const statusRef = pdf.context.register(statusDictionary);
            firstPage.node.lookup(PDFName.of('Annots'), PDFArray).push(statusRef);

            writeFileSync(fixture, await pdf.save({ useObjectStreams: false }));
            const originalBytes = readFileSync(fixture);
            const statusObjectBytes = originalBytes
                .toString('latin1')
                .match(new RegExp(`${statusRef.objectNumber} 0 obj[\\s\\S]*?endobj`))![0];
            const artifactDirectory = resolve('.devkit/artifacts', `reader-replies-${Date.now()}`);
            mkdirSync(artifactDirectory, { recursive: true });
            const expectThreads = async (entityCount: number) => {
                await openDocumentSidebarTab(page, 'annotations');
                await page.waitForFunction(() => document.body.innerText.includes('Highlight parent comment'));
                const threads = await page.evaluate(() =>
                    Array.from(
                        document.querySelectorAll(
                            '.editor-pane.is-active .workspace-host[data-workspace-active="true"] [data-testid="annotation-note-reply"]',
                        ),
                    ).map((reply) => ({
                        text: reply.textContent,
                        parent: reply.closest('.note-item')?.textContent,
                        kind: reply.closest<HTMLElement>('.note-item')?.dataset.annotationKind,
                    })),
                );
                expect(threads).toEqual(
                    expect.arrayContaining([
                        expect.objectContaining({
                            text: expect.stringContaining('Reader reply on highlight'),
                            parent: expect.stringContaining('Highlight parent comment'),
                            kind: 'text-markup',
                        }),
                        expect.objectContaining({
                            text: expect.stringContaining('Reader reply on square'),
                            kind: 'shape',
                        }),
                    ]),
                );
                expect(threads).toHaveLength(3);
                expect(threads).toContainEqual(
                    expect.objectContaining({
                        text: expect.stringContaining('Accepted'),
                        kind: 'text-markup',
                    }),
                );
                for (const [kind, text] of [
                    ['text-markup', 'Reader reply on highlight'],
                    ['shape', 'Reader reply on square'],
                    ['text-markup', 'Accepted'],
                ] as const) {
                    const replyRows = `.editor-pane.is-active .workspace-host[data-workspace-active="true"] .note-item[data-annotation-kind="${kind}"] .note-item-reply`;
                    const index = await page.$$eval(
                        replyRows,
                        (rows, expected) =>
                            rows.findIndex((row) => row.querySelector('.note-item-reply-text')?.textContent?.trim() === expected),
                        text,
                    );
                    expect(index).toBeGreaterThanOrEqual(0);
                    const selector = `${replyRows}:nth-child(${index + 1}) .note-item-reply-text`;
                    await revealForPointer(page, selector);
                    const deltaY = await page.$eval(selector, (reply) => {
                        const range = document.createRange();
                        range.selectNodeContents(reply);
                        const bounds = range.getBoundingClientRect();
                        const clip = reply.closest('.notes-list')!.getBoundingClientRect();
                        return (bounds.top + bounds.bottom - clip.top - clip.bottom) / 2;
                    });
                    await page.mouse.wheel({ deltaY });
                    await page.waitForFunction(
                        (target, expectedText) => {
                            const reply = document.querySelector<HTMLElement>(target);
                            const viewport = reply?.closest('.notes-list');
                            if (!reply || !viewport || !reply.innerText.includes(expectedText)) {
                                return false;
                            }
                            const range = document.createRange();
                            range.selectNodeContents(reply);
                            const bounds = range.getBoundingClientRect();
                            const clip = viewport.getBoundingClientRect();
                            return (
                                bounds.top >= clip.top &&
                                bounds.bottom <= clip.bottom &&
                                bounds.left >= clip.left &&
                                bounds.right <= clip.right
                            );
                        },
                        {},
                        selector,
                        text,
                    );
                    await page.screenshot({
                        path: join(artifactDirectory, text === 'Accepted' ? `accepted-${entityCount}.png` : `${entityCount}-${kind}.png`),
                    });
                }
                const imported = await collectAnnotationOwnershipDebugState(page);
                expect(imported.canonicalEntities).toHaveLength(entityCount);
                expect(
                    imported.canonicalEntities
                        .filter((entity) => entity.kind !== 'text-box')
                        .map((entity) => entity.kind)
                        .sort(),
                ).toEqual(['shape', 'text-markup']);
            };
            await openPdfInApp(page, fixture);
            await waitForPdfLoaded(page);
            await expectThreads(2);
            // A real edit forces incremental writing; untouched reply dictionaries
            // must stay in the PDF and import under the same parents on reopen.
            await createCanonicalTextBoxWithPointer(page, 'Save preserves imported reply threads', {
                x: 0.4,
                y: 0.65,
            });
            await saveViaVisibleToolbar(page, SAVE_TIMEOUT_MS, fixture);
            await openPdfInApp(page, copyFreshFixture(fixture, 'reader-replies-reopen'));
            await waitForPdfLoaded(page);
            await expectThreads(3);
            const saved = await readPdfTextAnnotationRecords(fixture);
            expect(saved.filter((annotation) => annotation.contents.startsWith('Reader reply on'))).toHaveLength(2);
            const savedBytes = readFileSync(fixture);
            expect(savedBytes.toString('latin1')).toContain(statusObjectBytes);
            const reopened = await PDFDocument.load(savedBytes);
            expect(reopened.context.lookup(statusRef, PDFDict).toString()).toBe(statusDictionary.toString());
            const reply = reopened.getPage(1).node.lookup(PDFName.of('Annots'), PDFArray).asArray();
            expect(reply.map((ref) => ref.toString())).toEqual([replyRef.toString()]);
            expect(reopened.context.lookup(reply[0]!, PDFDict).lookup(PDFName.of('Contents'), PDFString).decodeText()).toBe(
                'Reader reply on highlight',
            );
            writeFileSync(join(artifactDirectory, 'input.pdf'), originalBytes);
            copyFileSync(fixture, join(artifactDirectory, 'saved.pdf'));
            console.log(`READER_REPLY_EVIDENCE ${artifactDirectory}`);
        },
        ACCEPTANCE_TIMEOUT_MS,
    );
});
