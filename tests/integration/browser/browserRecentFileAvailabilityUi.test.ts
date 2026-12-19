import type { Page } from 'playwright';
import { describe, expect, it } from 'vitest';
import {
    addNote,
    collectConsoleProblems,
    lifecycle,
    readRecoveries,
    settleActiveOpen,
    waitForOpenFileReady,
} from './documentLifecycleTestHelpers';
import { createReadingBook, readReadingView } from './documentReadingTestHelpers';

const NOT_FOUND_TITLE = 'Recent file is no longer available';

// Headless Chromium 153 crashes the browser when it reads a real origin-private file handle back from IndexedDB,
// so the picker hands out the suite's structured-cloneable File handles. Each reads its real OPFS file, without
// creating it: a removed file rejects with the browser's own NotFoundError, as a picked file deleted on disk does.
// `recent-handle-access` stands in for the browser's read permission, as Chrome keeps it: a refused request leaves
// it denied, and asking again then answers without a prompt. `fault` fails reads transiently; `vanish` removes the
// file right after its first read, as a deletion between a check and an open does.
function installPickedFileHandles() {
    interface IAccess {
        permission?: 'granted' | 'prompt-grant' | 'prompt-deny' | 'denied';
        fault?: string;
        vanish?: string | undefined;
    }
    const read = <T>(key: string, fallback: T) => JSON.parse(sessionStorage.getItem(key) ?? JSON.stringify(fallback)) as T;
    const access = () => read<IAccess>('recent-handle-access', {});
    const update = (next: Partial<IAccess>) => sessionStorage.setItem('recent-handle-access', JSON.stringify({ ...access(), ...next }));
    const count = (key: string) => sessionStorage.setItem(key, JSON.stringify(read(key, 0) + 1));
    Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
    Reflect.set(window, 'showOpenFilePicker', async () => [new File([], String(sessionStorage.getItem('recent-pick')))]);
    Object.defineProperties(File.prototype, {
        kind: { get: () => 'file' },
        getFile: {
            value: async function (this: File) {
                if (access().fault === this.name) {
                    throw new DOMException('The file could not be read.', 'NotReadableError');
                }
                const root = await navigator.storage.getDirectory();
                const file = await (await root.getFileHandle(this.name)).getFile();
                const copy = new File([await file.arrayBuffer()], file.name, { type: 'application/pdf', lastModified: file.lastModified });
                count('recent-file-reads');
                if (access().vanish === this.name) {
                    update({ vanish: undefined });
                    await root.removeEntry(this.name);
                }
                return copy;
            },
        },
        createWritable: {
            value: async function (this: File) {
                return (await (await navigator.storage.getDirectory()).getFileHandle(this.name, { create: true })).createWritable();
            },
        },
        isSameEntry: {
            value: async function (this: File, other: FileSystemHandle) {
                return this.name === other.name;
            },
        },
        queryPermission: {
            value: async () => {
                const { permission = 'granted' } = access();
                return permission === 'granted' || permission === 'denied' ? permission : 'prompt';
            },
        },
        requestPermission: {
            value: async () => {
                const { permission = 'granted' } = access();
                if (permission === 'granted' || permission === 'denied') {
                    return permission;
                }
                count('recent-permission-prompts');
                const answer = permission === 'prompt-grant' ? 'granted' : 'denied';
                update({ permission: answer });
                return answer;
            },
        },
    });
}

async function writeOriginFile(page: Page, name: string, bytes: Buffer) {
    await page.evaluate(
        async ({ fileName, content }) => {
            const root = await navigator.storage.getDirectory();
            const output = await (await root.getFileHandle(fileName, { create: true })).createWritable();
            await output.write(Uint8Array.from(atob(content), (character) => character.charCodeAt(0)));
            await output.close();
        },
        { fileName: name, content: bytes.toString('base64') },
    );
}

async function deleteOriginFile(page: Page, name: string) {
    await page.evaluate(async (fileName) => (await navigator.storage.getDirectory()).removeEntry(fileName), name);
}

async function setHandleAccess(page: Page, access: { permission?: 'prompt-grant' | 'prompt-deny'; fault?: string; vanish?: string }) {
    await page.evaluate((value) => sessionStorage.setItem('recent-handle-access', JSON.stringify(value)), access);
}

const readCount = (page: Page, key: 'recent-permission-prompts' | 'recent-file-reads') =>
    page.evaluate((name) => JSON.parse(sessionStorage.getItem(name) ?? '0') as number, key);

async function pickAndOpen(page: Page, name: string, bytes: Buffer) {
    await writeOriginFile(page, name, bytes);
    await page.evaluate((fileName) => sessionStorage.setItem('recent-pick', fileName), name);
    await page.getByRole('button', { name: 'Open File', exact: true }).first().click();
    await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toMatch(/ page 1$/u);
    await settleActiveOpen(page);
}

async function closeTabAndReload(page: Page) {
    await page.getByRole('button', { name: 'Close Tab' }).click();
    await page.locator('.workspace-host[data-workspace-active="true"] .workspace-host__start').waitFor();
    await page.reload({ waitUntil: 'domcontentloaded' });
    await waitForOpenFileReady(page);
}

const activeStart = (page: Page) => page.locator('.workspace-host[data-workspace-active="true"]');
const recentRow = (page: Page, name: string) => activeStart(page).locator('[data-recent-open-actionable="true"]').filter({ hasText: name });
const recentNames = (page: Page) => activeStart(page).locator('.recent-row--data .recent-file-name').allInnerTexts();
/** The Recent list as the browser keeps it, newest first, whether or not Start shows it. */
const readRecentList = (page: Page) =>
    page.evaluate(() =>
        (JSON.parse(localStorage.getItem('evb-viewer:browser:recentFiles') ?? '[]') as Array<{ fileName: string }>).map(
            (file) => file.fileName,
        ),
    );
const documentTabs = (page: Page) => page.locator('[data-tab-list] [role="tab"]').filter({ hasText: '.pdf' }).count();
const failureToasts = (page: Page) => page.locator('.app-toast-failure').count();

// The Recent check reports a gone file as an expected outcome; nothing else may warn.
const HANDLED_ABSENCE = /\[recent-files\] Recent file was gone and left the list \{kind: expected, code: handled-absence\}/u;
const unexpected = (problems: string[]) => problems.filter((problem) => !HANDLED_ABSENCE.test(problem));

async function expectGoneNotice(page: Page) {
    await page.getByText(NOT_FOUND_TITLE, { exact: true }).waitFor({ timeout: 15_000 });
    expect(await page.getByText(NOT_FOUND_TITLE, { exact: true }).count()).toBe(1);
    expect(await failureToasts(page)).toBe(0);
}

async function openStart(page: Page) {
    const context = page.context();
    await context.addInitScript(installPickedFileHandles);
    await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
    await waitForOpenFileReady(page);
}

describe('browser Recent Files availability', () => {
    it.each(['start-page', 'app-menu'] as const)(
        'removes a deleted picked file on its Recent open from the %s with one notice, and keeps it gone after reload',
        async (entry) => {
            const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 900 } });
            const page = await context.newPage();
            const problems = collectConsoleProblems(page);
            try {
                await openStart(page);
                const kept = await createReadingBook('Kept', 'kept.pdf');
                const gone = await createReadingBook('Gone', 'gone.pdf');
                await pickAndOpen(page, 'gone.pdf', gone.buffer);
                await closeTabAndReload(page);
                await pickAndOpen(page, 'kept.pdf', kept.buffer);
                if (entry === 'start-page') {
                    await closeTabAndReload(page);
                }
                await expect.poll(() => readRecentList(page)).toEqual(['kept.pdf', 'gone.pdf']);

                await deleteOriginFile(page, 'gone.pdf');
                if (entry === 'start-page') {
                    await recentRow(page, 'gone.pdf').locator('.recent-open').click();
                } else {
                    // The menu opens it in a new tab, claimed before that tab's workspace mounts.
                    await page.getByRole('button', { name: 'File', exact: true }).click();
                    await page.getByRole('menuitem', { name: 'Open Recent', exact: true }).click();
                    await page.getByRole('menuitem', { name: 'gone.pdf', exact: true }).click();
                }
                await expectGoneNotice(page);
                await expect.poll(() => readRecentList(page)).toEqual(['kept.pdf']);
                if (entry === 'start-page') {
                    expect(await documentTabs(page)).toBe(0);
                } else {
                    // The reader stays in the document they had open, in its own tab.
                    await expect.poll(() => documentTabs(page)).toBe(1);
                    expect((await readReadingView(page)).visibleText).toBe('Kept page 1');
                    await page.getByRole('button', { name: 'Close Tab' }).click();
                }

                await page.reload({ waitUntil: 'domcontentloaded' });
                await waitForOpenFileReady(page);
                await expect.poll(() => recentNames(page)).toEqual(['kept.pdf']);
                await recentRow(page, 'kept.pdf').locator('.recent-open').click();
                await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Kept page 1');
                await settleActiveOpen(page);
                expect(await failureToasts(page)).toBe(0);
                expect(unexpected(problems)).toEqual([]);
            } finally {
                await context.close();
            }
        },
    );

    it('asks for access once on a Recent open, and removes the entry when the granted file turns out deleted', async () => {
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        try {
            await openStart(page);
            const book = await createReadingBook('Asked', 'asked.pdf');
            await pickAndOpen(page, 'asked.pdf', book.buffer);
            await closeTabAndReload(page);
            await setHandleAccess(page, { permission: 'prompt-grant' });
            await page.reload({ waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await expect.poll(() => recentNames(page)).toEqual(['asked.pdf']);
            // Listing Recent Files never asks for access.
            expect(await readCount(page, 'recent-permission-prompts')).toBe(0);

            await deleteOriginFile(page, 'asked.pdf');
            await recentRow(page, 'asked.pdf').locator('.recent-open').click();
            await expectGoneNotice(page);
            await expect.poll(() => recentNames(page)).toEqual([]);
            expect(await readCount(page, 'recent-permission-prompts')).toBe(1);
            expect(await documentTabs(page)).toBe(0);
            expect(unexpected(problems)).toEqual([]);
        } finally {
            await context.close();
        }
    });

    it('tells a picked file deleted between the Recent check and its open as gone, not as a failed open', async () => {
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        const problems = collectConsoleProblems(page);
        try {
            await openStart(page);
            const book = await createReadingBook('Raced', 'raced.pdf');
            await pickAndOpen(page, 'raced.pdf', book.buffer);
            await closeTabAndReload(page);
            await setHandleAccess(page, { vanish: 'raced.pdf' });
            await page.evaluate(() => sessionStorage.removeItem('recent-file-reads'));
            await recentRow(page, 'raced.pdf').locator('.recent-open').click();
            await expectGoneNotice(page);
            await expect.poll(() => recentNames(page)).toEqual([]);
            expect(await documentTabs(page)).toBe(0);
            // The check read the file; the open itself then met its absence.
            expect(await readCount(page, 'recent-file-reads')).toBe(1);
            expect(unexpected(problems).some((problem) => problem.includes('[recent-open] Document open failed'))).toBe(true);
        } finally {
            await context.close();
        }
    });

    it.each(['prompt-deny', 'fault'] as const)('keeps the Recent entry when its file cannot be read (%s)', async (mode) => {
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        try {
            await openStart(page);
            const book = await createReadingBook('Withheld', 'withheld.pdf');
            await pickAndOpen(page, 'withheld.pdf', book.buffer);
            await closeTabAndReload(page);
            await setHandleAccess(page, mode === 'fault' ? { fault: 'withheld.pdf' } : { permission: 'prompt-deny' });
            await page.reload({ waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await recentRow(page, 'withheld.pdf').locator('.recent-open').click();
            await expect.poll(() => failureToasts(page), { timeout: 15_000 }).toBe(1);
            expect(await page.getByText(NOT_FOUND_TITLE, { exact: true }).count()).toBe(0);
            // A refusal is asked once; the open after it does not ask again.
            expect(await readCount(page, 'recent-permission-prompts')).toBe(mode === 'fault' ? 0 : 1);
            await page.reload({ waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await expect.poll(() => recentNames(page)).toEqual(['withheld.pdf']);

            // Access given back, the same entry opens.
            await setHandleAccess(page, {});
            await page.reload({ waitUntil: 'domcontentloaded' });
            await waitForOpenFileReady(page);
            await recentRow(page, 'withheld.pdf').locator('.recent-open').click();
            await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Withheld page 1');
            await settleActiveOpen(page);
        } finally {
            await context.close();
        }
    });

    it('keeps the unsaved draft of a deleted picked file when its Recent entry goes', async () => {
        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 900 } });
        const page = await context.newPage();
        const note = 'Unsaved note on a deleted file';
        const draftHasNote = async () => (await readRecoveries(page)).some((record) => record.notes.has(note));
        try {
            await openStart(page);
            const book = await createReadingBook('Draft', 'draft.pdf');
            await pickAndOpen(page, 'draft.pdf', book.buffer);
            await addNote(page, note, { x: 90, y: 100 });
            await expect.poll(draftHasNote, { timeout: 15_000 }).toBe(true);
            await page.getByRole('button', { name: 'New Tab', exact: true }).click();
            await deleteOriginFile(page, 'draft.pdf');
            await recentRow(page, 'draft.pdf').locator('.recent-open').click();
            await expectGoneNotice(page);
            await expect.poll(() => recentNames(page)).toEqual([]);

            // The draft keeps its tab, its note and its recovery record.
            expect(await documentTabs(page)).toBe(1);
            expect(await draftHasNote()).toBe(true);
            await page.locator('[data-tab-list] [role="tab"]').filter({ hasText: 'draft.pdf' }).click();
            await expect.poll(async () => (await readReadingView(page)).visibleText, { timeout: 30_000 }).toBe('Draft page 1');
            expect(await page.locator('.save-split-primary').first().isDisabled()).toBe(false);
        } finally {
            await context.close();
        }
    });
});
