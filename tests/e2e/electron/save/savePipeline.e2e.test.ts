import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {clickAsUser, clickFoundAsUser, activateMenuItemAsUser} from '@tests/e2e/electron/helpers/userInput';
import {existsSync, watch} from 'node:fs';
import {decode as decodePng} from 'fast-png';
import {chmod, mkdir, open, readFile, rm, rename, writeFile} from 'node:fs/promises';
import {basename, dirname, join} from 'node:path';
import {promisify} from 'node:util';
import {pathToFileURL} from 'node:url';
import {afterEach, describe, expect, it, onTestFinished} from 'vitest';
import {PDFDocument, rgb, PDFHexString, PDFName, PDFString} from 'pdf-lib';
import type {Page} from 'puppeteer-core';
import type {ITypedStagedArtifact} from '@contracts/stagedArtifacts';
import {requireDocumentRef, type TDocumentRef} from '@contracts/documentRef';
import {findSessionOwnedElectronPids} from '@scripts/electron-run/electronRunProcessIdentity';
import {collectDescendantPidsUnix, isProcessAlive} from '@scripts/electron-run/electronRunProcessTree';
import {getSessionInfo} from '@scripts/electron-run/electronRunSessionArtifacts';
import {
    createFixturePath,
    createMultiPageTextFixturePdf,
    createScannedTextFixturePdf,
    createPasswordProtectedFixturePdf,
    readPdfAnnotationDetails,
    readPdfHasEncryptDictionary,
    readPdfAnnotationSummary,
    readPdfPageSnapshots,
    readPdfTextAnnotationRecords,
} from '@tests/e2e/electron/helpers/fixtures';
import {startElectronE2ESession, type IElectronE2ESession} from '@tests/e2e/electron/helpers/startElectronE2ESession';
import {
    openAnnotationsTab,
    clickVisibleToolbarButton,
    triggerOpenPathInApp,
    waitForPdfLoaded,
    waitForViewerInteractive,
    goToPageViaToolbar,
} from '@tests/e2e/electron/helpers/viewerCore';
import {
    clickLatestVisibleNoteWindowClose,
    clickVisibleAnnotationControl,
    createCanonicalTextBoxWithPointer,
    createFreeTextAnnotationWithPointer,
    createStickyNoteWithPointer,
    selectAllFocusedAnnotationText,
    waitForNoOpenNoteWindows,
} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    assertOcrPdfSemanticOutput,
    consumeOcrResultIntoActiveWorkspace,
    getActiveWorkspaceWorkingCopyPath,
    readDocumentBytes,
    runOcrSearchablePdf,
} from '@tests/e2e/electron/helpers/electronApiHelpers';
import {waitForAnimationFrames, waitForVisibleMountedPdfCanvases} from '@tests/e2e/electron/helpers/viewerVirtualizationContract';
import {
    installCommittedSurfaceSampler,
    markCommittedSurfaceInteractionCheckpoint,
    stopCommittedSurfaceSampler,
} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import {
    callWorkspaceCommand,
    getLatestAutomationEventId,
    getWorkspaceToolbarSnapshot,
    readWorkspaceStateValues,
    requireWorkspaceCommand,
    waitForAutomationEvent,
    waitForSaveFrontierReady,
    waitForWorkspaceToolbarIdle,
    waitForWorkspaceToolbarSnapshot,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import {activatePaneByTab, splitActiveTabFromTabMenu} from '@tests/e2e/electron/helpers/workspaceTabs';
import {waitForViewportQuiet} from '@tests/e2e/electron/helpers/viewportPageObservation';
import {getErrorMessage} from '@contracts/getErrorMessage';
import {electronUserDataPath} from '@scripts/electron-run/electronRunSessionPaths';
import {extractTextWithPdfjs} from '@electron/features/search/pdfjsPageTexts';
import {runDesktopQpdfWasm} from '@electron/native-tools/qpdfWasmWorkerClient';

const E2E_TIMEOUT_MS = 180_000;
const SAVE_TIMEOUT_MS = 60_000;
const COMMITTED_FIRST_PAGE_CANVAS_SELECTOR = [
    '.editor-pane.is-active #pdf-viewer',
    '.page_container[data-page="1"].page_container--rendered',
    '.page_canvas__render-layer canvas',
].join(' ');

interface ISaveReceiptProbe {
    barrierFinished: boolean;
    nativeProjectionEngaged: boolean;
    stagedArtifact: ITypedStagedArtifact | null;
}

interface IPdfSourceStateSnapshot {
    hasInMemoryData: boolean;
    reloadKind: 'blob' | 'none' | 'path';
    reloadPath: string | null;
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

interface ISettingsSnapshot {
    authorName?: string;
    clientDiagnosticsPreference?: 'unknown' | 'denied' | 'granted';
    suppressUnencryptedSaveNotice?: boolean;
}

interface ISettingsApi {
    get?: () => Promise<ISettingsSnapshot>;
}
type ISettingsProbeWindow = Window & {electronAPI?: {settings?: ISettingsApi}};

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

async function openPasswordProtectedPdf(page: Page, path: string) {
    await triggerOpenPathInApp(page, path, SAVE_TIMEOUT_MS);
    await page.waitForSelector('input[type="password"]', {
        timeout: SAVE_TIMEOUT_MS,
        visible: true,
    });
    await page.type('input[type="password"]', 'frame-secret');
    await page.keyboard.press('Enter');
    await waitForOpenedPdf(page, path);
}

async function saveWithUnencryptedNoticeChoice(page: Page, choice: 'cancel' | 'continue' | 'continue-and-suppress') {
    const savePromise = callWorkspaceCommand<boolean>(page, 'handleSave');
    // The previous request's dialog stays visible while it closes, so only an
    // open dialog belongs to this save.
    const dialog = '.unencrypted-save-dialog[data-state="open"]';
    await page.waitForSelector(dialog, {
        timeout: SAVE_TIMEOUT_MS,
        visible: true,
    });
    if (choice === 'continue-and-suppress') {
        const dontShowAgain = `${dialog} [data-testid="unencrypted-save-dont-show-again"]`;
        await clickAsUser(page, dontShowAgain);
        await page.waitForSelector(`${dontShowAgain}[aria-checked="true"]`, {
            timeout: SAVE_TIMEOUT_MS,
            visible: true,
        });
    }
    await clickAsUser(
        page,
        choice === 'cancel' ? `${dialog} [data-testid="unencrypted-save-cancel"]` : `${dialog} [data-testid="unencrypted-save-continue"]`,
    );
    return savePromise;
}

async function waitForPersistedAuthor(page: Page, author: string) {
    await page.waitForFunction(
        (expectedAuthor) => {
            const settings = (window as ISettingsProbeWindow).electronAPI?.settings;
            return settings?.get?.().then((value) => value.authorName === expectedAuthor) ?? false;
        },
        {timeout: SAVE_TIMEOUT_MS},
        author,
    );
}

async function createDirtyStickyNote(page: Page) {
    await openAnnotationsTab(page, 30_000);
    const created = await callWorkspaceCommand<boolean>(page, 'commentAtPoint', [1, 0.72, 0.24, {preferTextAnchor: false}]);
    expect(created).toEqual({
        called: true,
        value: true,
    });
    await page.keyboard.press('Escape');
    await waitForWorkspaceToolbarIdle(page, {timeoutMs: 20_000});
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
    const document = await PDFDocument.load(source, {updateMetadata: false});
    const pdf = Buffer.from(await document.save({useObjectStreams: false}));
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
const NAMED_FOREIGN_NOTE_NAME = 'damaged-xref-named-note';
const NAMED_FOREIGN_NOTE_TEXT = 'Named foreign note';
const UNNAMED_FOREIGN_NOTE_TEXT = 'Unnamed foreign note';

async function createGeneratedTextPdfWithForeignNotes() {
    const document = await PDFDocument.load(await readFile(GENERATED_TEXT_FIXTURE), {updateMetadata: false});
    const page = document.getPage(0);
    const {context} = document;
    const note = (rect: number[], contents: string, name?: string) =>
        context.register(
            context.obj({
                Type: PDFName.of('Annot'),
                Subtype: PDFName.of('Text'),
                Rect: rect,
                Contents: PDFHexString.fromText(contents),
                ...(name === undefined ? {} : {NM: PDFHexString.fromText(name)}),
                T: PDFHexString.fromText('Foreign author'),
                P: page.ref,
            }),
        );
    const {height, width} = page.getSize();
    page.node.set(
        PDFName.of('Annots'),
        context.obj([
            note([width * 0.55, height * 0.8, width * 0.55 + 24, height * 0.8 + 24], NAMED_FOREIGN_NOTE_TEXT, NAMED_FOREIGN_NOTE_NAME),
            note([width * 0.75, height * 0.8, width * 0.75 + 24, height * 0.8 + 24], UNNAMED_FOREIGN_NOTE_TEXT),
        ]),
    );
    return Buffer.from(await document.save({useObjectStreams: false}));
}

// The saved file must be structurally clean, not merely recoverable, and carry
// every page's original text.
async function expectSavedPdfKeepsGeneratedText(path: string) {
    await runDesktopQpdfWasm({command: 'check', inputPath: path}, {commandLabel: 'qpdf(e2e-save-pipeline-check)'});
    expect(await extractTextWithPdfjs(path)).toEqual(await extractTextWithPdfjs(GENERATED_TEXT_FIXTURE));
}

async function waitForVisibleSidebarNoteText(page: Page, text: string) {
    await openAnnotationsTab(page, 30_000);
    await page.waitForFunction(
        (expectedText: string) =>
            Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active .notes-list .note-item')).some((item) => {
                const rect = item.getBoundingClientRect();
                return rect.width > 0 && rect.height > 0 && item.textContent?.includes(expectedText);
            }),
        {timeout: SAVE_TIMEOUT_MS},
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

async function captureCommittedCanvasForSaveContinuity(page: Page) {
    await waitForVisibleMountedPdfCanvases(page, SAVE_TIMEOUT_MS);
    await page.waitForFunction(
        (selector) => {
            const canvas = document.querySelector<HTMLCanvasElement>(selector);
            return Boolean(canvas && canvas.width > 0 && canvas.height > 0);
        },
        {timeout: SAVE_TIMEOUT_MS},
        COMMITTED_FIRST_PAGE_CANVAS_SELECTOR,
    );
    return page.evaluate((selector) => {
        const canvas = document.querySelector<HTMLCanvasElement>(selector);
        const pageContainer = canvas?.closest<HTMLElement>('.page_container');
        if (!pageContainer || !canvas || canvas.width <= 0 || canvas.height <= 0) {
            throw new Error('No committed PDF canvas was available before save');
        }
        const snapshot: ICommittedCanvasContinuitySnapshot = {
            canvasClassName: canvas.className,
            height: canvas.height,
            pageContainerClassName: pageContainer.className,
            width: canvas.width,
        };
        (window as TSaveReceiptProbeWindow).__committedCanvasContinuitySnapshot = snapshot;
        return {
            canvasClassName: snapshot.canvasClassName,
            height: snapshot.height,
            pageContainerClassName: snapshot.pageContainerClassName,
            rendered: pageContainer.classList.contains('page_container--rendered'),
            width: snapshot.width,
        };
    }, COMMITTED_FIRST_PAGE_CANVAS_SELECTOR);
}

function expectVisiblePdfPagesStayedPainted(trace: Awaited<ReturnType<typeof stopCommittedSurfaceSampler>>) {
    expect(trace.errors ?? []).toEqual([]);
    expect(trace.frames.length).toBeGreaterThan(0);
    expect(trace.frames.some((frame) => frame.interactionCheckpoint === 'save-committed')).toBe(true);
    const failures = trace.frames.flatMap((frame) => {
        const visiblePages = frame.visiblePdfPageVisuals ?? [];
        const stayedPainted =
            !['blank', 'loader'].includes(frame.kind) &&
            frame.outOfFrameSkeletonCount === 0 &&
            visiblePages.length > 0 &&
            visiblePages.every(
                (pageVisual) => !pageVisual.skeletonVisible && pageVisual.canonicalCanvasVisible && pageVisual.canonicalCanvasNonblank,
            );
        return stayedPainted
            ? []
            : [
                  {
                      elapsedMs: frame.elapsedMs,
                      frame: frame.frame,
                      kind: frame.kind,
                      visiblePages,
                  },
              ];
    });
    expect(failures).toEqual([]);
}

async function stopSaveVisualContinuitySampler(page: Page) {
    await markCommittedSurfaceInteractionCheckpoint(page, 'save-committed');
    await waitForAnimationFrames(page, 2);
    return stopCommittedSurfaceSampler(page);
}

async function expectCommittedCanvasSurvivedSave(page: Page) {
    await waitForVisibleMountedPdfCanvases(page, SAVE_TIMEOUT_MS);
    await page.waitForFunction(
        (selector) => {
            const canvas = document.querySelector<HTMLCanvasElement>(selector);
            return Boolean(canvas && canvas.width > 0 && canvas.height > 0);
        },
        {timeout: SAVE_TIMEOUT_MS},
        COMMITTED_FIRST_PAGE_CANVAS_SELECTOR,
    );
    const continuity = await page.evaluate((selector) => {
        const snapshot = (window as TSaveReceiptProbeWindow).__committedCanvasContinuitySnapshot;
        if (!snapshot) {
            throw new Error('No committed PDF canvas continuity snapshot was captured before save');
        }
        const canvas = document.querySelector<HTMLCanvasElement>(selector);
        const pageContainer = canvas?.closest<HTMLElement>('.page_container');
        if (!pageContainer || !canvas) {
            throw new Error('No committed PDF canvas was available after save');
        }
        return {
            height: canvas.height,
            rendered: pageContainer.classList.contains('page_container--rendered'),
            sameCanvasClassName: canvas.className === snapshot.canvasClassName,
            sameHeight: canvas.height === snapshot.height,
            samePageContainerClassName: pageContainer.className === snapshot.pageContainerClassName,
            sameWidth: canvas.width === snapshot.width,
            width: canvas.width,
        };
    }, COMMITTED_FIRST_PAGE_CANVAS_SELECTOR);
    expect(continuity).toEqual({
        height: expect.any(Number),
        rendered: true,
        sameCanvasClassName: true,
        sameHeight: true,
        samePageContainerClassName: true,
        sameWidth: true,
        width: expect.any(Number),
    });
    expect(continuity.height).toBeGreaterThan(0);
    expect(continuity.width).toBeGreaterThan(0);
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
        const {stdout} = await execFileAsync('lsof', ['-t', '--', ...paths]);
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
            await waitForWorkspaceToolbarIdle(session.page, {timeoutMs: SAVE_TIMEOUT_MS}).catch(() => undefined);
        }
        await session?.stop();
        session = null;
    });

    it.each(['save', 'save-as'])(
        'keeps a note accepted during %s in the saved file or dirty for the next save',
        async (operation) => {
            const source = await createMultiPageTextFixturePdf(`save-late-edit-${operation}-${Date.now()}.pdf`, 1);
            session = await startElectronE2ESession(`e2e-save-late-edit-${operation}-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [source],
                extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: source},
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
                {allowClearPointSearch: true},
            );
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await waitForSaveFrontierReady(page);
            await installReceiptProbe(page, true);
            if (operation === 'save-as') {
                await clickAsUser(page, 'button[aria-label="Save options"]');
                await clickFoundAsUser(
                    page,
                    () =>
                        Array.from(document.querySelectorAll<HTMLButtonElement>('.save-split-item')).find((button) =>
                            button.textContent?.trim().startsWith('Save As'),
                        ),
                    null,
                    {description: 'Save As'},
                );
            } else {
                await clickEnabledSaveButton(page);
            }
            await waitForStagedArtifact(page);
            await createStickyNoteWithPointer(
                page,
                'Accepted later note',
                {
                    x: 0.6,
                    y: 0.4,
                },
                1,
                {allowClearPointSearch: true},
            );
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await page.evaluate(() => (window as TSaveReceiptProbeWindow).__resumeSaveReceiptCommit?.());
            await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});
            await waitForViewerInteractive(page, SAVE_TIMEOUT_MS);
            await waitForVisibleMountedPdfCanvases(page, SAVE_TIMEOUT_MS);
            await expect.poll(() => page.$$eval('.pdf-annotation-editor-note', (notes) => notes.length)).toBe(2);
            // An edit accepted during Save may join that publication or remain
            // dirty; either way, the next saved file must retain both notes.
            if (await isSaveButtonEnabled(page)) {
                await waitForSaveFrontierReady(page);
                await saveFromWorkspace(page, source);
                await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});
            }
            expect((await readPdfTextAnnotationRecords(source)).map((note) => note.contents).sort()).toEqual([
                'Accepted later note',
                'Captured note',
            ]);
            await page.waitForSelector('.editor-pane.is-active .tab.is-active.is-dirty', {hidden: true});
        },
        E2E_TIMEOUT_MS,
    );

    // #1598 K: the Save that the dirty prompt starts commits A's own revision
    // while B's open holds the tab. That Save stays A's: it completes, and B opens.
    it.each(['Save changes', 'Discard changes', 'Cancel'])(
        'opens another PDF into a dirty tab after the dirty prompt answers %s',
        async (decision) => {
            const stamp = Date.now();
            const slug = decision.split(' ')[0]!.toLowerCase();
            const pathA = await createMultiPageTextFixturePdf(`switch-dirty-${slug}-a-${stamp}.pdf`, 1);
            const pathB = await createMultiPageTextFixturePdf(`switch-dirty-${slug}-b-${stamp}.pdf`, 2);
            const originalA = await readFile(pathA);
            session = await startElectronE2ESession(`e2e-switch-dirty-${slug}-${stamp}`, {
                clean: true,
                initialOpenPaths: [pathA],
            });
            const page = session.page;
            await waitForOpenedPdf(page, pathA);
            const edit = `SWITCH-${slug}-${stamp}`;
            await createCanonicalTextBoxWithPointer(
                page,
                edit,
                {
                    x: 0.3,
                    y: 0.3,
                },
                1,
            );
            await page.waitForSelector('.editor-pane.is-active .tab.is-active.is-dirty');
            await waitForSaveFrontierReady(page);
            await page.evaluate(() => {
                const shown: string[] = [];
                Reflect.set(window, '__switchFailureNotices', shown);
                new MutationObserver(() => {
                    for (const toast of document.querySelectorAll('.app-toast-failure')) {
                        const text = toast.textContent?.replace(/\s+/gu, ' ').trim() ?? '';
                        if (text && !shown.includes(text)) {
                            shown.push(text);
                        }
                    }
                }).observe(document.body, {
                    childList: true,
                    subtree: true,
                    characterData: true,
                });
            });

            // The workspace's own open replaces A in its tab; the shell's routed
            // open would give B another tab instead.
            await page.evaluate(async (path: TDocumentRef) => {
                await window.__allowRendererFileOpenForAutomation?.(path);
            }, requireDocumentRef(pathB));
            const opening = requireWorkspaceCommand<boolean>(page, 'handleOpenFileDirectWithPersist', [pathB]);
            await page.waitForSelector('[role="dialog"]', {visible: true});
            await clickFoundAsUser(
                page,
                (label: string) =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')).find(
                        (button) => button.textContent?.trim() === label,
                    ),
                decision,
                {description: decision},
            );
            const opened = await opening;
            await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});

            const savedEdits = (await readPdfTextAnnotationRecords(pathA)).map((record) => record.contents);
            if (decision === 'Save changes') {
                expect(savedEdits, 'A on disk holds the text box').toContain(edit);
            } else {
                expect((await readFile(pathA)).equals(originalA), 'A on disk is unchanged').toBe(true);
            }
            expect(await page.evaluate(() => Reflect.get(window, '__switchFailureNotices') as string[]), 'no failure is reported').toEqual(
                [],
            );
            expect(opened).toBe(decision !== 'Cancel');
            const activeTab = () =>
                page.$eval('.editor-pane.is-active .tab.is-active', (tab) => ({
                    label: tab.querySelector('.tab-label')?.textContent?.trim() ?? null,
                    dirty: tab.classList.contains('is-dirty'),
                }));
            if (decision === 'Cancel') {
                expect(await activeTab()).toEqual({
                    label: basename(pathA),
                    dirty: true,
                });
                await page.waitForFunction(
                    (text: string) =>
                        Array.from(document.querySelectorAll('.editor-pane.is-active [data-annotation-kind="text-box"]')).some((box) =>
                            box.textContent?.includes(text),
                        ),
                    {timeout: SAVE_TIMEOUT_MS},
                    edit,
                );
            } else {
                await waitForOpenedPdf(page, pathB);
                expect(await activeTab()).toEqual({
                    label: basename(pathB),
                    dirty: false,
                });
                await page.waitForSelector('.editor-pane.is-active .page_container[data-page="2"]');
            }
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'keeps each reading point when Save As reloads a linked split or single view',
        async () => {
            const drifts: Array<{
                pageBefore: number;
                pageAfter: number;
                dx: number;
                dy: number;
                widthDrift: number;
                painted: boolean;
            }> = [];
            // Reading points come from painted page rectangles, independently of
            // the toolbar page indicator and the viewer's retained state.
            const readPoints = () =>
                Array.from(document.querySelectorAll<HTMLElement>('.editor-pane')).map((pane) => {
                    const viewport = pane.querySelector<HTMLElement>('.workspace-host [data-document-viewer-chassis-viewport]');
                    if (!viewport) {
                        throw new Error('The visible pane has no viewport');
                    }
                    const box = viewport.getBoundingClientRect();
                    const x = box.left + viewport.clientLeft + viewport.clientWidth / 2;
                    const y = box.top + viewport.clientTop + viewport.clientHeight / 2;
                    const element = Array.from(viewport.querySelectorAll<HTMLElement>('.page_container[data-page]')).find((element) => {
                        const rect = element.getBoundingClientRect();
                        return rect.top <= y && rect.bottom > y && rect.left <= x && rect.right > x;
                    });
                    if (!element) {
                        throw new Error('No page covers the viewport centre');
                    }
                    const rect = element.getBoundingClientRect();
                    const canvas = element.querySelector<HTMLCanvasElement>('canvas');
                    return {
                        page: Number(element.dataset.page),
                        x: (x - rect.left) / rect.width,
                        y: (y - rect.top) / rect.height,
                        width: rect.width,
                        height: rect.height,
                        painted: Boolean(canvas?.width && element.classList.contains('page_container--rendered')),
                    };
                });
            for (const linked of [true, false]) {
                const stamp = Date.now();
                const source = await createMultiPageTextFixturePdf(`save-as-anchor-${stamp}.pdf`, 8);
                const destination = createFixturePath(`save-as-anchor-saved-${stamp}.pdf`);
                session = await startElectronE2ESession(`e2e-save-as-anchor-${stamp}`, {
                    clean: true,
                    initialOpenPaths: [source],
                    extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destination},
                });
                const {page} = session;
                await waitForOpenedPdf(page, source);
                if (linked) {
                    await splitActiveTabFromTabMenu(page, 'right');
                }
                const panes = await page.$$eval('.editor-pane', (elements) =>
                    elements.map((element) => (element as HTMLElement).dataset.editorPaneId!),
                );
                for (const [index, pane] of panes.entries()) {
                    await activatePaneByTab(page, pane);
                    await waitForViewerInteractive(page, SAVE_TIMEOUT_MS);
                    await clickAsUser(page, '#editor-global-toolbar-host .zoom-controls-display');
                    await clickAsUser(page, '.zoom-chip-custom-input', {count: 3});
                    await page.keyboard.type(index === 0 ? '100' : '140');
                    await page.keyboard.press('Enter');
                    await waitForViewportQuiet(page);
                    await goToPageViaToolbar(page, index === 0 ? 2 : 4);
                    await waitForViewportQuiet(page);
                    const box = await page.$eval('.editor-pane.is-active [data-document-viewer-chassis-viewport]', (element) =>
                        element.getBoundingClientRect().toJSON(),
                    );
                    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
                    await page.mouse.wheel({deltaY: 230});
                    await waitForViewportQuiet(page);
                }
                const before = await page.evaluate(readPoints);
                expect(before.every((point) => point.painted)).toBe(true);
                expect(before.map((point) => point.page)).toEqual(linked ? [2, 4] : [2]);
                await clickAsUser(page, 'button[aria-label="Save options"]');
                await clickFoundAsUser(
                    page,
                    () =>
                        Array.from(document.querySelectorAll<HTMLButtonElement>('.save-split-item')).find((button) =>
                            button.textContent?.trim().startsWith('Save As'),
                        ),
                    null,
                    {description: 'Save As with independent reading points'},
                );
                await page.waitForFunction(
                    (name: string) =>
                        Array.from(document.querySelectorAll('.tab-label')).every((element) => element.textContent?.trim() === name),
                    {timeout: SAVE_TIMEOUT_MS},
                    basename(destination),
                );
                await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});
                await waitForViewerInteractive(page, SAVE_TIMEOUT_MS);
                await waitForViewportQuiet(page);
                const after = await page.evaluate(readPoints);
                expect(after).toHaveLength(before.length);
                drifts.push(
                    ...before.map((point, index) => {
                        const saved = after[index]!;
                        return {
                            pageBefore: point.page,
                            pageAfter: saved.page,
                            dx: (saved.x - point.x) * saved.width,
                            dy: (saved.y - point.y) * saved.height,
                            widthDrift: saved.width - point.width,
                            painted: saved.painted,
                        };
                    }),
                );
                expect(await readPdfPageSnapshots(destination)).toHaveLength(8);
                await session.stop();
                session = null;
            }
            console.log('SAVE_AS_READING_POINT', JSON.stringify(drifts));
            expect(
                drifts.every(
                    (point) =>
                        point.painted &&
                        point.pageBefore === point.pageAfter &&
                        Math.abs(point.dx) <= 1 &&
                        Math.abs(point.dy) <= 1 &&
                        Math.abs(point.widthDrift) <= 1,
                ),
            ).toBe(true);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'warns once for encrypted saves, leaves Cancel untouched, and persists suppression',
        async () => {
            const cancelledPath = await createPasswordProtectedFixturePdf(`save-unencrypted-cancel-${Date.now()}.pdf`);
            const suppressedPath = await createPasswordProtectedFixturePdf(`save-unencrypted-suppressed-${Date.now()}.pdf`);
            const cancelledBeforeBytes = await readFile(cancelledPath);
            session = await startElectronE2ESession(`e2e-save-unencrypted-${Date.now()}`, {clean: true});
            await openPasswordProtectedPdf(session.page, cancelledPath);
            expect(await readPdfHasEncryptDictionary(cancelledPath)).toBe(true);

            await createDirtyStickyNote(session.page);
            const cancelledSave = saveWithUnencryptedNoticeChoice(session.page, 'cancel');
            await expect(cancelledSave).resolves.toEqual({
                called: true,
                value: false,
            });
            expect(await readFile(cancelledPath)).toEqual(cancelledBeforeBytes);
            expect(await readPdfHasEncryptDictionary(cancelledPath)).toBe(true);

            const continuedSave = saveWithUnencryptedNoticeChoice(session.page, 'continue-and-suppress');
            const continuedSaveResult = await continuedSave;
            expect(continuedSaveResult).toEqual({
                called: true,
                value: true,
            });
            await waitForAutomationEvent(session.page, 'save-committed', {
                path: cancelledPath,
                timeoutMs: SAVE_TIMEOUT_MS,
            });
            expect(await readPdfHasEncryptDictionary(cancelledPath)).toBe(false);
            await session.page.waitForFunction(
                async () => {
                    const settings = (window as ISettingsProbeWindow).electronAPI?.settings;
                    return (await settings?.get?.())?.suppressUnencryptedSaveNotice === true;
                },
                {timeout: SAVE_TIMEOUT_MS},
            );

            await openPasswordProtectedPdf(session.page, suppressedPath);
            await createDirtyStickyNote(session.page);
            const silentSave = callWorkspaceCommand<boolean>(session.page, 'handleSave');
            await expect(silentSave).resolves.toEqual({
                called: true,
                value: true,
            });
            await waitForAutomationEvent(session.page, 'save-committed', {
                path: suppressedPath,
                timeoutMs: SAVE_TIMEOUT_MS,
            });
            expect(await readPdfHasEncryptDictionary(suppressedPath)).toBe(false);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'writes Optimize As Copy to the chosen destination without changing the source',
        async () => {
            const stamp = Date.now();
            // A scan, which the default preset re-encodes smaller. Pages with real
            // text keep their content, so a text fixture would get no copy.
            const sourcePath = createFixturePath(`optimize-as-copy-source-${stamp}.pdf`);
            await writeFile(sourcePath, await readFile('landing/recorder/documents/noldeke-1880-raw-scan.pdf'));
            const destinationPath = createFixturePath(`optimize-as-copy-destination-${stamp}.pdf`);
            expect(existsSync(destinationPath)).toBe(false);
            const sourceBeforeBytes = await readFile(sourcePath);
            // The default preset re-encodes pages through the native combiner,
            // which E2E launches leave off unless enabled.
            session = await startElectronE2ESession(`e2e-optimize-as-copy-${stamp}`, {
                clean: true,
                extraEnv: {
                    EVB_E2E_SAVE_DIALOG_PATH: destinationPath,
                    EVB_PDF_IMAGE_COMBINE_ENABLE: '1',
                },
                initialOpenPaths: [sourcePath],
            });
            const {page} = session;
            await waitForOpenedPdf(page, sourcePath);

            await expect(callWorkspaceCommand<boolean>(page, 'handleOptimizePdfForInteraction')).resolves.toEqual({
                called: true,
                value: true,
            });
            await page.waitForSelector('[data-testid="optimize-pdf-dialog"]', {visible: true, timeout: SAVE_TIMEOUT_MS});
            await page.waitForFunction(
                () => {
                    const submit = document.querySelector<HTMLButtonElement>('[data-testid="optimize-pdf-submit"]');
                    return submit !== null && !submit.disabled;
                },
                {timeout: SAVE_TIMEOUT_MS},
            );
            await clickFoundAsUser(page, () => document.querySelector<HTMLElement>('[data-testid="optimize-pdf-submit"]'), null, {
                description: 'Optimize',
                timeoutMs: SAVE_TIMEOUT_MS,
            });
            await page.waitForSelector('[data-testid="optimize-pdf-ready"]', {visible: true, timeout: SAVE_TIMEOUT_MS});
            await clickFoundAsUser(page, () => document.querySelector<HTMLElement>('[data-testid="optimize-pdf-save-copy"]'), null, {
                description: 'Save Copy',
                timeoutMs: SAVE_TIMEOUT_MS,
            });
            const outcome = await Promise.race([
                page
                    .waitForFunction(
                        () =>
                            Array.from(document.querySelectorAll('[role="status"], [role="alert"]')).some((notification) =>
                                notification.textContent?.includes('Optimized PDF saved'),
                            ),
                        {timeout: SAVE_TIMEOUT_MS},
                    )
                    .then(() => 'optimized'),
                page
                    .waitForSelector('[aria-label="Last save failed"]', {
                        timeout: SAVE_TIMEOUT_MS,
                        visible: true,
                    })
                    .then(() =>
                        page
                            .$eval('.app-toast-failure:not([data-state="closed"])', (element) => `failed: ${element.textContent ?? ''}`)
                            .catch(() => 'failed'),
                    ),
            ]);
            expect(outcome).toBe('optimized');

            expect(await readPdfPageSnapshots(destinationPath)).toEqual(
                [1, 2, 3, 4].map((pageNumber) => ({
                    pageNumber,
                    rotation: 0,
                    textSnippet: '',
                })),
            );
            expect((await readFile(destinationPath)).length).toBeLessThan(sourceBeforeBytes.length);
            await expect(readFile(sourcePath)).resolves.toEqual(sourceBeforeBytes);

            // A fresh session opens the copy and paints its first two pages.
            await session.stop();
            session = await startElectronE2ESession(`e2e-optimize-as-copy-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [destinationPath],
            });
            await waitForOpenedPdf(session.page, destinationPath);
            expect(await getWorkspaceToolbarSnapshot(session.page)).toMatchObject({totalPages: 4});
            for (const pageNumber of [1, 2]) {
                if (pageNumber === 2) {
                    await clickVisibleToolbarButton(session.page, 'Next Page');
                    await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 2}, {timeoutMs: SAVE_TIMEOUT_MS});
                }
                const committedCanvasSelector = [
                    '.editor-pane.is-active #pdf-viewer',
                    `.page_container[data-page="${pageNumber}"].page_container--rendered`,
                    '.page_canvas__render-layer canvas',
                ].join(' ');
                await session.page.waitForFunction(
                    (selector) => {
                        const canvas = document.querySelector<HTMLCanvasElement>(selector);
                        const context =
                            canvas && canvas.width > 0 && canvas.height > 0 ? canvas.getContext('2d', {willReadFrequently: true}) : null;
                        if (!canvas || !context) {
                            return false;
                        }
                        const {data} = context.getImageData(0, 0, canvas.width, canvas.height);
                        for (let index = 0; index < data.length; index += 4) {
                            if ((data[index] ?? 255) < 128 && (data[index + 1] ?? 255) < 128 && (data[index + 2] ?? 255) < 128) {
                                return true;
                            }
                        }
                        return false;
                    },
                    {timeout: SAVE_TIMEOUT_MS},
                    committedCanvasSelector,
                );
            }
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
            await mkdir(directory, {recursive: true});
            const source = join(directory, 'source.pdf');
            const destination = join(dirname(fixture), `native-save-permission-recovered-${Date.now()}.pdf`);
            await writeFile(source, await readFile(fixture));
            const originalBytes = await readFile(source);
            onTestFinished(() => chmod(directory, 0o755));
            session = await startElectronE2ESession(`e2e-native-save-permission-${Date.now()}`, {
                clean: true,
                extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destination},
                initialOpenPaths: [source],
            });
            const {page} = session;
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
            await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});
            await waitForVisibleSidebarNoteText(page, noteText);
            expect(await readFile(source)).toEqual(originalBytes);
            expect(await isSaveButtonEnabled(page)).toBe(true);
            const failureText = await page.$eval('.app-toast-failure:not([data-state="closed"])', (element) => element.textContent ?? '');
            expect(failureText).toContain('Failed to save file');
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
                {description: 'Copy save failure details'},
            );
            const copied = await page.evaluate(() => navigator.clipboard.readText());
            expect(copied).toMatch(/EACCES|permission denied/iu);
            expect(copied).toContain('Error ID:');
            await clickFoundAsUser(page, () => document.querySelector<HTMLButtonElement>('.save-split-trigger'), null, {
                description: 'Save options',
            });
            await clickFoundAsUser(
                page,
                () =>
                    Array.from(document.querySelectorAll<HTMLButtonElement>('.save-split-item')).find((button) =>
                        button.textContent?.trim().startsWith('Save As'),
                    ),
                null,
                {description: 'Save As'},
            );
            await expect.poll(() => existsSync(destination), {timeout: SAVE_TIMEOUT_MS}).toBe(true);
            await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});
            expect((await readPdfTextAnnotationRecords(destination)).filter((note) => note.contents === noteText)).toHaveLength(1);
            expect(await readFile(source)).toEqual(originalBytes);
            await waitForVisibleSidebarNoteText(page, noteText);
            expect(await isSaveButtonEnabled(page)).toBe(false);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'reports a refused Save As once and leaves the open document unmarked',
        async () => {
            const sourcePath = await createMultiPageTextFixturePdf(`save-as-refused-source-${Date.now()}.pdf`, 2);
            const refusalDirectory = join(dirname(sourcePath), `save-as-refused-${Date.now()}`);
            const destinationPath = join(refusalDirectory, 'refused.pdf');
            await mkdir(refusalDirectory, {recursive: true});
            let heldFileReadyPath: string | null = null;
            let heldFileError: unknown = null;
            let heldFileDone: Promise<void> | null = null;
            const releaseHeldFile = async () => {
                if (heldFileReadyPath === null) {
                    return;
                }
                const readyPath = heldFileReadyPath;
                heldFileReadyPath = null;
                await writeFile(`${readyPath}.release`, 'release').catch(() => undefined);
                await heldFileDone;
                if (heldFileError) {
                    throw heldFileError;
                }
            };
            if (process.platform === 'win32') {
                const refusedBytes = await readFile(sourcePath);
                await writeFile(destinationPath, refusedBytes);
                const readyPath = join(refusalDirectory, 'refused.ready');
                heldFileReadyPath = readyPath;
                heldFileDone = execFileAsync(
                    'powershell.exe',
                    [
                        '-NoProfile',
                        '-NonInteractive',
                        '-ExecutionPolicy',
                        'Bypass',
                        '-File',
                        join(process.cwd(), 'tests', 'integration', 'native', 'hold-file-handle.ps1'),
                        '-Path',
                        destinationPath,
                        '-DurationSeconds',
                        '120',
                        '-ReadyFile',
                        readyPath,
                    ],
                    {windowsHide: true},
                ).then(
                    () => undefined,
                    (error) => {
                        heldFileError = error;
                    },
                );
                onTestFinished(releaseHeldFile);
                await expect.poll(() => existsSync(readyPath), {timeout: SAVE_TIMEOUT_MS}).toBe(true);
            } else {
                await chmod(refusalDirectory, 0o555);
                onTestFinished(() => chmod(refusalDirectory, 0o755).catch(() => undefined));
            }
            session = await startElectronE2ESession(`e2e-save-as-refused-${Date.now()}`, {
                clean: true,
                extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destinationPath},
                initialOpenPaths: [sourcePath],
            });
            await waitForOpenedPdf(session.page, sourcePath);

            // A notification can close before the command resolves, so every one
            // shown while Save As runs is recorded as it appears.
            await session.page.evaluate(() => {
                const shown: string[] = [];
                const seen = new WeakSet<Element>();
                const selector = '[role="status"], [role="alert"]';
                Reflect.set(window, '__refusedSaveAsNotifications', shown);
                new MutationObserver(() => {
                    for (const notification of document.querySelectorAll(selector)) {
                        // One notification nests several live regions; count the
                        // outermost element once, however often its text changes.
                        if (seen.has(notification) || notification.parentElement?.closest(selector)) {
                            continue;
                        }
                        const text = notification.textContent?.replace(/\s+/gu, ' ').trim() ?? '';
                        if (!text) {
                            continue;
                        }
                        seen.add(notification);
                        shown.push(text);
                    }
                }).observe(document.body, {
                    childList: true,
                    subtree: true,
                    characterData: true,
                });
            });
            await waitForWorkspaceToolbarIdle(session.page, {timeoutMs: SAVE_TIMEOUT_MS});
            const saveAsTriggerPoint = await session.page.evaluate(() => {
                const button = Array.from(document.querySelectorAll<HTMLButtonElement>('.save-split-trigger')).find((candidate) => {
                    const rect = candidate.getBoundingClientRect();
                    const style = window.getComputedStyle(candidate);
                    return (
                        !candidate.disabled &&
                        style.display !== 'none' &&
                        style.visibility !== 'hidden' &&
                        rect.width > 8 &&
                        rect.height > 8
                    );
                });
                if (!button) {
                    return null;
                }
                const rect = button.getBoundingClientRect();
                return {
                    x: rect.left + rect.width / 2,
                    y: rect.top + rect.height / 2,
                };
            });
            if (!saveAsTriggerPoint) {
                throw new Error('The visible Save options button is not enabled');
            }
            await session.page.mouse.click(saveAsTriggerPoint.x, saveAsTriggerPoint.y);
            await session.page.waitForSelector('.save-split-menu', {visible: true});
            const saveAsMenuItemPoint = await session.page.evaluate(() => {
                const item = Array.from(document.querySelectorAll<HTMLElement>('.save-split-item')).find((candidate) => {
                    const rect = candidate.getBoundingClientRect();
                    const style = window.getComputedStyle(candidate);
                    return (
                        candidate.textContent?.trim().startsWith('Save As') === true &&
                        !candidate.hasAttribute('disabled') &&
                        candidate.getAttribute('aria-disabled') !== 'true' &&
                        style.display !== 'none' &&
                        style.visibility !== 'hidden' &&
                        rect.width > 8 &&
                        rect.height > 8
                    );
                });
                if (!item) {
                    return null;
                }
                const rect = item.getBoundingClientRect();
                return {
                    x: rect.left + rect.width / 2,
                    y: rect.top + rect.height / 2,
                };
            });
            if (!saveAsMenuItemPoint) {
                throw new Error('The visible Save As menu item is not enabled');
            }
            await session.page.mouse.click(saveAsMenuItemPoint.x, saveAsMenuItemPoint.y);
            // The refusal is told once, as a save failure in the user's language
            // (contract I4). The document is still open and intact, so it must not
            // also carry the raw IPC text as an open failure (#837).
            await session.page.waitForFunction(
                () =>
                    (Reflect.get(window, '__refusedSaveAsNotifications') as string[]).some((text) => text.includes('Failed to save file')),
                {timeout: SAVE_TIMEOUT_MS},
            );
            await releaseHeldFile();
            await waitForWorkspaceToolbarIdle(session.page, {timeoutMs: SAVE_TIMEOUT_MS});
            expect(
                (await session.page.evaluate(() => Reflect.get(window, '__refusedSaveAsNotifications') as string[])).filter((text) =>
                    text.includes('Failed to save file'),
                ),
            ).toHaveLength(1);
            expect(
                await session.page.evaluate(() =>
                    document.querySelector('.app-toast-failure:not([data-state="closed"])')?.textContent?.includes('Failed to open file')
                        ? 'open failure'
                        : null,
                ),
            ).toBeNull();
            expect(existsSync(destinationPath)).toBe(process.platform === 'win32');
            if (process.platform === 'win32') {
                await expect(readFile(destinationPath)).resolves.toEqual(await readFile(sourcePath));
            }
        },
        E2E_TIMEOUT_MS,
    );

    it.each([1, 2, 3])('keeps every file from overlapping desktop exports started through the real Export dialog: run %i', async () => {
        const exportRoot = createFixturePath(`overlapping-exports-${Date.now()}`);
        await mkdir(exportRoot, {recursive: true});
        const template = join(exportRoot, 'book.png');
        const hook = join(exportRoot, 'hold-rendered-page.cjs');
        const sessions: IElectronE2ESession[] = [];
        await writeFile(
            hook,
            `
const fs = require('node:fs/promises');
const {watch, writeFileSync} = require('node:fs');
const {join} = require('node:path');
const {syncBuiltinESMExports} = require('node:module');
writeFileSync(join(${JSON.stringify(exportRoot)}, process.env.EVB_TEST_EXPORT_ROLE + '.' + process.type + '.loaded'), 'loaded');
const move = fs.rename;
let held = false;
fs.rename = async (source, target) => {
    const result = await move(source, target);
    if (!held && String(source).includes('pdfExport-') && String(target).endsWith('.tmp')) {
        held = true;
        const root = ${JSON.stringify(exportRoot)};
        const role = process.env.EVB_TEST_EXPORT_ROLE;
        const released = new Promise(resolve => {
            const watcher = watch(root, (_event, name) => {
                if (String(name) === role + '.release') { watcher.close(); resolve(); }
            });
        });
        await fs.writeFile(join(root, role + '.ready'), 'ready');
        await released;
    }
    return result;
};
syncBuiltinESMExports();
`,
        );
        const ready = (role: string) =>
            new Promise<void>((resolve) => {
                const path = join(exportRoot, `${role}.ready`);
                const watcher = watch(exportRoot, () => {
                    if (existsSync(path)) {
                        watcher.close();
                        resolve();
                    }
                });
                if (existsSync(path)) {
                    watcher.close();
                    resolve();
                }
            });
        try {
            for (const [index, role] of ['a', 'b'].entries()) {
                const pdf = await PDFDocument.create();
                for (let page = 0; page < 2; page += 1) {
                    pdf.addPage([24, 24]).drawRectangle({
                        x: 0,
                        y: 0,
                        width: 24,
                        height: 24,
                        color: index === 0 ? rgb(1, 0, 0) : rgb(0, 0, 1),
                    });
                }
                const source = join(exportRoot, `${role}.pdf`);
                await writeFile(source, await pdf.save());
                const ownSession = await startElectronE2ESession(`e2e-export-overlap-${role}-${Date.now()}`, {
                    clean: true,
                    initialOpenPaths: [source],
                    extraEnv: {
                        EVB_E2E_SAVE_DIALOG_PATH: template,
                        EVB_TEST_EXPORT_ROLE: role,
                        NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ''} --require=${JSON.stringify(hook)}`,
                    },
                });
                sessions.push(ownSession);
                await waitForOpenedPdf(ownSession.page, source);
                console.log('[overlap]', role, 'opened');
                const {openDocumentSidebarTab} = await import('@tests/e2e/electron/helpers/viewerCore');
                await openDocumentSidebarTab(ownSession.page, 'Pages');
                console.log('[overlap]', role, 'sidebar');
                await clickAsUser(ownSession.page, '.editor-pane.is-active [data-thumbnail-page="1"]', {button: 'right'});
                await clickFoundAsUser(
                    ownSession.page,
                    () =>
                        Array.from(document.querySelectorAll('[role="menuitem"]')).find(
                            (item) => item.textContent?.trim() === 'Export Pages',
                        ),
                    null,
                    {description: 'Export Pages from the page menu'},
                );
                await ownSession.page.waitForSelector('[role="dialog"]');
                console.log('[overlap]', role, 'dialog');
                await clickAsUser(ownSession.page, '[role="dialog"] [role="radio"][value="all"]');
                await clickFoundAsUser(
                    ownSession.page,
                    () =>
                        Array.from(document.querySelectorAll('[role="dialog"] button')).find(
                            (button) => button.textContent?.trim() === 'Export Images',
                        ),
                    null,
                    {description: 'Export Images in the scope dialog'},
                );
                console.log('[overlap]', role, 'export clicked');
                await ready(role);
                console.log('[overlap]', role, 'ready');
            }
            await writeFile(join(exportRoot, 'a.release'), 'release');
            await sessions[0]!.page.waitForFunction(() => document.body.textContent?.includes('Images exported'));
            await writeFile(join(exportRoot, 'b.release'), 'release');
            await sessions[1]!.page.waitForFunction(() => document.body.textContent?.includes('Images exported'));
            for (const [suffix, expected] of [
                ['', [255, 0, 0]],
                ['-1', [0, 0, 255]],
            ] as const) {
                for (const page of ['001', '002']) {
                    const path = join(exportRoot, `book-${page}${suffix}.png`);
                    const decoded = decodePng(await readFile(path));
                    const offset = (Math.floor(decoded.height / 2) * decoded.width + Math.floor(decoded.width / 2)) * decoded.channels;
                    expect(Array.from(decoded.data.slice(offset, offset + 3))).toEqual(expected);
                }
            }
            console.log(
                '[overlapping-desktop-exports]',
                JSON.stringify({
                    files: ['book-001.png', 'book-002.png', 'book-001-1.png', 'book-002-1.png'],
                    pixels: 'two red A pages and two blue B pages',
                }),
            );
        } catch (error) {
            for (const ownSession of sessions) {
                await ownSession.captureFailureArtifacts('overlapping-exports');
            }
            throw error;
        } finally {
            await Promise.all(['a', 'b'].map((role) => writeFile(join(exportRoot, `${role}.release`), 'release')));
            for (const ownSession of sessions.reverse()) {
                await ownSession.stop();
            }
            await rm(exportRoot, {
                force: true,
                recursive: true,
            });
        }
    });

    it(
        'keeps an external save made while refreshing the saved original',
        async () => {
            const pdfPath = createFixturePath(`save-refresh-race-${Date.now()}.pdf`);
            const pdf = await PDFDocument.load(await readFile(GENERATED_TEXT_FIXTURE));
            pdf.catalog.set(PDFName.of('RefreshRacePadding'), PDFString.of('A'.repeat(1024 * 1024)));
            const beforeSave = Buffer.from(await pdf.save({useObjectStreams: false}));
            await writeFile(pdfPath, beforeSave);
            const seamPath = createFixturePath(`save-refresh-seam-${Date.now()}.mjs`);
            const externalProof = `${seamPath}.external`;
            await writeFile(
                seamPath,
                `
import fs from 'node:fs/promises';
import fsSync from 'node:fs';
import {spawnSync} from 'node:child_process';
import {syncBuiltinESMExports} from 'node:module';
const target = ${JSON.stringify(pdfPath)}, proof = ${JSON.stringify(externalProof)};
const displaced = ${JSON.stringify(join(dirname(pdfPath), `.${basename(pdfPath)}.evb-replaced`))};
const rename = fs.rename, link = fs.link, stat = fsSync.statSync;
// Once the Save moves the original it displaces to its kept name, the next look at the PDF finds another program changed it.
let published = false;
fs.link = async (source, destination) => {
    const result = await link(source, destination);
    if (destination === displaced) published = true;
    return result;
};
fs.rename = async (source, destination) => {
    const result = await rename(source, destination);
    if (destination === displaced) published = true;
    return result;
};
fsSync.statSync = (path, ...args) => {
    if (published && path === target) {
        published = false;
        const writer = spawnSync(process.execPath, ['--input-type=module', '-e',
            "import fs from 'node:fs/promises';const h=await fs.open(process.argv[1],'r+');await h.write('EXTERNAL',262144);await h.close();await fs.copyFile(process.argv[1],process.argv[2]);", target, proof],
            {env: {...process.env, ELECTRON_RUN_AS_NODE: '1'}, encoding: 'utf8', windowsHide: true});
        if (writer.status !== 0) throw new Error(writer.stderr);
    }
    return stat(path, ...args);
};
syncBuiltinESMExports();
`,
            );
            try {
                session = await startElectronE2ESession(`e2e-save-refresh-race-${Date.now()}`, {
                    clean: true,
                    initialOpenPaths: [pdfPath],
                    extraEnv: {NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ''} --import=${JSON.stringify(pathToFileURL(seamPath).href)}`},
                });
                const {page} = session;
                await waitForOpenedPdf(page, pdfPath);
                await createFreeTextAnnotationWithPointer(page, 'Refresh race accepted work', {
                    x: 0.4,
                    y: 0.3,
                });
                await waitForSaveFrontierReady(page);
                const outcome = await clickSaveAndAwaitOutcome(page, pdfPath);
                const external = await readFile(externalProof);
                expect(external.subarray(262144, 262152).toString()).toBe('EXTERNAL');
                expect((await readFile(pdfPath)).equals(external)).toBe(true);
                console.log(
                    '[save-refresh-race]',
                    JSON.stringify({
                        outcome,
                        externalRetained: true,
                    }),
                );
                expect(outcome).toBe('refused');
                expect(await isSaveButtonEnabled(page)).toBe(true);
                const text = await page.evaluate(() => document.body.textContent ?? '');
                expect(text).toContain(
                    'The PDF changed elsewhere while it was being saved. The version that was on disk just before your save was kept next to it as',
                );
                expect(text).toContain('Your changes are still open here; use Save As to keep them.');
                const keptPath = pdfPath.replace(/\.pdf$/u, ' (original).pdf');
                await expect(readFile(keptPath)).resolves.toEqual(beforeSave);
                expect(text).toContain(keptPath);
                await page.screenshot({path: createFixturePath('save-refresh-race-kept.png')});
            } finally {
                await session?.stop();
                session = null;
                await Promise.all([seamPath, externalProof].map((path) => rm(path, {force: true})));
            }
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'keeps an external save made right after an annotation save',
        async () => {
            const pdfPath = createFixturePath(`save-after-commit-race-${Date.now()}.pdf`);
            const pdf = await PDFDocument.load(await readFile(GENERATED_TEXT_FIXTURE));
            pdf.catalog.set(PDFName.of('RefreshRacePadding'), PDFString.of('A'.repeat(1024 * 1024)));
            await writeFile(pdfPath, await pdf.save({useObjectStreams: false}));
            const seamPath = createFixturePath(`save-after-commit-seam-${Date.now()}.mjs`);
            const workingPathFile = `${seamPath}.working`;
            const externalProof = `${seamPath}.external`;
            // Another program saves the PDF after publication is acknowledged in
            // the document manifest. A later Save must detect that new version.
            await writeFile(
                seamPath,
                `
import fs from 'node:fs/promises';
import {basename, dirname, join} from 'node:path';
import {spawnSync} from 'node:child_process';
import {syncBuiltinESMExports} from 'node:module';
const target = ${JSON.stringify(pdfPath)}, workingPathFile = ${JSON.stringify(workingPathFile)}, proof = ${JSON.stringify(externalProof)};
const replaced = join(dirname(target), '.' + basename(target) + '.evb-replaced');
const rename = fs.rename, link = fs.link;
let published = false, fired = false;
fs.link = async (source, destination) => {
    const result = await link(source, destination);
    if (destination === target || destination === replaced) published = true;
    return result;
};
fs.rename = async (source, destination) => {
    const result = await rename(source, destination);
    const workingPath = await fs.readFile(workingPathFile, 'utf8').catch(() => '');
    if (destination === target || destination === replaced) published = true;
    if (published && !fired && workingPath && destination === join(dirname(workingPath), 'manifest.json')) {
        fired = true;
        const writer = spawnSync(process.execPath, ['--input-type=module', '-e',
            "import fs from 'node:fs/promises';const h=await fs.open(process.argv[1],'r+');await h.write('EXTERNAL',262144);await h.close();await fs.copyFile(process.argv[1],process.argv[2]);", target, proof],
            {env: {...process.env, ELECTRON_RUN_AS_NODE: '1'}, encoding: 'utf8', windowsHide: true});
        if (writer.status !== 0) throw new Error(writer.stderr);
    }
    return result;
};
syncBuiltinESMExports();
`,
            );
            try {
                session = await startElectronE2ESession(`e2e-save-after-commit-race-${Date.now()}`, {
                    clean: true,
                    initialOpenPaths: [pdfPath],
                    extraEnv: {NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ''} --import=${JSON.stringify(pathToFileURL(seamPath).href)}`},
                });
                const {page} = session;
                await waitForOpenedPdf(page, pdfPath);
                const workingPath = await getActiveWorkspaceWorkingCopyPath(page);
                expect(workingPath).toBeTruthy();
                await writeFile(workingPathFile, workingPath!);
                await createFreeTextAnnotationWithPointer(page, 'First accepted note', {
                    x: 0.4,
                    y: 0.3,
                });
                await waitForSaveFrontierReady(page);
                const first = await clickSaveAndAwaitOutcome(page, pdfPath);
                const external = await readFile(externalProof);
                expect(external.subarray(262144, 262152).toString()).toBe('EXTERNAL');
                expect((await readFile(pdfPath)).equals(external)).toBe(true);
                await createFreeTextAnnotationWithPointer(page, 'Second accepted note', {
                    x: 0.4,
                    y: 0.6,
                });
                await waitForSaveFrontierReady(page);
                const second = await clickSaveAndAwaitOutcome(page, pdfPath);
                console.log(
                    '[save-after-commit-race]',
                    JSON.stringify({
                        first,
                        second,
                        externalRetained: (await readFile(pdfPath)).equals(external),
                    }),
                );
                expect(first).toBe('saved');
                expect(second).toBe('refused');
                expect((await readFile(pdfPath)).equals(external)).toBe(true);
                expect(await isSaveButtonEnabled(page)).toBe(true);
                await page.screenshot({path: createFixturePath('save-after-commit-race-refused.png')});
            } finally {
                await session?.stop();
                session = null;
                await Promise.all([seamPath, workingPathFile, externalProof].map((path) => rm(path, {force: true})));
            }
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
                extraEnv: {EVB_E2E_SAVE_DIALOG_PATH: destination},
            });
            const {page} = session;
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
                        notification.textContent?.includes('Failed to save file'),
                    ),
                {timeout: SAVE_TIMEOUT_MS},
            );
            await page.waitForSelector('[aria-label="Last save failed"]', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            });
            await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});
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
                {description: 'changed-original failure Save As'},
            );
            await expect.poll(() => existsSync(destination), {timeout: SAVE_TIMEOUT_MS}).toBe(true);
            await waitForWorkspaceToolbarIdle(page, {timeoutMs: SAVE_TIMEOUT_MS});
            expect((await readPdfTextAnnotationRecords(destination)).some((annotation) => annotation.contents === text)).toBe(true);
            await expect(readFile(pdfPath)).resolves.toEqual(externalBytes);
            await expect.poll(() => isSaveButtonEnabled(page), {timeout: SAVE_TIMEOUT_MS}).toBe(false);
        },
        E2E_TIMEOUT_MS,
    );

    it.each(DAMAGED_XREF_CASES)(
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
            await waitForWorkspaceToolbarIdle(session.page, {timeoutMs: SAVE_TIMEOUT_MS});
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
            expect(savedNotes).toEqual([expect.objectContaining({subtype: '/Text'})]);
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

    it.each(DAMAGED_XREF_CASES.slice(0, 2))(
        'damaged xref admission: saves an edit to an unnamed existing note in a PDF with %s',
        async (_damage, damage) => {
            const pdfPath = createFixturePath(`save-damaged-xref-existing-note-${Date.now()}.pdf`);
            await writeFile(pdfPath, await damage(await createGeneratedTextPdfWithForeignNotes()));
            const editedText = `Edited unnamed note ${Date.now()}`;
            session = await startElectronE2ESession(`e2e-save-damaged-xref-existing-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await openAnnotationsTab(session.page, 30_000);
            await waitForVisibleSidebarNoteText(session.page, NAMED_FOREIGN_NOTE_TEXT);
            await waitForVisibleSidebarNoteText(session.page, UNNAMED_FOREIGN_NOTE_TEXT);

            const cardId = await session.page.evaluate(
                (expectedText: string) =>
                    Array.from(document.querySelectorAll<HTMLElement>('.editor-pane.is-active .notes-list .note-item')).find((item) =>
                        item.querySelector('.note-item-text')?.textContent?.includes(expectedText),
                    )?.dataset.annotationId,
                UNNAMED_FOREIGN_NOTE_TEXT,
            );
            if (!cardId) {
                throw new Error('The unnamed foreign note has no sidebar card');
            }
            await clickVisibleAnnotationControl(
                session.page,
                `.editor-pane.is-active .note-item[data-annotation-id="${cardId}"] .note-item-content`,
                2,
            );
            const textarea = await session.page.waitForSelector('textarea.note-window__textarea', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            });
            await clickAsUser(session.page, textarea!);
            await selectAllFocusedAnnotationText(session.page);
            await session.page.keyboard.type(editedText, {delay: 10});
            await session.page.keyboard.press('Tab');
            await clickLatestVisibleNoteWindowClose(session.page);
            await waitForNoOpenNoteWindows(session.page);
            await waitForVisibleSidebarNoteText(session.page, editedText);
            await waitForSaveFrontierReady(session.page);
            expect(await clickSaveAndAwaitOutcome(session.page, pdfPath)).toBe('saved');

            await expectSavedPdfKeepsGeneratedText(pdfPath);
            const savedNotes = await readPdfTextAnnotationRecords(pdfPath);
            expect(savedNotes.map((note) => note.contents).sort()).toEqual([editedText, NAMED_FOREIGN_NOTE_TEXT].sort());
            expect(savedNotes.find((note) => note.contents === NAMED_FOREIGN_NOTE_TEXT)?.name).toBe(NAMED_FOREIGN_NOTE_NAME);

            await session.stop();
            session = await startElectronE2ESession(`e2e-save-damaged-xref-existing-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await waitForVisibleSidebarNoteText(session.page, editedText);
            await waitForVisibleSidebarNoteText(session.page, NAMED_FOREIGN_NOTE_TEXT);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'uses the configured Unicode display name as the native annotation author',
        async () => {
            const pdfPath = await createMultiPageTextFixturePdf(`save-author-${Date.now()}.pdf`, 1);
            const author = `E2E Автор café ${Date.now()}`;
            session = await startElectronE2ESession(`e2e-save-author-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);

            await clickVisibleToolbarButton(session.page, 'Settings');
            await session.page.waitForSelector('#settings-author', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            });
            const defaultAuthor = await session.page.$eval('#settings-author', (element) => (element as HTMLInputElement).value.trim());
            expect(defaultAuthor.length).toBeGreaterThan(0);
            await clickAsUser(session.page, '#settings-author');
            await session.page.$eval('#settings-author', (element) => (element as HTMLInputElement).select());
            await session.page.keyboard.type(author);
            await waitForPersistedAuthor(session.page, author);
            // Settings opens in a separate empty tab from the shell toolbar. Its
            // start-page variant intentionally has no Back button, so close that
            // tab to return to the already-open PDF.
            await clickAsUser(session.page, 'button.tab-close.is-visible');
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);

            await createDirtyStickyNote(session.page);
            await saveFromWorkspace(session.page, pdfPath);
            const annotations = await readPdfAnnotationDetails(pdfPath);
            expect(annotations.some((annotation) => annotation.author === author)).toBe(true);

            await session.stop();
            session = await startElectronE2ESession(`e2e-save-author-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await session.page.waitForFunction(
                (expectedAuthor) => {
                    const expose = (
                        window as Window & {
                            __evbFindWorkspaceExpose?: (options: {
                                requiredProperties: string[];
                            }) => {annotationComments?: unknown[] | {value?: unknown[]}} | null;
                        }
                    ).__evbFindWorkspaceExpose?.({requiredProperties: ['annotationComments']});
                    const comments = Array.isArray(expose?.annotationComments)
                        ? expose.annotationComments
                        : expose?.annotationComments?.value;
                    return (
                        comments?.some(
                            (comment) =>
                                typeof comment === 'object' && comment !== null && 'author' in comment && comment.author === expectedAuthor,
                        ) ?? false
                    );
                },
                {timeout: SAVE_TIMEOUT_MS},
                author,
            );

            const secondAuthor = `E2E Второй café ${Date.now()}`;
            await clickVisibleToolbarButton(session.page, 'Settings');
            await session.page.waitForSelector('#settings-author', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            });
            await clickAsUser(session.page, '#settings-author');
            await session.page.$eval('#settings-author', (element) => (element as HTMLInputElement).select());
            await session.page.keyboard.type(secondAuthor);
            await waitForPersistedAuthor(session.page, secondAuthor);
            await clickAsUser(session.page, 'button.tab-close.is-visible');
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);
            await createDirtyStickyNote(session.page);
            await saveFromWorkspace(session.page, pdfPath);

            const annotationsAfterSecondSave = await readPdfAnnotationDetails(pdfPath);
            expect(annotationsAfterSecondSave.filter((annotation) => annotation.author === author)).toHaveLength(2);
            expect(annotationsAfterSecondSave.filter((annotation) => annotation.author === secondAuthor)).toHaveLength(2);

            await session.stop();
            session = await startElectronE2ESession(`e2e-save-author-final-reopen-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await session.page.waitForFunction(
                (expectedAuthors) => {
                    const expose = (
                        window as Window & {
                            __evbFindWorkspaceExpose?: (options: {
                                requiredProperties: string[];
                            }) => {annotationComments?: unknown[] | {value?: unknown[]}} | null;
                        }
                    ).__evbFindWorkspaceExpose?.({requiredProperties: ['annotationComments']});
                    const comments = Array.isArray(expose?.annotationComments)
                        ? expose.annotationComments
                        : expose?.annotationComments?.value;
                    const authors = new Set(
                        comments?.flatMap((comment) =>
                            typeof comment === 'object' && comment !== null && 'author' in comment && typeof comment.author === 'string'
                                ? [comment.author]
                                : [],
                        ) ?? [],
                    );
                    return expectedAuthors.every((authorName) => authors.has(authorName));
                },
                {timeout: SAVE_TIMEOUT_MS},
                [author, secondAuthor],
            );
        },
        E2E_TIMEOUT_MS,
    );

    it.skipIf(process.platform === 'win32')(
        'does not persist a failed diagnostics grant after an unrelated settings save',
        async () => {
            const sessionName = `e2e-save-diagnostics-consent-${Date.now()}`;
            session = await startElectronE2ESession(sessionName, {clean: true});
            const userDataPath = electronUserDataPath(session.name);
            await clickVisibleToolbarButton(session.page, 'Settings');
            await session.page.waitForSelector('#settings-author', {
                timeout: SAVE_TIMEOUT_MS,
                visible: true,
            });

            const switchSelector = '[role="switch"][aria-label="Send privacy-sanitized error diagnostics"]';
            const initial = await session.page.$eval(switchSelector, (element) => element.getAttribute('aria-checked'));
            expect(initial).toBe('false');

            const seedAuthor = `Consent seed ${Date.now()}`;
            await clickAsUser(session.page, '#settings-author');
            await session.page.$eval('#settings-author', (element) => (element as HTMLInputElement).select());
            await session.page.keyboard.type(seedAuthor);
            await waitForPersistedAuthor(session.page, seedAuthor);
            const settingsPath = join(userDataPath, 'settings.json');
            const backupPath = `${settingsPath}.e2e-backup`;
            await rename(settingsPath, backupPath);
            await mkdir(settingsPath);
            try {
                await clickAsUser(session.page, switchSelector);
                // The failed save is told in the failure toast, with Retry.
                await session.page.waitForFunction(
                    () =>
                        [...document.querySelectorAll('.app-toast-failure')].some(
                            (toast) => toast.textContent?.includes('Last save failed') && toast.textContent.includes('Retry'),
                        ),
                    {timeout: SAVE_TIMEOUT_MS},
                );
                const checkedAfterFailure = await session.page.$eval(switchSelector, (element) => element.getAttribute('aria-checked'));
                expect(checkedAfterFailure).toBe('false');
            } finally {
                await rm(settingsPath, {
                    recursive: true,
                    force: true,
                });
                await rename(backupPath, settingsPath);
            }

            const author = `Consent recovery ${Date.now()}`;
            await clickAsUser(session.page, '#settings-author');
            await session.page.$eval('#settings-author', (element) => (element as HTMLInputElement).select());
            await session.page.keyboard.type(author);
            await waitForPersistedAuthor(session.page, author);
            const persisted = JSON.parse(await readFile(settingsPath, 'utf8')) as ISettingsSnapshot;
            expect(persisted.clientDiagnosticsPreference).not.toBe('granted');
            expect(persisted.authorName).toBe(author);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'keeps the rendered page and annotation sidebar mounted while saving applied OCR',
        async () => {
            const expectedText = 'Searchable document after recognition';
            const pdfPath = await createScannedTextFixturePdf(`save-applied-ocr-${Date.now()}.pdf`, expectedText);
            session = await startElectronE2ESession(`e2e-save-applied-ocr-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            const workingPath = await getActiveWorkspaceWorkingCopyPath(session.page);
            const requestId = `save-applied-ocr-${Date.now()}`;
            const ocr = await runOcrSearchablePdf(session.page, workingPath, requestId, expectedText);
            expect(ocr.success).toBe(true);
            await consumeOcrResultIntoActiveWorkspace(session.page, requestId, ocr.pdfPath!, ocr.sourceDocumentRevisionToken!);
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);
            await openAnnotationsTab(session.page);
            expect((await captureCommittedCanvasForSaveContinuity(session.page)).rendered).toBe(true);
            await session.page.evaluate(() => {
                const sidebar = document.querySelector('.workspace-host[data-workspace-active="true"] .pdf-sidebar');
                if (!sidebar || sidebar.getBoundingClientRect().width === 0) {
                    throw new Error('Annotation sidebar is not visible');
                }
                (window as TSaveReceiptProbeWindow).__savedSidebar = sidebar;
            });
            await installCommittedSurfaceSampler(session.page);
            const afterEventId = await getLatestAutomationEventId(session.page);
            await clickVisibleToolbarButton(session.page, 'Save');
            await waitForAutomationEvent(session.page, 'save-committed', {
                afterEventId,
                path: pdfPath,
                timeoutMs: SAVE_TIMEOUT_MS,
            });
            expectVisiblePdfPagesStayedPainted(await stopSaveVisualContinuitySampler(session.page));
            await expectCommittedCanvasSurvivedSave(session.page);
            expect(
                await session.page.evaluate(() => {
                    const original = (window as TSaveReceiptProbeWindow).__savedSidebar;
                    return (
                        original?.isConnected &&
                        original === document.querySelector('.workspace-host[data-workspace-active="true"] .pdf-sidebar')
                    );
                }),
            ).toBe(true);
            expect(await assertOcrPdfSemanticOutput(pdfPath, expectedText)).toContain(expectedText);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'reuses an unchanged staged receipt and keeps the native save path-backed and live',
        async () => {
            const pdfPath = await createMultiPageTextFixturePdf(`save-receipt-reuse-${Date.now()}.pdf`, 2);
            session = await startElectronE2ESession(`e2e-save-receipt-reuse-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            await waitForOpenedPdf(session.page, pdfPath);
            await installReceiptProbe(session.page, false);
            await createDirtyStickyNote(session.page);
            expect((await captureCommittedCanvasForSaveContinuity(session.page)).rendered).toBe(true);

            await installCommittedSurfaceSampler(session.page);
            await saveFromWorkspace(session.page, pdfPath);
            const firstSaveVisualTrace = await stopSaveVisualContinuitySampler(session.page);
            expectVisiblePdfPagesStayedPainted(firstSaveVisualTrace);
            await expectCommittedCanvasSurvivedSave(session.page);

            const probe = await session.page.evaluate(() => (window as TSaveReceiptProbeWindow).__saveReceiptProbe ?? null);
            expect(probe?.stagedArtifact).toMatchObject({
                artifactKind: 'pdf',
                receiptVersion: 2,
            });
            expect(probe?.nativeProjectionEngaged).toBe(true);
            expect(probe?.barrierFinished).toBe(true);
            const sourceState = await readWorkspaceStateValues<{
                pdfSourceState?: IPdfSourceStateSnapshot;
                workingCopyPath?: string | null;
            }>(session.page, ['pdfSourceState', 'workingCopyPath']);
            expect(sourceState.pdfSourceState).toEqual({
                hasInMemoryData: false,
                reloadKind: 'path',
                reloadPath: sourceState.workingCopyPath,
            });
            expect((await readPdfAnnotationSummary(pdfPath)).bySubtype.Text ?? 0).toBeGreaterThan(0);

            await createDirtyStickyNote(session.page);
            expect((await captureCommittedCanvasForSaveContinuity(session.page)).rendered).toBe(true);
            await installCommittedSurfaceSampler(session.page);
            await saveFromWorkspace(session.page, pdfPath);
            await waitForViewerInteractive(session.page, SAVE_TIMEOUT_MS);
            const secondSaveVisualTrace = await stopSaveVisualContinuitySampler(session.page);
            expectVisiblePdfPagesStayedPainted(secondSaveVisualTrace);
            await expectCommittedCanvasSurvivedSave(session.page);
            expect((await readPdfAnnotationSummary(pdfPath)).bySubtype.Text ?? 0).toBeGreaterThan(1);

            await requireWorkspaceCommand(session.page, 'handleGoToPage', [2]);
            await waitForWorkspaceToolbarSnapshot(session.page, {currentPage: 2}, {timeoutMs: 20_000});
            await waitForViewerInteractive(session.page, 20_000);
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
            await interrupted.stop({crashElectronBeforeStop: true});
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
            await waitForWorkspaceToolbarIdle(session.page, {timeoutMs: SAVE_TIMEOUT_MS});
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

describe('[crpart3core] replacement lifecycle', () => {
    it(
        'CR2 keeps the old document alive until queued cancellation finishes',
        async () => {
            const fixture = await createMultiPageTextFixturePdf(`crpart3core-replacement-${Date.now()}.pdf`, 2);
            const run = await startElectronE2ESession(`e2e-crpart3core-replacement-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [fixture],
            });
            onTestFinished(() => run.stop());
            const {page} = run;
            await waitForOpenedPdf(page, fixture);
            await page.evaluate(() => {
                const element = document.querySelector<HTMLElement & {__vueParentComponent?: IPageLabelProbeComponent}>(
                    '.editor-pane .page_container',
                );
                let component = element?.__vueParentComponent;
                let slot: IReplacementSessionSlot | undefined;
                while (component && !slot) {
                    for (const key of Reflect.ownKeys(component.provides ?? {})) {
                        if (typeof key === 'symbol' && key.description === 'pdfDocumentSessionSlot') {
                            slot = component.provides[key] as IReplacementSessionSlot;
                        }
                    }
                    component = component.parent ?? undefined;
                }
                if (!slot) {
                    const seen = new Set<IPageLabelProbeVNode>();
                    const visit = (vnode: IPageLabelProbeVNode | undefined) => {
                        if (!vnode || seen.has(vnode) || slot) {
                            return;
                        }
                        seen.add(vnode);
                        const owner = vnode.component;
                        if (owner) {
                            for (const key of Reflect.ownKeys(owner.provides ?? {})) {
                                if (typeof key === 'symbol' && key.description === 'pdfDocumentSessionSlot') {
                                    slot = owner.provides[key] as IReplacementSessionSlot;
                                }
                            }
                            visit(owner.subTree);
                        }
                        if (Array.isArray(vnode.children)) {
                            vnode.children.forEach(visit);
                        }
                        visit(vnode.ssContent);
                        visit(vnode.ssFallback);
                    };
                    visit(document.querySelector<HTMLElement & {_vnode?: IPageLabelProbeVNode}>('#__nuxt')?._vnode);
                }
                if (!slot) {
                    throw new Error('No real document session slot is reachable for the fault seam');
                }
                const session = slot.resolve(() => {
                    throw new Error('An existing session is required');
                });
                const pdfDocument = session.pdfDocument.value;
                if (!pdfDocument) {
                    throw new Error('The initial PDF must be loaded before holding cancellation');
                }
                let release!: () => void;
                const gate = new Promise<void>((resolve) => {
                    release = resolve;
                });
                const probe = {
                    entered: false,
                    destroys: 0,
                    release,
                };
                (window as IReplacementProbeWindow).__crpart3core = probe;
                const attachView = session.attachView.bind(session);
                session.attachView = (...args: unknown[]) => {
                    const view = attachView(...args);
                    view.subscribe((transition: {reason: string}) => {
                        if (transition.reason !== 'deactivated') {
                            return;
                        }
                        probe.entered = true;
                        return gate;
                    });
                    session.attachView = attachView;
                    return view;
                };
                const destroy = pdfDocument.loadingTask.destroy.bind(pdfDocument.loadingTask);
                pdfDocument.loadingTask.destroy = (...args: unknown[]) => {
                    probe.destroys += 1;
                    return destroy(...args);
                };
            });
            await splitActiveTabFromTabMenu(page, 'right');
            await waitForViewerInteractive(page, 60_000);
            const panes = await page.$$eval('.editor-pane', (nodes) => nodes.map((node) => (node as HTMLElement).dataset.editorPaneId!));
            try {
                await clickAsUser(page, `.editor-pane[data-editor-pane-id="${panes[1]}"] .tab-new`);
                await page.waitForFunction(() => (window as IReplacementProbeWindow).__crpart3core?.entered, {timeout: 10_000});
                await activatePaneByTab(page, panes[0]!);
                const {openDocumentSidebarTab} = await import('@tests/e2e/electron/helpers/viewerCore');
                await openDocumentSidebarTab(page, 'Pages', 60_000);
                const workingPath = await getActiveWorkspaceWorkingCopyPath(page);
                await clickAsUser(page, '.editor-pane.is-active [data-thumbnail-page="1"]', {button: 'right'});
                await clickFoundAsUser(
                    page,
                    () =>
                        Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find((item) =>
                            item.textContent?.toLowerCase().includes('rotate counterclockwise'),
                        ),
                    null,
                    {description: 'Rotate counterclockwise'},
                );
                await expect
                    .poll(async () => (await readPdfPageSnapshots(await readDocumentBytes(page, workingPath)))[0]?.rotation, {
                        timeout: 60_000,
                    })
                    .toBe(270);
                await waitForAnimationFrames(page, 12);
                expect(await page.evaluate(() => (window as IReplacementProbeWindow).__crpart3core?.destroys)).toBe(0);
            } finally {
                await page.evaluate(() => (window as IReplacementProbeWindow).__crpart3core?.release());
            }
            await waitForViewerInteractive(page, 60_000);
            const layout = await page.$eval('.editor-pane.is-active .page_container[data-page="1"]', (node) => {
                const rect = node.getBoundingClientRect();
                return {
                    width: rect.width,
                    height: rect.height,
                    canvas: Boolean(node.querySelector('canvas')),
                };
            });
            expect(layout.canvas).toBe(true);
            expect(layout.width).toBeGreaterThan(layout.height);
            await page.waitForFunction(
                () => {
                    const canvas = document.querySelector<HTMLCanvasElement>(
                        '.editor-pane.is-active .page_container[data-page="1"] .page_canvas__render-layer canvas',
                    );
                    const context = canvas?.getContext('2d');
                    if (!canvas || !context || canvas.width === 0 || canvas.height === 0) {
                        return false;
                    }
                    const pixels = context.getImageData(0, 0, canvas.width, canvas.height).data;
                    for (let index = 0; index < pixels.length; index += 4) {
                        if (pixels[index + 3]! > 0 && Math.min(pixels[index]!, pixels[index + 1]!, pixels[index + 2]!) < 200) {
                            return true;
                        }
                    }
                    return false;
                },
                {timeout: 20_000},
            );
        },
        E2E_TIMEOUT_MS,
    );
});

interface IPageLabelProbeComponent {
    provides: Record<PropertyKey, unknown>;
    parent?: IPageLabelProbeComponent | null;
    subTree?: IPageLabelProbeVNode;
}
interface IReplacementProbeWindow extends Window {
    __crpart3core?: {
        entered: boolean;
        destroys: number;
        release(): void;
    };
}
interface IReplacementSessionSlot {
    resolve(create: () => never): {
        pdfDocument: {value: {loadingTask: {destroy(...args: unknown[]): Promise<void>}} | null};
        attachView(...args: unknown[]): {subscribe(listener: (transition: {reason: string}) => Promise<void> | undefined): void};
    };
}

interface IPageLabelProbeVNode {
    component?: IPageLabelProbeComponent;
    children?: IPageLabelProbeVNode[] | string;
    ssContent?: IPageLabelProbeVNode;
    ssFallback?: IPageLabelProbeVNode;
}
interface IPageLabelProbeMetadata {
    metadata: {
        pageLabelState: {
            pageLabelsResolved: {value: boolean};
            pageLabelRanges: {value: Array<{startNumber: number}>};
            labelAt(page: number): string | null;
            readPageLabelWindow(start: number, end: number): string[];
        };
    };
}

describe('[crpart3core] huge imported numbering', () => {
    it.each([
        {
            style: 'A',
            startNumber: 1_000_000_000,
        },
        {
            style: 'R',
            startNumber: 1_000_000,
        },
    ])(
        'CR19 bounds $style label reads and preserves /St on save',
        async ({style, startNumber}) => {
            const fixture = await createMultiPageTextFixturePdf(`crpart3core-huge-${style}-${Date.now()}.pdf`, 128);
            const pdf = await PDFDocument.load(await readFile(fixture));
            pdf.catalog.set(
                PDFName.of('PageLabels'),
                pdf.context.obj({
                    Nums: [
                        0,
                        {
                            S: PDFName.of(style),
                            St: startNumber,
                        },
                    ],
                }),
            );
            await writeFile(fixture, await pdf.save({useObjectStreams: false}));
            const run = await startElectronE2ESession(`e2e-crpart3core-labels-${style}-${Date.now()}`, {
                clean: true,
                initialOpenPaths: [fixture],
            });
            onTestFinished(() => run.stop());
            const {page} = run;
            await waitForOpenedPdf(page, fixture);
            const {readToolbarPageIndicator} = await import('@tests/e2e/electron/helpers/toolbarPageIndicator');
            await expect.poll(async () => (await readToolbarPageIndicator(page)).primaryText, {timeout: 20_000}).toContain('…');
            const shown = await readToolbarPageIndicator(page);
            expect(shown.primaryText?.length).toBeLessThanOrEqual(65);
            expect(shown.renderedPage).toBe(1);
            const reads = await page.evaluate(() => {
                let state: IPageLabelProbeMetadata['metadata']['pageLabelState'] | null = null;
                const seen = new Set<IPageLabelProbeVNode>();
                const visit = (vnode: IPageLabelProbeVNode | undefined) => {
                    if (!vnode || seen.has(vnode) || state) {
                        return;
                    }
                    seen.add(vnode);
                    const component = vnode.component;
                    if (component) {
                        for (const key of Reflect.ownKeys(component.provides)) {
                            if (typeof key === 'symbol' && key.description === 'documentContext') {
                                state = (component.provides[key] as IPageLabelProbeMetadata).metadata.pageLabelState;
                            }
                        }
                        visit(component.subTree);
                    }
                    if (Array.isArray(vnode.children)) {
                        vnode.children.forEach(visit);
                    }
                    visit(vnode.ssContent);
                    visit(vnode.ssFallback);
                };
                visit((document.querySelector('#__nuxt') as (HTMLElement & {_vnode?: IPageLabelProbeVNode}) | null)?._vnode);
                if (!state) {
                    throw new Error('The real document page-label owner is unavailable');
                }
                const owner = state as IPageLabelProbeMetadata['metadata']['pageLabelState'];
                const firstLength = owner.labelAt(1)?.length ?? 0;
                // Avoid asking the old code to serialize a multi-gigabyte window.
                const labels = firstLength <= 65 ? owner.readPageLabelWindow(1, 128) : [];
                return {
                    resolved: owner.pageLabelsResolved.value,
                    sourceStart: owner.pageLabelRanges.value[0]?.startNumber,
                    firstLength,
                    windowLength: labels.length,
                    maximumLength: Math.max(0, ...labels.map((label) => label.length)),
                    payloadBytes: new TextEncoder().encode(JSON.stringify(labels)).byteLength,
                };
            });
            expect(reads.resolved).toBe(true);
            expect(reads.sourceStart).toBe(startNumber);
            expect(reads.firstLength).toBeLessThanOrEqual(65);
            expect(reads.windowLength).toBe(128);
            expect(reads.maximumLength).toBeLessThanOrEqual(65);
            expect(reads.payloadBytes).toBeLessThan(9_000);
            await createStickyNoteWithPointer(page, 'Save keeps imported numbering', {
                x: 0.62,
                y: 0.3,
            });
            await clickLatestVisibleNoteWindowClose(page);
            await waitForNoOpenNoteWindows(page);
            await saveFromWorkspace(page, fixture);
            const {PDFArray, PDFDict, PDFNumber} = await import('pdf-lib');
            const saved = await PDFDocument.load(await readFile(fixture));
            const tree = saved.catalog.lookup(PDFName.of('PageLabels'), PDFDict);
            const range = tree.lookup(PDFName.of('Nums'), PDFArray).lookup(1, PDFDict);
            expect(range.lookup(PDFName.of('St'), PDFNumber).asNumber()).toBe(startNumber);
            expect((await readPdfTextAnnotationRecords(fixture)).map((note) => note.contents)).toContain('Save keeps imported numbering');
        },
        E2E_TIMEOUT_MS,
    );
});

describe('[crpart3core] submitted open', () => {
    it(
        'CR2 replaces a submitted large PDF and frees its worker',
        async () => {
            const {createLargeScannedFixturePdf} = await import('@tests/e2e/electron/helpers/fixtures');
            const large = await createLargeScannedFixturePdf(`crpart3core-large-${Date.now()}.pdf`);
            const replacement = await createMultiPageTextFixturePdf(`crpart3core-small-${Date.now()}.pdf`, 1);
            const pdf = await PDFDocument.load(await readFile(replacement));
            pdf.getPage(0).drawText('Replacement is ready', {
                x: 60,
                y: 80,
                size: 18,
            });
            await writeFile(replacement, await pdf.save());
            const cleanupGate = createFixturePath(`cr2-cleanup-${Date.now()}`);
            await mkdir(cleanupGate, {recursive: true});
            const hook = join(cleanupGate, 'hold-cleanup.cjs');
            // Force the fast-render/slow-cleanup ordering without delaying PDF.js:
            // the old copy is removed, but its cleanup reply waits for new pixels.
            await writeFile(
                hook,
                `
if (process.type === 'browser') {
    const fs = require('node:fs/promises');
    const {watch, existsSync, writeFileSync} = require('node:fs');
    const {basename, dirname, join} = require('node:path');
    const {syncBuiltinESMExports} = require('node:module');
    const root = ${JSON.stringify(cleanupGate)};
    const remove = fs.rm;
    let held = false;
    fs.rm = async (path, ...args) => {
        const result = await remove(path, ...args);
        if (!held && basename(dirname(String(path))) === 'documents') {
            held = true;
            writeFileSync(join(root, 'held'), 'held');
            await new Promise(resolve => {
                const watcher = watch(root, () => {
                    if (existsSync(join(root, 'release'))) {watcher.close(); resolve();}
                });
                if (existsSync(join(root, 'release'))) {watcher.close(); resolve();}
            });
        }
        return result;
    };
    syncBuiltinESMExports();
}
`,
            );
            const run = await startElectronE2ESession(`e2e-crpart3core-submitted-${Date.now()}`, {
                clean: true,
                extraEnv: {
                    EVB_E2E_OPEN_DIALOG_PATH: replacement,
                    NODE_OPTIONS: `${process.env.NODE_OPTIONS ?? ''} --require=${JSON.stringify(hook)}`,
                },
            });
            onTestFinished(async () => {
                await writeFile(join(cleanupGate, 'release'), 'release');
                try {
                    await run.stop();
                } finally {
                    await rm(cleanupGate, {
                        recursive: true,
                        force: true,
                    });
                }
            });
            const {page} = run;
            const errors: string[] = [];
            page.on('pageerror', (error) => errors.push(String(error)));
            const client = await run.browser.target().createCDPSession();
            const listWorkers = async () =>
                (await client.send('Target.getTargets')).targetInfos
                    .filter((target) => target.type === 'worker')
                    .map((target) => target.targetId);
            try {
                const existingWorkers = await listWorkers();
                await page.evaluate(() => {
                    const owner = window as Window & {__crpart3coreSubmitted?: boolean};
                    const OriginalWorker = window.Worker;
                    // Keep the viewer's first document submitted: the worker that
                    // receives the first GetDocRequest parses the file, but the page
                    // never hears its GetDoc reply, so that loading task never
                    // settles. Teardown still reaches the worker.
                    window.Worker = new Proxy(OriginalWorker, {
                        construct(target, args) {
                            const worker = Reflect.construct(target, args) as Worker;
                            const post = worker.postMessage.bind(worker);
                            const listen = worker.addEventListener.bind(worker);
                            let submitted = false;
                            let held: Event | null = null;
                            worker.postMessage = ((message: unknown, options?: Transferable[] | StructuredSerializeOptions) => {
                                if (
                                    typeof message === 'object' &&
                                    message !== null &&
                                    (message as {action?: unknown}).action === 'GetDocRequest'
                                ) {
                                    submitted = true;
                                    window.Worker = OriginalWorker;
                                }
                                Reflect.apply(post, worker, options === undefined ? [message] : [message, options]);
                            }) as Worker['postMessage'];
                            worker.addEventListener = ((
                                type: string,
                                listener: EventListenerOrEventListenerObject,
                                options?: boolean | AddEventListenerOptions,
                            ) =>
                                listen(
                                    type,
                                    type === 'message' && typeof listener === 'function'
                                        ? (event: Event) => {
                                              // Every listener of this worker must miss the same reply.
                                              if (
                                                  submitted &&
                                                  (event === held ||
                                                      (!held &&
                                                          (event as MessageEvent<{action?: unknown} | null>).data?.action === 'GetDoc'))
                                              ) {
                                                  held = event;
                                                  owner.__crpart3coreSubmitted = true;
                                                  return;
                                              }
                                              listener.call(worker, event);
                                          }
                                        : listener,
                                    options,
                                )) as Worker['addEventListener'];
                            return worker;
                        },
                    });
                });
                await triggerOpenPathInApp(page, large);
                await page.waitForFunction(() => (window as Window & {__crpart3coreSubmitted?: boolean}).__crpart3coreSubmitted, {
                    timeout: 20_000,
                });
                const readTab = () =>
                    page.$eval('.editor-pane.is-active .tab.is-active[data-tab-id]', (node) => (node as HTMLElement).dataset.tabId);
                const tab = await readTab();
                const firstWorkers = (await listWorkers()).filter((id) => !existingWorkers.includes(id));
                expect(firstWorkers.length).toBeGreaterThan(0);
                await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+O'});
                try {
                    await expect.poll(() => existsSync(join(cleanupGate, 'held')), {timeout: 20_000}).toBe(true);
                    await page.waitForFunction(
                        () => document.querySelector('.editor-pane.is-active .textLayer')?.textContent?.includes('Replacement is ready'),
                        {timeout: SAVE_TIMEOUT_MS},
                    );
                } finally {
                    await writeFile(join(cleanupGate, 'release'), 'release');
                }
                await waitForOpenedPdf(page, replacement);
                expect(await readTab()).toBe(tab);
                await expect
                    .poll(async () => page.$eval('.editor-pane.is-active .textLayer', (node) => node.textContent), {timeout: 20_000})
                    .toContain('Replacement is ready');
                expect(await page.$$eval('.editor-pane.is-active .page_container', (nodes) => nodes.length)).toBe(1);
                await expect.poll(async () => (await listWorkers()).some((id) => firstWorkers.includes(id)), {timeout: 20_000}).toBe(false);
                expect((await listWorkers()).filter((id) => !existingWorkers.includes(id))).toHaveLength(1);
                expect(
                    await page.$$eval('[role="status"], [role="alert"]', (nodes) => nodes.map((node) => node.textContent).join(' ')),
                ).not.toMatch(/failed|error|unable/i);
                expect(errors).toEqual([]);
            } finally {
                await client.detach();
            }
        },
        E2E_TIMEOUT_MS,
    );
});
