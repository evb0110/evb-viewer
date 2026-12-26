import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { existsSync } from 'node:fs';
import { chmod, mkdir, open, readFile, rename, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';
import { promisify } from 'node:util';
import { afterEach, describe, expect, it, onTestFinished } from 'vitest';
import { PDFDocument } from 'pdf-lib';
import type { Page } from 'puppeteer-core';
import type { ITypedStagedArtifact } from '@contracts/stagedArtifacts';
import { findSessionOwnedElectronPids } from '@scripts/electron-run/electronRunProcessIdentity';
import { collectDescendantPidsUnix, isProcessAlive } from '@scripts/electron-run/electronRunProcessTree';
import { getSessionInfo } from '@scripts/electron-run/electronRunSessionArtifacts';
import {
    createFixturePath,
    createMultiPageTextFixturePdf,
    readPdfAnnotationSummary,
    readPdfTextAnnotationRecords,
} from '@tests/e2e/electron/helpers/fixtures';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {
    clickVisibleToolbarButton,
    goToPageViaToolbar,
    openAnnotationsTab,
    openPdfInApp,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    clickLatestVisibleNoteWindowClose,
    createFreeTextAnnotationWithPointer,
    createStickyNoteWithPointer,
    waitForNoOpenNoteWindows,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import { waitForVisibleMountedPdfCanvases } from '@tests/e2e/electron/helpers/viewerVirtualizationContract';
import { stopCommittedSurfaceSampler } from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import {
    callWorkspaceCommand,
    getLatestAutomationEventId,
    waitForAutomationEvent,
    waitForSaveFrontierReady,
    waitForWorkspaceToolbarIdle,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import { getErrorMessage } from '@contracts/getErrorMessage';
import { extractPdfDocumentText } from '@electron/features/search/pdfTextExtraction';
import { checkPdfWithEngineAndExternalQpdf } from '@tests/e2e/electron/helpers/externalQpdf';

const E2E_TIMEOUT_MS = 180_000;
const SAVE_TIMEOUT_MS = 60_000;

interface ISaveReceiptProbe {
    barrierFinished: boolean;
    nativeProjectionEngaged: boolean;
    stagedArtifact: ITypedStagedArtifact | null;
}

interface ICommittedCanvasContinuitySnapshot {
    canvasClassName: string;
    height: number;
    pageContainerClassName: string;
    width: number;
}

type TSaveReceiptProbeWindow = Window & {
    __savedSidebar?: Element;
    __committedCanvasContinuitySnapshot?: ICommittedCanvasContinuitySnapshot;
    __resumeSaveReceiptCommit?: () => void;
    __saveReceiptProbe?: ISaveReceiptProbe;
};

function hashBytes(bytes: Uint8Array) {
    return createHash('sha256').update(bytes).digest('hex');
}

async function hashFile(path: string) {
    return hashBytes(await readFile(path));
}

async function waitForOpenedPdf(page: Page, path: string) {
    const results = await Promise.allSettled([
        waitForAutomationEvent(page, 'document-opened', {
            path,
            timeoutMs: SAVE_TIMEOUT_MS,
        }),
        waitForAutomationEvent(page, 'first-page-rendered', {
            path,
            timeoutMs: SAVE_TIMEOUT_MS,
        }),
    ]);
    const rejected = results.find((result) => result.status === 'rejected');
    if (rejected?.status === 'rejected') {
        throw rejected.reason;
    }
    await waitForPdfLoaded(page, SAVE_TIMEOUT_MS);
    await waitForViewerInteractive(page, SAVE_TIMEOUT_MS);
}

async function createDirtyStickyNote(page: Page) {
    await openAnnotationsTab(page, 30_000);
    const created = await callWorkspaceCommand<boolean>(page, 'commentAtPoint', [1, 0.72, 0.24, { preferTextAnchor: false }]);
    expect(created).toEqual({
        called: true,
        value: true,
    });
    await page.keyboard.press('Escape');
    await waitForWorkspaceToolbarIdle(page, { timeoutMs: 20_000 });
    await waitForSaveFrontierReady(page);
}

const ENABLED_SAVE_BUTTON_SELECTOR = 'button[aria-label="Save"], button[aria-label^="Save ("]';

async function findEnabledSaveButton(page: Page) {
    for (const button of await page.$$(ENABLED_SAVE_BUTTON_SELECTOR)) {
        const enabled = await button.evaluate((candidate) => {
            const rect = candidate.getBoundingClientRect();
            const style = window.getComputedStyle(candidate);
            return (
                !candidate.hasAttribute('disabled') &&
                candidate.getAttribute('aria-disabled') !== 'true' &&
                style.display !== 'none' &&
                style.visibility !== 'hidden' &&
                rect.width > 0 &&
                rect.height > 0
            );
        });
        if (enabled) {
            return button;
        }
    }
    return null;
}

async function isSaveButtonEnabled(page: Page) {
    return (await findEnabledSaveButton(page)) !== null;
}

// Clicks the visible toolbar Save control with a trusted pointer event.
async function clickEnabledSaveButton(page: Page) {
    const deadline = Date.now() + SAVE_TIMEOUT_MS;
    while (Date.now() < deadline) {
        const button = await findEnabledSaveButton(page);
        if (button) {
            await clickAsUser(page, button);
            return;
        }
        await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(resolve)));
    }
    throw new Error('The toolbar Save button did not become enabled');
}

async function saveFromWorkspace(page: Page, path: string) {
    const afterEventId = await getLatestAutomationEventId(page);
    await clickEnabledSaveButton(page);
    await waitForAutomationEvent(page, 'save-committed', {
        afterEventId,
        path,
        timeoutMs: SAVE_TIMEOUT_MS,
    });
}

async function clickSaveAndAwaitOutcome(page: Page, path: string) {
    const afterEventId = await getLatestAutomationEventId(page);
    await clickEnabledSaveButton(page);
    return Promise.race([
        waitForAutomationEvent(page, 'save-committed', {
            afterEventId,
            path,
            timeoutMs: SAVE_TIMEOUT_MS,
        }).then(() => 'saved' as const),
        page
            .waitForSelector('[aria-label="Last save failed"]', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            })
            .then(() => 'refused' as const),
    ]);
}

const GENERATED_TEXT_FIXTURE = join(process.cwd(), 'tests', 'fixtures', 'electron', 'generated-text.pdf');
// Appends a revision whose /Prev link points past the end of the file. The
// base is first written with a classic table and no object streams, so that
// qpdf can rebuild its cross-reference table and the file still opens.
async function appendRevisionWithBrokenPrev(source: Buffer) {
    const document = await PDFDocument.load(source, { updateMetadata: false });
    const pdf = Buffer.from(await document.save({ useObjectStreams: false }));
    const text = pdf.toString('latin1');
    const root = /\/Root\s+(\d+\s+\d+\s+R)/u.exec(text)?.[1];
    const size = /\/Size\s+(\d+)/u.exec(text)?.[1];
    if (!root || !size) {
        throw new Error('The fixture trailer has no /Root or /Size');
    }
    const revision = [
        'xref',
        '0 1',
        '0000000000 65535 f ',
        'trailer',
        `<< /Size ${size} /Root ${root} /Prev 999999999 >>`,
        'startxref',
        String(pdf.length + 1),
        '%%EOF',
        '',
    ].join('\n');
    return Buffer.concat([pdf, Buffer.from(`\n${revision}`, 'latin1')]);
}

// Issue #893: qpdf can reach these files only by rebuilding their
// cross-reference table, so an append has no revision it can extend.
const DAMAGED_XREF_CASES = [
    ['a trailer past the startxref search window', (pdf: Buffer) => Buffer.concat([pdf, Buffer.alloc(4096, 'x')])],
    ['a startxref comment after the final EOF', (pdf: Buffer) => Buffer.concat([pdf, Buffer.from('\n% startxref\n1\n', 'latin1')])],
    ['a revision whose /Prev points past the file', appendRevisionWithBrokenPrev],
] as const;
// The saved file must be structurally clean, not merely recoverable, and carry
// every page's original text.
async function expectSavedPdfKeepsGeneratedText(path: string) {
    await checkPdfWithEngineAndExternalQpdf(path);
    expect(await extractPdfDocumentText(path)).toEqual(await extractPdfDocumentText(GENERATED_TEXT_FIXTURE));
}

async function saveAsThroughMenu(page: Page, destination: string) {
    await clickFoundAsUser(page, () => document.querySelector<HTMLButtonElement>('.save-split-trigger'), null, {
        description: 'Save options',
    });
    await clickFoundAsUser(
        page,
        () =>
            Array.from(document.querySelectorAll<HTMLButtonElement>('.save-split-menu [data-slot="item"]')).find((button) =>
                button.textContent?.trim().startsWith('Save As'),
            ),
        null,
        { description: 'Save As' },
    );
    await expect.poll(() => existsSync(destination), { timeout: SAVE_TIMEOUT_MS }).toBe(true);
    await waitForWorkspaceToolbarIdle(page, { timeoutMs: SAVE_TIMEOUT_MS });
}

async function waitForVisibleSidebarNoteText(page: Page, text: string) {
    await openAnnotationsTab(page, 30_000);
    await page.waitForFunction(
        (expectedText: string) =>
            Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active .notes-list .note-item')).some((item) => {
                const rect = item.getBoundingClientRect();
                return rect.width > 0 && rect.height > 0 && item.textContent?.includes(expectedText);
            }),
        { timeout: SAVE_TIMEOUT_MS },
        text,
    );
}

async function installReceiptProbe(page: Page, pauseCommit: boolean) {
    const installed = await page.evaluate((shouldPause) => {
        const probe: ISaveReceiptProbe = {
            barrierFinished: false,
            nativeProjectionEngaged: false,
            stagedArtifact: null,
        };
        const probeWindow = window as TSaveReceiptProbeWindow;
        probeWindow.__saveReceiptProbe = probe;
        let resumeCommit = () => {};
        const commitBarrier = shouldPause
            ? new Promise<void>((resolve) => {
                  resumeCommit = resolve;
              })
            : Promise.resolve();
        probeWindow.__resumeSaveReceiptCommit = () => resumeCommit();
        const barrier = async (stagedArtifact: ITypedStagedArtifact) => {
            probe.nativeProjectionEngaged = true;
            probe.stagedArtifact = stagedArtifact;
            await commitBarrier;
            probe.barrierFinished = true;
        };
        probeWindow.__stagedPdfNativeMutationCommitBarrierForAutomation = barrier;
        return probeWindow.__stagedPdfNativeMutationCommitBarrierForAutomation === barrier;
    }, pauseCommit);
    expect(installed).toBe(true);
}

async function waitForStagedArtifact(page: Page) {
    await page.waitForFunction(() => (window as TSaveReceiptProbeWindow).__saveReceiptProbe?.stagedArtifact !== null, {
        timeout: SAVE_TIMEOUT_MS,
    });
    const artifact = await page.evaluate(() => (window as TSaveReceiptProbeWindow).__saveReceiptProbe?.stagedArtifact ?? null);
    if (!artifact) {
        throw new Error('Native save did not expose a staged artifact to the receipt probe');
    }
    return artifact;
}

const execFileAsync = promisify(execFile);

function readSessionProcessTree(sessionName: string) {
    const info = getSessionInfo(sessionName);
    if (!info) {
        throw new Error(`Electron E2E session '${sessionName}' has no session metadata`);
    }
    const roots = [info.pid, ...(info.electronPid ? [info.electronPid] : [])];
    return [...new Set(roots.flatMap((pid) => [pid, ...collectDescendantPidsUnix(pid)]))];
}

// `lsof -t` exits 1 when no process holds any of the paths.
async function readOpenHandlePids(paths: readonly string[]) {
    try {
        const { stdout } = await execFileAsync('lsof', ['-t', '--', ...paths]);
        return stdout
            .split('\n')
            .map(Number)
            .filter((pid) => Number.isInteger(pid) && pid > 0);
    } catch (error) {
        const failure = error as {
            code?: number | string;
            stdout?: string;
        };
        if (Number(failure.code) === 1 && !failure.stdout?.trim()) {
            return [];
        }
        throw error;
    }
}

describe('Electron E2E - save pipeline diagnostics', () => {
    let session: IElectronE2ESession | null = null;

    afterEach(async () => {
        await session?.page
            .evaluate(() => {
                const probeWindow = window as TSaveReceiptProbeWindow;
                probeWindow.__resumeSaveReceiptCommit?.();
                delete probeWindow.__stagedPdfNativeMutationCommitBarrierForAutomation;
            })
            .catch(() => undefined);
        if (session) {
            await stopCommittedSurfaceSampler(session.page).catch(() => undefined);
        }
        if (session) {
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: SAVE_TIMEOUT_MS }).catch(() => undefined);
        }
        await session?.stop();
        session = null;
    });

    it(
        'keeps a note accepted during Save in the saved file or dirty for the next save',
        async () => {
            const source = await createMultiPageTextFixturePdf(`save-late-edit-${Date.now()}.pdf`, 1);
            session = await startElectronE2ESession(`e2e-save-late-edit-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [source],
                extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: source },
            });
            const page = session.page;
            await waitForOpenedPdf(page, source);
            await createStickyNoteWithPointer(
                page,
                'Captured note',
                {
                    x: 0.4,
                    y: 0.3,
                },
                1,
                { allowClearPointSearch: true },
            );
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await waitForSaveFrontierReady(page);
            await installReceiptProbe(page, true);
            await clickEnabledSaveButton(page);
            await waitForStagedArtifact(page);
            await createStickyNoteWithPointer(
                page,
                'Accepted later note',
                {
                    x: 0.6,
                    y: 0.4,
                },
                1,
                { allowClearPointSearch: true },
            );
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await page.evaluate(() => (window as TSaveReceiptProbeWindow).__resumeSaveReceiptCommit?.());
            await waitForWorkspaceToolbarIdle(page, { timeoutMs: SAVE_TIMEOUT_MS });
            await waitForViewerInteractive(page, SAVE_TIMEOUT_MS);
            await waitForVisibleMountedPdfCanvases(page, SAVE_TIMEOUT_MS);
            await expect.poll(() => page.$$eval('.pdf-annotation-editor-note', (notes) => notes.length)).toBe(2);
            // An edit accepted during Save may join that publication or remain
            // dirty; either way, the next saved file must retain both notes.
            if (await isSaveButtonEnabled(page)) {
                await waitForSaveFrontierReady(page);
                await saveFromWorkspace(page, source);
                await waitForWorkspaceToolbarIdle(page, { timeoutMs: SAVE_TIMEOUT_MS });
            }
            expect((await readPdfTextAnnotationRecords(source)).map((note) => note.contents).sort()).toEqual([
                'Accepted later note',
                'Captured note',
            ]);
            await page.waitForSelector('.editor-pane.is-active .tab.is-active.is-dirty', { hidden: true });
        },
        E2E_TIMEOUT_MS,
    );

    // chmod directory refusal exercises POSIX publication; the Windows file-lock
    // refusal remains covered by the Save As case below.
    it.runIf(process.platform !== 'win32')(
        'names a native save permission refusal and preserves the note for Save As',
        async () => {
            const fixture = await createMultiPageTextFixturePdf(`native-save-permission-${Date.now()}.pdf`, 1);
            const directory = join(dirname(fixture), `native-save-permission-${Date.now()}`);
            await mkdir(directory, { recursive: true });
            const source = join(directory, 'source.pdf');
            const destination = join(dirname(fixture), `native-save-permission-recovered-${Date.now()}.pdf`);
            await writeFile(source, await readFile(fixture));
            const originalBytes = await readFile(source);
            onTestFinished(() => chmod(directory, 0o755));
            session = await startElectronE2ESession(`e2e-native-save-permission-${Date.now()}`, {
                clean: true,
                extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: destination },
                initialOpenPaths: [source],
            });
            const { page } = session;
            await waitForOpenedPdf(page, source);
            const noteText = 'Accepted note retained after permission refusal';
            await createStickyNoteWithPointer(page, noteText, {
                x: 0.62,
                y: 0.3,
            });
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await waitForSaveFrontierReady(page);
            await chmod(directory, 0o555);
            await clickEnabledSaveButton(page);
            await page.waitForSelector('[aria-label="Last save failed"]', {
                visible: true,
                timeout: SAVE_TIMEOUT_MS,
            });
            await waitForWorkspaceToolbarIdle(page, { timeoutMs: SAVE_TIMEOUT_MS });
            await waitForVisibleSidebarNoteText(page, noteText);
            expect(await readFile(source)).toEqual(originalBytes);
            expect(await isSaveButtonEnabled(page)).toBe(true);
            const failureText = await page.$eval('.app-toast-failure:not([data-state="closed"])', (element) => element.textContent ?? '');
            expect(failureText).toContain('Could not save the file');
            expect(failureText).toContain(
                'EVB Viewer cannot write in the folder that holds this PDF, so it was not saved. Choose Save As to save your changes in another folder.',
            );
            // The refusal offers Save As itself, not only in its text.
            expect(
                await page.$$eval('.app-toast-failure:not([data-state="closed"]) button', (buttons) =>
                    buttons.map((button) => button.textContent?.trim()),
                ),
            ).toContain('Save As...');
            await clickFoundAsUser(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('.app-toast-failure button')).find(
                        (button) => button.textContent?.trim() === 'Copy details',
                    ),
                null,
                { description: 'Copy save failure details' },
            );
            const copied = await page.evaluate(() => navigator.clipboard.readText());
            expect(copied).toMatch(/EACCES|permission denied/iu);
            expect(copied).toContain('Error ID:');
            await saveAsThroughMenu(page, destination);
            expect((await readPdfTextAnnotationRecords(destination)).filter((note) => note.contents === noteText)).toHaveLength(1);
            expect(await readFile(source)).toEqual(originalBytes);
            await waitForVisibleSidebarNoteText(page, noteText);
            expect(await isSaveButtonEnabled(page)).toBe(false);
        },
        E2E_TIMEOUT_MS,
    );

    it.runIf(process.platform !== 'win32')(
        'renders unseen pages and saves edits after the open PDF moves out of its folder',
        async () => {
            const source = await createMultiPageTextFixturePdf(`move-open-${Date.now()}.pdf`, 32);
            const moved = createFixturePath(`moved-original-${Date.now()}.pdf`);
            const destination = createFixturePath(`moved-save-as-${Date.now()}.pdf`);
            const originalHash = await hashFile(source);
            session = await startElectronE2ESession(`e2e-move-open-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [source],
                extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: destination },
            });
            const { page } = session;
            await waitForOpenedPdf(page, source);
            await rename(source, moved);
            await goToPageViaToolbar(page, 32);
            await waitForVisibleMountedPdfCanvases(page);
            await clickVisibleToolbarButton(page, 'Zoom In');
            await waitForVisibleMountedPdfCanvases(page);
            await goToPageViaToolbar(page, 1);
            await waitForVisibleMountedPdfCanvases(page);

            const note = 'Edit after moving the open PDF';
            await createStickyNoteWithPointer(page, note, { x: 0.62, y: 0.3 });
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await waitForSaveFrontierReady(page);
            await saveAsThroughMenu(page, destination);
            expect(existsSync(source)).toBe(false);
            expect(await hashFile(moved)).toBe(originalHash);
            expect((await readPdfTextAnnotationRecords(destination)).filter((item) => item.contents === note)).toHaveLength(1);
            await clickAsUser(page, '.editor-pane.is-active .tab.is-active .tab-close');
            await openPdfInApp(page, destination);
            await waitForVisibleSidebarNoteText(page, note);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'refuses to overwrite a PDF another program replaced after changing one byte',
        async () => {
            const pdfPath = await createMultiPageTextFixturePdf(`save-external-replace-${Date.now()}.pdf`, 2);
            const destination = createFixturePath(`save-external-replace-saved-as-${Date.now()}.pdf`);
            session = await startElectronE2ESession(`e2e-save-external-replace-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
                extraEnv: { EVB_E2E_SAVE_DIALOG_PATH: destination },
            });
            const { page } = session;
            await waitForOpenedPdf(page, pdfPath);
            await openAnnotationsTab(page, 30_000);
            const text = `Unsaved edit ${Date.now()}`;
            await createFreeTextAnnotationWithPointer(page, text, {
                x: 0.4,
                y: 0.3,
            });
            await waitForSaveFrontierReady(page);

            // Another program edits the same document and saves it the way editors
            // usually do: write a sibling, then rename it into place.
            const externalBytes = Buffer.from(await readFile(pdfPath));
            const binaryCommentStart = externalBytes.indexOf(Buffer.from([0x25, 0x81]));
            if (binaryCommentStart < 0) {
                throw new Error('The PDF fixture has no binary comment byte to change');
            }
            const originalCommentByte = externalBytes[binaryCommentStart + 1];
            if (originalCommentByte === undefined) {
                throw new Error('The PDF binary comment is incomplete');
            }
            externalBytes[binaryCommentStart + 1] = originalCommentByte ^ 1;
            const stagedExternalPath = `${pdfPath}.external`;
            await writeFile(stagedExternalPath, externalBytes);
            await rename(stagedExternalPath, pdfPath);

            const baselineEventId = await getLatestAutomationEventId(page);
            await clickEnabledSaveButton(page);

            // The user is told the save did not happen, the other program's file
            // survives byte for byte, and the edit is still waiting to be saved.
            await page.waitForFunction(
                () =>
                    Array.from(document.querySelectorAll('[role="status"], [role="alert"]')).some((notification) =>
                        notification.textContent?.includes('Could not save the file'),
                    ),
                { timeout: SAVE_TIMEOUT_MS },
            );
            await page.waitForSelector('[aria-label="Last save failed"]', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            });
            await waitForWorkspaceToolbarIdle(page, { timeoutMs: SAVE_TIMEOUT_MS });
            const failureText = await page.$eval('.app-toast-failure:not([data-state="closed"])', (element) => element.textContent ?? '');
            expect(failureText).toContain(
                'The file changed on disk since you opened it. Your changes are kept. Use Save As to keep both versions.',
            );
            await expect(readFile(pdfPath)).resolves.toEqual(externalBytes);
            expect(
                await waitForAutomationEvent(page, 'save-committed', {
                    afterEventId: baselineEventId,
                    path: pdfPath,
                    timeoutMs: 1_000,
                }).catch(() => null),
            ).toBeNull();
            expect(await isSaveButtonEnabled(page)).toBe(true);
            await clickFoundAsUser(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLElement>('.app-toast-failure:not([data-state="closed"]) button')).find(
                        (button) => button.textContent?.trim().startsWith('Save As'),
                    ),
                null,
                { description: 'changed-original failure Save As' },
            );
            await expect.poll(() => existsSync(destination), { timeout: SAVE_TIMEOUT_MS }).toBe(true);
            await waitForWorkspaceToolbarIdle(page, { timeoutMs: SAVE_TIMEOUT_MS });
            expect((await readPdfTextAnnotationRecords(destination)).some((annotation) => annotation.contents === text)).toBe(true);
            await expect(readFile(pdfPath)).resolves.toEqual(externalBytes);
            await expect.poll(() => isSaveButtonEnabled(page), { timeout: SAVE_TIMEOUT_MS }).toBe(false);
        },
        E2E_TIMEOUT_MS,
    );

    it.each(DAMAGED_XREF_CASES.slice(0, 1))(
        'damaged xref admission: saves a typed sticky note into a PDF with %s',
        async (_damage, damage) => {
            const pdfPath = createFixturePath(`save-damaged-xref-new-note-${Date.now()}.pdf`);
            await writeFile(pdfPath, await damage(await readFile(GENERATED_TEXT_FIXTURE)));
            const damagedHash = await hashFile(pdfPath);
            const noteText = `Damaged xref note ${Date.now()}`;
            session = await startElectronE2ESession(`e2e-save-damaged-xref-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: SAVE_TIMEOUT_MS });
            // Opening alone writes nothing and leaves nothing to save.
            expect(await isSaveButtonEnabled(session.page)).toBe(false);
            expect(await hashFile(pdfPath)).toBe(damagedHash);

            await createStickyNoteWithPointer(session.page, noteText, {
                x: 0.62,
                y: 0.3,
            });
            await clickLatestVisibleNoteWindowClose(session.page);
            await waitForNoOpenNoteWindows(session.page);
            await waitForSaveFrontierReady(session.page);
            expect(await clickSaveAndAwaitOutcome(session.page, pdfPath)).toBe('saved');

            await expectSavedPdfKeepsGeneratedText(pdfPath);
            const savedNotes = (await readPdfTextAnnotationRecords(pdfPath)).filter((note) => note.contents === noteText);
            expect(savedNotes).toEqual([expect.objectContaining({ subtype: '/Text' })]);
            expect(savedNotes[0]?.popup).not.toBeNull();

            await session.stop();
            session = await startElectronE2ESession(`e2e-save-damaged-xref-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await waitForVisibleSidebarNoteText(session.page, noteText);
        },
        E2E_TIMEOUT_MS,
    );

    it.runIf(process.platform !== 'win32')(
        'leaves no process, handle, or partial write behind when the app is stopped hard mid-save',
        async () => {
            const pdfPath = await createMultiPageTextFixturePdf(`save-interrupt-residue-${Date.now()}.pdf`, 1);
            const beforeHash = await hashFile(pdfPath);
            session = await startElectronE2ESession(`e2e-save-interrupt-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await installReceiptProbe(session.page, true);
            await createDirtyStickyNote(session.page);

            // The commit barrier holds the save with its staged artifact and
            // lease live, which is the state a hard stop must not leak.
            const savePromise = callWorkspaceCommand<boolean>(session.page, 'handleSave').then(
                (value) => ({
                    error: null,
                    value,
                }),
                (error: unknown) => ({
                    error,
                    value: null,
                }),
            );
            const stagedArtifact = await waitForStagedArtifact(session.page);
            expect(existsSync(stagedArtifact.path)).toBe(true);
            const processTree = readSessionProcessTree(session.name);
            expect(processTree.length).toBeGreaterThan(1);

            const interrupted = session;
            session = null;
            await interrupted.browser.disconnect();
            await interrupted.stop({ crashElectronBeforeStop: true });
            const saveOutcome = await savePromise;

            const survivors = processTree.filter(isProcessAlive);
            const sessionOwned = findSessionOwnedElectronPids({
                kind: 'electron',
                sessionName: interrupted.name,
            });
            const openHandles = await readOpenHandlePids([pdfPath, stagedArtifact.path]);
            const afterHash = await hashFile(pdfPath);
            const diagnostics = JSON.stringify(
                {
                    afterHash,
                    beforeHash,
                    openHandles,
                    processTree,
                    saveOutcome: saveOutcome.error instanceof Error ? getErrorMessage(saveOutcome.error) : saveOutcome,
                    sessionOwned,
                    stagedArtifactPath: stagedArtifact.path,
                    stagedArtifactRemains: existsSync(stagedArtifact.path),
                    survivors,
                },
                null,
                2,
            );
            expect(survivors, diagnostics).toEqual([]);
            expect(sessionOwned, diagnostics).toEqual([]);
            expect(openHandles, diagnostics).toEqual([]);
            expect(afterHash, diagnostics).toBe(beforeHash);

            session = await startElectronE2ESession(`e2e-save-interrupt-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            expect((await readPdfAnnotationSummary(pdfPath)).bySubtype.Text ?? 0).toBe(0);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'invalidates a same-size drifted staged artifact before commit',
        async () => {
            const pdfPath = await createMultiPageTextFixturePdf(`save-receipt-drift-${Date.now()}.pdf`, 1);
            const beforeHash = await hashFile(pdfPath);
            session = await startElectronE2ESession(`e2e-save-receipt-drift-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await installReceiptProbe(session.page, true);
            await createDirtyStickyNote(session.page);

            await clickEnabledSaveButton(session.page);
            let receiptProbeError: unknown = null;
            try {
                const stagedArtifact = await waitForStagedArtifact(session.page);
                const handle = await open(stagedArtifact.path, 'r+');
                try {
                    const byte = Buffer.alloc(1);
                    await handle.read(byte, 0, 1, 8);
                    byte[0] = (byte[0] ?? 0) ^ 1;
                    await handle.write(byte, 0, 1, 8);
                    await handle.sync();
                } finally {
                    await handle.close();
                }
            } catch (error) {
                receiptProbeError = error;
            }
            await session.page.evaluate(() => (window as TSaveReceiptProbeWindow).__resumeSaveReceiptCommit?.());
            if (receiptProbeError) {
                throw receiptProbeError;
            }
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: SAVE_TIMEOUT_MS });
            await session.page.waitForSelector('[aria-label="Last save failed"]', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            });
            const probe = await session.page.evaluate(() => (window as TSaveReceiptProbeWindow).__saveReceiptProbe ?? null);
            expect(probe?.nativeProjectionEngaged).toBe(true);
            expect(probe?.barrierFinished).toBe(true);
            expect(probe?.stagedArtifact).toMatchObject({
                artifactKind: 'pdf',
                receiptVersion: 2,
            });
            expect(await hashFile(pdfPath)).toBe(beforeHash);
        },
        E2E_TIMEOUT_MS,
    );
});
