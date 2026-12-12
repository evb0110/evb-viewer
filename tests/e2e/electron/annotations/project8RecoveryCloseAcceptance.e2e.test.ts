import { decodeManifest } from '@document-store/documentDirectory';
import { delay } from 'es-toolkit/promise';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { createHash } from 'node:crypto';
import { createReadStream, existsSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { appendFile, readFile, rename } from 'node:fs/promises';
import { afterEach, describe, expect, it } from 'vitest';
import { createLargeScannedFixturePdf, createMultiPageTextFixturePdf, readPdfPageSnapshots } from '@tests/e2e/electron/helpers/fixtures';
import { createCanonicalTextBoxWithPointer } from '@tests/e2e/electron/helpers/viewerAnnotations';
import { getActiveWorkspaceWorkingCopyPath, readDocumentBytes } from '@tests/e2e/electron/helpers/electronApiHelpers';
import { startElectronE2ESession, type IElectronE2ESession } from '@tests/e2e/electron/helpers/startElectronE2ESession';
import { openDocumentSidebarTab, waitForPdfLoaded, waitForViewerInteractive, openPdfInApp } from '@tests/e2e/electron/helpers/viewerCore';
import { activateWorkspaceTab, createNewWorkspaceTab } from '@tests/e2e/electron/helpers/workspaceTabs';
import {
    callWorkspaceCommand,
    getWorkspaceToolbarSnapshot,
    readWorkspaceStateValues,
    requireWorkspaceCommand,
    waitForWorkspaceToolbarIdle,
} from '@tests/e2e/electron/helpers/workspaceExpose';
import { hasWorkspaceCrashCheckpoint, readWorkspaceRecoveryRecords } from '@scripts/electron-run/electronRunWorkspaceCheckpoint';
import { stopSingleSession } from '@scripts/electron-run/stopSession';
import { runElectronE2ETeardown } from '@tests/e2e/electron/helpers/electronE2ESessionFailure';
import type { Page } from 'puppeteer-core';

const E2E_TIMEOUT_MS = 240_000;

interface IRecoveredSession {
    pdfPath: string;
    workingCopyPath: string;
    session: IElectronE2ESession;
}

interface ICreateRecoveredSessionOptions {
    replacementSourcePath?: string;
    largeHistory?: boolean;
}

interface IRecoveryDirtyState {
    [key: string]: unknown;
    fileDirty?: boolean;
    recoveryDirtyBaseline?: boolean;
}

interface IRecoveryAutomationState {
    [key: string]: unknown;
    dirtyState?: IRecoveryDirtyState;
}

const RECOVERED_ANNOTATION_TEXT = 'Project 8 recovered annotation';

async function createRecoveredSession(label: string, options: ICreateRecoveredSessionOptions = {}): Promise<IRecoveredSession> {
    const fileName = `project8-close-${label}-${Date.now()}.pdf`;
    const pdfPath = options.largeHistory
        ? await createLargeScannedFixturePdf(fileName, 2, 9 * 1024 * 1024)
        : await createMultiPageTextFixturePdf(fileName, 2);
    const sessionName = `e2e-project8-close-${label}-${Date.now()}`;
    let session = await startElectronE2ESession(sessionName, {
        clean: true,
        initialOpenPaths: [pdfPath],
    });
    // Callers own the session only after this returns, so a failed setup
    // stops it here.
    try {
        await waitForPdfLoaded(session.page, 60_000);
        await waitForViewerInteractive(session.page, 60_000);
        await createCanonicalTextBoxWithPointer(session.page, RECOVERED_ANNOTATION_TEXT, {
            x: 0.4,
            y: 0.3,
        });
        const workingCopyPath = await getActiveWorkspaceWorkingCopyPath(session.page);
        await requireWorkspaceCommand(session.page, 'handleRotateCw', [[1]]);
        await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: 60_000 });
        const checkpointSession = session.name;
        await expect
            .poll(
                async () => {
                    if (!hasWorkspaceCrashCheckpoint(checkpointSession)) {
                        return null;
                    }
                    const stored = (readWorkspaceRecoveryRecords(checkpointSession)[0] ?? {}) as {
                        checkpoint?: {
                            tabs?: Array<{
                                isDirty?: boolean;
                                workingCopyRef?: string | null;
                            }>;
                        };
                    };
                    return stored.checkpoint?.tabs?.[0] ?? null;
                },
                { timeout: 60_000 },
            )
            .toMatchObject({
                isDirty: true,
                workingCopyRef: expect.any(String),
            });
        expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, workingCopyPath)))[0]?.rotation).toBe(90);

        const crashed = session;
        await crashed.browser.disconnect();
        await stopSingleSession(crashed.name, {
            preserveWorkspaceCheckpoint: true,
            crashElectronBeforeStop: true,
        });
        if (options.replacementSourcePath) {
            await rename(options.replacementSourcePath, pdfPath);
        }
        session = await startElectronE2ESession(sessionName, { clean: false });
        await waitForPdfLoaded(session.page, 60_000);
        await waitForViewerInteractive(session.page, 60_000);
        await session.page.waitForFunction(
            (expectedText: string) =>
                Array.from(
                    document.querySelectorAll<HTMLElement>(
                        '.editor-pane.is-active .pdf-annotation-editor-layer [data-annotation-kind="text-box"]',
                    ),
                ).some((entity) => entity.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim() === expectedText),
            { timeout: 60_000 },
            RECOVERED_ANNOTATION_TEXT,
        );
        const state = await readWorkspaceStateValues<{ dirtyState?: { fileDirty?: boolean } }>(session.page, ['dirtyState']);
        expect(state.dirtyState?.fileDirty).toBe(true);
        const recoveredWorkingCopyPath = await getActiveWorkspaceWorkingCopyPath(session.page);
        expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, recoveredWorkingCopyPath)))[0]?.rotation).toBe(90);
        return {
            pdfPath,
            workingCopyPath: recoveredWorkingCopyPath,
            session,
        };
    } catch (error) {
        await runElectronE2ETeardown(error, [
            {
                label: `stop session '${session.name}'`,
                run: () => session.stop(),
            },
        ]);
        throw error;
    }
}

async function clickWindowDecision(session: IElectronE2ESession, label: string, options: { waitForClose?: boolean } = {}) {
    const waitForClose = options.waitForClose ?? label !== 'Cancel';
    const closed = waitForClose ? new Promise<void>((resolve) => session.page.once('close', () => resolve())) : null;
    await session.page.evaluate(() => window.electronAPI?.windowTabs.closeCurrentWindow());
    try {
        await clickFoundAsUser(
            session.page,
            (expectedLabel: string) =>
                Array.from(document.querySelectorAll('[role="dialog"] button')).find((candidate) =>
                    (candidate.textContent ?? '').trim().includes(expectedLabel),
                ),
            label,
            { description: `window close action ${label}` },
        );
    } catch (error) {
        // The action closes the window, which can end the page before the
        // release of the click is acknowledged.
        if (!closed) {
            throw error;
        }
        await Promise.race([
            closed,
            delay(5_000).then(() => {
                throw error;
            }),
        ]);
    }
    if (label === 'Cancel') {
        await session.page.waitForFunction(() => !document.querySelector('[role="dialog"]'));
    }
    if (closed) {
        await closed;
        expect(session.page.isClosed()).toBe(true);
    }
}

async function getFileSha256(filePath: string) {
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(filePath)) {
        hash.update(chunk);
    }
    return hash.digest('hex');
}

/**
 * Clicks the active tab's close button where it is when the pointer goes down.
 * A point measured beforehand can be stale: a Save As renames the tab, and a
 * renamed tab may move its button.
 */
async function clickActiveTabClose(session: IElectronE2ESession) {
    await clickAsUser(session.page, '.editor-pane.is-active .tab-list .tab.is-active .tab-close:not(:disabled)');
}

async function clickDirtyTabDecision(session: IElectronE2ESession, labelFragment: string) {
    const rect = await session.page.evaluate((label) => {
        const dialog = document.querySelector<HTMLElement>('[role="dialog"]');
        const button = Array.from(dialog?.querySelectorAll<HTMLButtonElement>('button') ?? []).find((candidate) =>
            candidate.textContent?.toLowerCase().includes(label.toLowerCase()),
        );
        if (!button || button.disabled) {
            return null;
        }
        const bounds = button.getBoundingClientRect();
        return {
            x: bounds.left + bounds.width / 2,
            y: bounds.top + bounds.height / 2,
        };
    }, labelFragment);
    expect(rect, `dirty-close ${labelFragment} button should be available`).not.toBeNull();
    if (!rect) {
        throw new Error(`Dirty-close ${labelFragment} button was not available`);
    }
    await session.page.mouse.click(rect.x, rect.y);
    await session.page.waitForFunction(() => !document.querySelector('[role="dialog"]'), { timeout: 30_000 });
}

async function rotateFirstPageCounterclockwise(session: IElectronE2ESession) {
    await openDocumentSidebarTab(session.page, 'Pages');

    await session.page.waitForFunction(
        () => {
            const item = document.querySelector<HTMLElement>('.editor-pane.is-active [data-thumbnail-page="1"]');
            const bounds = item?.getBoundingClientRect();
            return Boolean(bounds && bounds.width > 0 && bounds.height > 0);
        },
        { timeout: 30_000 },
    );
    const thumbnail = await session.page.evaluate(() => {
        const item = document.querySelector<HTMLElement>('.editor-pane.is-active [data-thumbnail-page="1"]');
        if (!item) {
            return null;
        }
        item.scrollIntoView({ block: 'center' });
        const bounds = item.getBoundingClientRect();
        return {
            x: bounds.left + bounds.width / 2,
            y: bounds.top + bounds.height / 2,
        };
    });
    expect(thumbnail, 'first page thumbnail should be visible').not.toBeNull();
    if (!thumbnail) {
        throw new Error('First page thumbnail was not visible');
    }
    await session.page.mouse.click(thumbnail.x, thumbnail.y, { button: 'right' });
    await session.page.waitForFunction(
        () =>
            Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).some((item) => {
                const label = item.textContent?.toLowerCase() ?? '';
                return label.includes('rotate counterclockwise') || label.includes('повернуть против часовой');
            }),
        { timeout: 15_000 },
    );
    const menuItem = await session.page.evaluate(() => {
        const item = Array.from(document.querySelectorAll<HTMLElement>('[role="menuitem"]')).find((candidate) => {
            const label = candidate.textContent?.toLowerCase() ?? '';
            return label.includes('rotate counterclockwise') || label.includes('повернуть против часовой');
        });
        if (!item) {
            return null;
        }
        const bounds = item.getBoundingClientRect();
        return {
            x: bounds.left + bounds.width / 2,
            y: bounds.top + bounds.height / 2,
        };
    });
    expect(menuItem, 'rotate counterclockwise menu item should be visible').not.toBeNull();
    if (!menuItem) {
        throw new Error('Rotate counterclockwise menu item was not visible');
    }
    await session.page.mouse.click(menuItem.x, menuItem.y);
}

function readFirstPageShape(page: Page) {
    return page.$eval('.editor-pane.is-active .page_container[data-page="1"]', (element) => {
        const bounds = element.getBoundingClientRect();
        return bounds.width > bounds.height ? 'landscape' : 'portrait';
    });
}

/** Records every failure toast the app shows from now on. */
async function recordFailureNotices(page: Page) {
    await page.evaluate(() => {
        const shown: string[] = [];
        Reflect.set(window, '__c1FailureNotices', shown);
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
    return () => page.evaluate(() => Reflect.get(window, '__c1FailureNotices') as string[]);
}

async function activateTabWithWorkingCopy(session: IElectronE2ESession, expectedPath: string, expectedOriginalPath = expectedPath) {
    for (const tabIndex of [0, 1]) {
        const tabId = await session.page.$$eval(
            '.tab-list .tab[data-tab-id]',
            (tabs, index) => tabs[index as number]?.getAttribute('data-tab-id'),
            tabIndex,
        );
        if (!tabId) {
            continue;
        }
        await activateWorkspaceTab(session, tabIndex);
        await session.page.waitForFunction(
            (expectedTabId: string) => window.__evbTestApi?.getActiveTabId() === expectedTabId,
            { timeout: 10_000 },
            tabId,
        );
        for (let attempt = 0; attempt < 20; attempt += 1) {
            const state = await readWorkspaceStateValues<{
                originalPath?: string | null;
                workingCopyPath?: string | null;
            }>(session.page, ['originalPath', 'workingCopyPath']);
            if (state.workingCopyPath === expectedPath || state.originalPath === expectedOriginalPath) {
                return state;
            }
            await new Promise((resolve) => setTimeout(resolve, 250));
        }
    }
    throw new Error(`Could not activate tab with working copy ${expectedPath}`);
}

describe('Project 8 recovered close decisions', () => {
    let session: IElectronE2ESession | null = null;

    afterEach(async () => {
        await session?.stop().catch(() => undefined);
        session = null;
    });

    // #1598 C1 (required row 1): an Undo asked for while the Close question is
    // open takes effect after Cancel, and Save from the question saves and closes.
    it.each(['Cancel', 'Save'] as const)(
        'keeps Undo and Save whole around the Close question: %s',
        async (decision) => {
            const stamp = Date.now();
            const slug = decision.toLowerCase();
            const pdfPath = await createMultiPageTextFixturePdf(`c1-close-question-${slug}-${stamp}.pdf`, 2);
            const originalDigest = await getFileSha256(pdfPath);
            session = await startElectronE2ESession(`e2e-c1-close-question-${slug}-${stamp}`, {
                clean: true,
                initialOpenPaths: [pdfPath],
            });
            const page = session.page;
            await waitForPdfLoaded(page, 60_000);
            await waitForViewerInteractive(page, 60_000);
            await rotateFirstPageCounterclockwise(session);
            await page.waitForSelector('.editor-pane.is-active .tab.is-active.is-dirty');
            await expect.poll(() => readFirstPageShape(page), { timeout: 30_000 }).toBe('landscape');
            await waitForWorkspaceToolbarIdle(page, { timeoutMs: 60_000 });
            const readFailureNotices = await recordFailureNotices(page);

            await clickActiveTabClose(session);
            await page.waitForSelector('[role="dialog"]', { visible: true });
            if (decision === 'Cancel') {
                await requireWorkspaceCommand(page, 'handleUndo');
                await clickDirtyTabDecision(session, 'Cancel');
                await expect.poll(() => readFirstPageShape(page), { timeout: 30_000 }).toBe('portrait');
                await expect.poll(async () => (await getWorkspaceToolbarSnapshot(page))?.canRedo, { timeout: 30_000 }).toBe(true);
                expect((await getWorkspaceToolbarSnapshot(page))?.hasPdf).toBe(true);
                expect(await getFileSha256(pdfPath)).toBe(originalDigest);
            } else {
                await clickDirtyTabDecision(session, 'Save');
                await expect.poll(async () => (await getWorkspaceToolbarSnapshot(page))?.hasPdf, { timeout: 60_000 }).toBe(false);
                expect((await readPdfPageSnapshots(pdfPath))[0]?.rotation).toBe(270);
            }
            expect(await readFailureNotices(), 'no failure is reported').toEqual([]);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'Save commits recovered bytes and permits close without Save As',
        async () => {
            const recovered = await createRecoveredSession('save');
            session = recovered.session;
            await clickWindowDecision(session, 'Save changes', { waitForClose: true });
            await expect.poll(async () => (await readPdfPageSnapshots(recovered.pdfPath))[0]?.rotation, { timeout: 60_000 }).toBe(90);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'rejects Save after the source changes while EVB is stopped',
        async () => {
            // A same-generator 2-page file made in the same second is byte-identical to the
            // source, and recovery accepts a byte-identical replacement (#1359 EC-06). Another
            // page count makes the other program's version really differ.
            const replacementSourcePath = await createMultiPageTextFixturePdf(`project8-close-external-${Date.now()}.pdf`, 3);
            const externalBytes = await readFile(replacementSourcePath);
            const recovered = await createRecoveredSession('external-replacement', { replacementSourcePath });
            session = recovered.session;
            const recoveredWorkingBytes = await readDocumentBytes(session!.page, recovered.workingCopyPath);

            await expect(callWorkspaceCommand<boolean>(session.page, 'handleSave')).resolves.toEqual({
                called: true,
                value: false,
            });
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: 60_000 });
            const state = await readWorkspaceStateValues<{ dirtyState?: { fileDirty?: boolean } }>(session.page, ['dirtyState']);
            expect(state.dirtyState?.fileDirty).toBe(true);
            await expect(readFile(recovered.pdfPath)).resolves.toEqual(externalBytes);
            await expect(readDocumentBytes(session!.page, recovered.workingCopyPath)).resolves.toEqual(recoveredWorkingBytes);
            expect((await readPdfPageSnapshots(recovered.pdfPath))[0]?.rotation).toBe(0);
            expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, recovered.workingCopyPath)))[0]?.rotation).toBe(90);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'Discard closes without committing recovered bytes',
        async () => {
            const recovered = await createRecoveredSession('discard');
            session = recovered.session;
            await clickWindowDecision(session, 'Discard changes', { waitForClose: true });
            await expect.poll(async () => (await readPdfPageSnapshots(recovered.pdfPath))[0]?.rotation, { timeout: 60_000 }).toBe(0);
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'failed Save leaves the recovered document dirty and checkpointable',
        async () => {
            const recovered = await createRecoveredSession('failed-save');
            session = recovered.session;
            await appendFile(recovered.pdfPath, Buffer.from('\n% external edit\n'));
            const externalBytes = await readFile(recovered.pdfPath);
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: 60_000 });
            const saveButtonPoint = await session.page.evaluate(() => {
                const button = Array.from(document.querySelectorAll<HTMLButtonElement>('.save-split-primary')).find((candidate) => {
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
            if (!saveButtonPoint) {
                throw new Error('The visible Save button is not enabled');
            }
            await session.page.mouse.click(saveButtonPoint.x, saveButtonPoint.y);
            await session.page.waitForSelector('[aria-label="Last save failed"]', {
                timeout: 60_000,
                visible: true,
            });
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: 60_000 });
            await clickWindowDecision(session, 'Save changes', { waitForClose: false });
            await session.page.waitForFunction(() => !document.querySelector('[role="dialog"]'));
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: 60_000 });
            expect(session.page.isClosed()).toBe(false);
            await expect(readFile(recovered.pdfPath)).resolves.toEqual(externalBytes);
            const state = await readWorkspaceStateValues<{ dirtyState?: { fileDirty?: boolean } }>(session.page, ['dirtyState']);
            expect(state.dirtyState?.fileDirty).toBe(true);
            expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, recovered.workingCopyPath)))[0]?.rotation).toBe(90);
            await expect
                .poll(
                    async () => {
                        const checkpointSession = session!.name;
                        if (!hasWorkspaceCrashCheckpoint(checkpointSession)) {
                            return null;
                        }
                        const stored = (readWorkspaceRecoveryRecords(checkpointSession)[0] ?? {}) as {
                            checkpoint?: {
                                tabs?: Array<{
                                    isDirty?: boolean;
                                    workingCopyRef?: string | null;
                                }>;
                            };
                        };
                        return stored.checkpoint?.tabs?.[0] ?? null;
                    },
                    { timeout: 60_000 },
                )
                .toMatchObject({
                    isDirty: true,
                    workingCopyRef: expect.any(String),
                });
        },
        E2E_TIMEOUT_MS,
    );

    it(
        'retains a failed dirty tab while a sibling tab restores across a crash',
        async () => {
            const firstPdfPath = await createMultiPageTextFixturePdf(`project8-two-tab-failed-${Date.now()}.pdf`, 2);
            const secondPdfPath = await createMultiPageTextFixturePdf(`project8-two-tab-success-${Date.now()}.pdf`, 2);
            const sessionName = `e2e-project8-two-tab-${Date.now()}`;
            session = await startElectronE2ESession(sessionName, {
                clean: true,
                initialOpenPaths: [firstPdfPath],
            });
            await waitForPdfLoaded(session.page, 60_000);
            await waitForViewerInteractive(session.page, 60_000);
            const firstWorkingCopyPath = await getActiveWorkspaceWorkingCopyPath(session.page);
            expect(await callWorkspaceCommand(session.page, 'handleRotateCw', [[1]])).toMatchObject({ called: true });
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: 60_000 });
            const checkpointSession = session.name;
            await expect
                .poll(
                    async () => {
                        if (!hasWorkspaceCrashCheckpoint(checkpointSession)) {
                            return null;
                        }
                        const stored = (readWorkspaceRecoveryRecords(checkpointSession)[0] ?? {}) as {
                            checkpoint?: {
                                tabs?: Array<{
                                    sourceRef?: string | null;
                                    workingCopyRef?: string | null;
                                    isDirty?: boolean;
                                }>;
                            };
                        };
                        return stored.checkpoint?.tabs?.find((tab) => tab.sourceRef === firstPdfPath) ?? null;
                    },
                    { timeout: 60_000 },
                )
                .toMatchObject({
                    sourceRef: firstPdfPath,
                    workingCopyRef: firstWorkingCopyPath,
                    isDirty: true,
                });

            await createNewWorkspaceTab(session);
            await openPdfInApp(session.page, secondPdfPath, 60_000);
            await waitForViewerInteractive(session.page, 60_000);
            const secondWorkingCopyPath = await getActiveWorkspaceWorkingCopyPath(session.page);
            expect(await callWorkspaceCommand(session.page, 'handleRotateCw', [[1]])).toMatchObject({ called: true });
            await waitForWorkspaceToolbarIdle(session.page, { timeoutMs: 60_000 });

            await expect
                .poll(
                    async () => {
                        if (!hasWorkspaceCrashCheckpoint(checkpointSession)) {
                            return null;
                        }
                        const stored = (readWorkspaceRecoveryRecords(checkpointSession)[0] ?? {}) as {
                            checkpoint?: {
                                tabs?: Array<{
                                    sourceRef?: string | null;
                                    workingCopyRef?: string | null;
                                    isDirty?: boolean;
                                }>;
                            };
                        };
                        return stored.checkpoint?.tabs ?? null;
                    },
                    { timeout: 60_000 },
                )
                .toEqual(
                    expect.arrayContaining([
                        expect.objectContaining({
                            sourceRef: firstPdfPath,
                            isDirty: true,
                        }),
                        expect.objectContaining({
                            sourceRef: secondPdfPath,
                            isDirty: true,
                        }),
                    ]),
                );
            expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, firstWorkingCopyPath)))[0]?.rotation).toBe(90);
            expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, secondWorkingCopyPath)))[0]?.rotation).toBe(90);
            const firstRecoverySidecarPaths = [join(dirname(firstWorkingCopyPath), 'manifest.json')];
            expect(firstRecoverySidecarPaths.every((path) => existsSync(path))).toBe(true);

            const initialCheckpoint = (readWorkspaceRecoveryRecords(checkpointSession)[0] ?? {}) as {
                checkpoint?: {
                    tabs?: Array<{
                        sourceRef?: string | null;
                        workingCopyRef?: string | null;
                        isDirty?: boolean;
                    }>;
                };
            };
            const initialTabs = initialCheckpoint.checkpoint?.tabs ?? [];
            const failedTab = initialTabs.find((tab) => tab.sourceRef === firstPdfPath);
            const successfulTab = initialTabs.find((tab) => tab.sourceRef === secondPdfPath);
            expect(failedTab?.workingCopyRef).toBe(firstWorkingCopyPath);
            expect(successfulTab?.workingCopyRef).toBe(secondWorkingCopyPath);

            const firstDocumentDirectory = dirname(firstWorkingCopyPath);
            const revision = decodeManifest(await readFile(join(firstDocumentDirectory, 'manifest.json'))).current;
            if (!revision) {
                throw new Error('Rotation did not create a document revision');
            }
            const revisionPath = join(firstDocumentDirectory, revision.file);
            const unavailableWorkingCopyPath = `${revisionPath}.project8-open-failure`;
            const crashed = session;
            await crashed.browser.disconnect();
            await stopSingleSession(crashed.name, {
                preserveWorkspaceCheckpoint: true,
                crashElectronBeforeStop: true,
            });

            await rename(revisionPath, unavailableWorkingCopyPath);
            session = await startElectronE2ESession(sessionName, { clean: false });

            await activateTabWithWorkingCopy(session, secondWorkingCopyPath, secondPdfPath);
            await waitForPdfLoaded(session.page, 60_000);
            await expect
                .poll(
                    async () => {
                        if (!hasWorkspaceCrashCheckpoint(checkpointSession)) {
                            return null;
                        }
                        const stored = (readWorkspaceRecoveryRecords(checkpointSession)[0] ?? {}) as {
                            checkpoint?: {
                                tabs?: Array<{
                                    sourceRef?: string | null;
                                    workingCopyRef?: string | null;
                                    isDirty?: boolean;
                                }>;
                            };
                        };
                        return stored.checkpoint?.tabs?.find((tab) => tab.sourceRef === firstPdfPath) ?? null;
                    },
                    { timeout: 60_000 },
                )
                .toMatchObject({
                    sourceRef: firstPdfPath,
                    workingCopyRef: firstWorkingCopyPath,
                    isDirty: true,
                });
            expect(firstRecoverySidecarPaths.every((path) => existsSync(path))).toBe(true);
            await rename(unavailableWorkingCopyPath, revisionPath);

            expect((await readPdfPageSnapshots(revisionPath))[0]?.rotation).toBe(90);
            expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, secondWorkingCopyPath)))[0]?.rotation).toBe(90);

            const failedRestart = session;
            await failedRestart.browser.disconnect();
            await stopSingleSession(failedRestart.name, {
                preserveWorkspaceCheckpoint: true,
                crashElectronBeforeStop: true,
            });
            session = await startElectronE2ESession(sessionName, { clean: false });
            const finalFailedState = await activateTabWithWorkingCopy(session, firstWorkingCopyPath, firstPdfPath);
            await waitForPdfLoaded(session.page, 60_000);
            const recoveryPage = session.page;
            const settledFailedState = await readWorkspaceStateValues<
                IRecoveryAutomationState & {
                    originalPath?: string | null;
                    workingCopyPath?: string | null;
                }
            >(session.page, ['dirtyState', 'originalPath', 'workingCopyPath']);
            expect(finalFailedState?.workingCopyPath).toEqual(expect.any(String));
            expect(settledFailedState.workingCopyPath).toEqual(expect.any(String));
            expect(settledFailedState.originalPath).toBe(firstPdfPath);
            await expect
                .poll(async () => (await readWorkspaceStateValues<IRecoveryAutomationState>(recoveryPage, ['dirtyState'])).dirtyState, {
                    timeout: 60_000,
                })
                .toMatchObject({
                    fileDirty: true,
                    recoveryDirtyBaseline: true,
                });
            expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, firstWorkingCopyPath)))[0]?.rotation).toBe(90);
            await expect
                .poll(
                    async () => {
                        if (!hasWorkspaceCrashCheckpoint(checkpointSession)) {
                            return null;
                        }
                        const stored = (readWorkspaceRecoveryRecords(checkpointSession)[0] ?? {}) as {
                            checkpoint?: {
                                tabs?: Array<{
                                    sourceRef?: string | null;
                                    workingCopyRef?: string | null;
                                    isDirty?: boolean;
                                }>;
                            };
                        };
                        return stored.checkpoint?.tabs?.find((tab) => tab.sourceRef === firstPdfPath) ?? null;
                    },
                    { timeout: 60_000 },
                )
                .toMatchObject({
                    sourceRef: firstPdfPath,
                    workingCopyRef: firstWorkingCopyPath,
                    isDirty: true,
                });
            const finalSuccessfulState = await activateTabWithWorkingCopy(session, secondWorkingCopyPath, secondPdfPath);
            await waitForPdfLoaded(session.page, 60_000);
            const settledSuccessfulState = await readWorkspaceStateValues<{ workingCopyPath?: string | null }>(session.page, [
                'workingCopyPath',
            ]);
            expect(finalSuccessfulState?.workingCopyPath).toEqual(expect.any(String));
            expect(settledSuccessfulState.workingCopyPath).toEqual(expect.any(String));
            expect(
                (await readPdfPageSnapshots(await readDocumentBytes(session!.page, settledSuccessfulState.workingCopyPath!)))[0]?.rotation,
            ).toBe(90);
            expect((await readPdfPageSnapshots(await readDocumentBytes(session!.page, secondWorkingCopyPath)))[0]?.rotation).toBe(90);
        },
        E2E_TIMEOUT_MS,
    );
});
