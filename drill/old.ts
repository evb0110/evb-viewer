/**
 * Drives an untouched installed EVB Viewer 0.1.637 with real pointer and keyboard input.
 * Usage: old.ts STEP OUT DOCS   STEP: build | look | update-check | update-download | update-download-start | update-install
 */
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { appendFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import puppeteer, { type Page } from 'puppeteer-core';
import { installPageEvaluationShims } from '@tests/e2e/electron/helpers/pageRuntime';
import { clickAsUser, clickFoundAsUser } from '@tests/e2e/electron/helpers/userInput';
import { createCanonicalTextBoxWithPointer, createTextMarkupWithPointer } from '@tests/e2e/electron/helpers/viewerAnnotations';
import {
    clickToolbarButtonWhenEnabled,
    openAnnotationsTab,
    openDocumentSidebarTab,
    waitForPdfLoaded,
    waitForViewerInteractive,
} from '@tests/e2e/electron/helpers/viewerCore';

const [step = 'look', out = '/tmp/drill', docs = '/tmp/docs'] = process.argv.slice(2);
mkdirSync(out, { recursive: true });
const mac = process.platform === 'darwin';
export const port = Number(process.env.DRILL_PORT ?? 9333);
const started = Date.now();
const log = (text: string) => {
    const line = `${((Date.now() - started) / 1000).toFixed(1)}s ${text}`;
    console.log(line);
    appendFileSync(join(out, 'driver.log'), `${line}\n`);
};

/** The way a file manager opens a document while the app runs. */
function openFile(path: string) {
    const [command, args] = mac ? ['open', ['-a', '/Applications/EVB Viewer.app', path]] : ['evb-viewer', [path]];
    spawn(command, args, { stdio: 'ignore', detached: true }).unref();
}
let shots = 0;
async function shot(page: Page, name: string) {
    await page.screenshot({ path: join(out, `${step}-${String(++shots).padStart(2, '0')}-${name}.png`) });
}
const tabs = (page: Page) =>
    page.$$eval('.tab-list .tab[data-tab-id]', (all) =>
        all.map((tab) => ({
            label: tab.querySelector('.tab-label')?.textContent?.trim() ?? '',
            active: tab.classList.contains('is-active'),
            dirty: tab.classList.contains('is-dirty'),
        })),
    );
async function open(page: Page, file: string, label = file) {
    openFile(join(docs, file));
    await page.waitForFunction(
        (name: string) =>
            [...document.querySelectorAll('.editor-pane.is-active .tab.is-active .tab-label')].some((e) => e.textContent?.includes(name)),
        { timeout: 30_000 },
        label.replace(/\.\w+$/u, ''),
    );
    await waitForPdfLoaded(page, 30_000);
    await waitForViewerInteractive(page, 30_000);
}
async function zoomTo(page: Page, percent: string) {
    await clickAsUser(page, 'button.zoom-controls-display');
    await clickAsUser(page, '.zoom-chip-custom-input', { count: 3 });
    await page.keyboard.type(percent);
    await page.keyboard.press('Enter');
    await page.keyboard.press('Escape');
    await page.waitForFunction(
        (p: string) => document.querySelector('.zoom-controls-display-value')?.textContent?.includes(p),
        { timeout: 8000 },
        percent,
    );
}
async function nextPages(page: Page, count: number) {
    for (let i = 0; i < count; i++) {
        await clickToolbarButtonWhenEnabled(page, 'Next Page', 8000);
        await delay(150);
    }
}
async function noteOnMarkup(page: Page, text: string, finish = true) {
    await clickAsUser(page, '.editor-pane.is-active .note-item .note-item-content', { count: 2, timeoutMs: 6000 });
    await page.waitForSelector('textarea.note-window__textarea', { visible: true, timeout: 8000 });
    await clickAsUser(page, 'textarea.note-window__textarea');
    await page.keyboard.type(text);
    await shot(page, 'comment-typed');
    if (!finish) {
        return;
    }
    // Finish the comment: 0.1.637 is known to lose an open one after a crash.
    await clickAsUser(page, '.note-window__close', { timeoutMs: 5000 });
    await page.waitForSelector('textarea.note-window__textarea', { hidden: true, timeout: 8000 });
}

async function done(page: Page, name: string) {
    await shot(page, name);
    log(`done ${name}: ${JSON.stringify(await tabs(page))}`);
}
const parts: Record<string, (page: Page) => Promise<void>> = {
    async recents(page) {
        for (const n of ['recent-one', 'recent-two', 'recent-three']) {
            await open(page, `${n}.pdf`);
            await clickAsUser(page, 'button[aria-label="Close Tab"]');
            await page.waitForSelector('.page_container', { hidden: true });
        }
        await done(page, 'recents');
    },
    async reading(page) {
        await open(page, 'reading.pdf');
        await zoomTo(page, '175');
        await nextPages(page, 6);
        await done(page, 'reading');
    },
    async bookmarks(page) {
        await open(page, 'bookmarks.pdf');
        await zoomTo(page, '60');
        await nextPages(page, 2);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await clickAsUser(page, '.document-bookmarks-toolbar__actions button');
        await clickFoundAsUser(
            page,
            () => [...document.querySelectorAll<HTMLElement>('button')].find((b) => b.textContent?.trim() === 'Add first bookmark'),
            null,
            { description: 'Add first bookmark' },
        );
        await page.waitForSelector('.pdf-bookmark-item-input', { visible: true });
        await page.keyboard.type('Drill bookmark one');
        await page.keyboard.press('Enter');
        await done(page, 'bookmarks');
    },
    async edited(page) {
        await open(page, 'edited.pdf');
        await createCanonicalTextBoxWithPointer(page, 'Saved before the update', { x: 0.3, y: 0.45 });
        await clickToolbarButtonWhenEnabled(page, 'Save', 10_000);
        await page.waitForSelector('.editor-pane.is-active .tab.is-active.is-dirty', { hidden: true, timeout: 20_000 });
        await done(page, 'edited-saved');
        await createCanonicalTextBoxWithPointer(page, 'Unsaved text box', { x: 0.3, y: 0.6 });
        await done(page, 'edited-unsaved');
    },
    async comments(page) {
        await open(page, 'comments.pdf');
        await createTextMarkupWithPointer(page, 'Highlight', 0, 1);
        await clickToolbarButtonWhenEnabled(page, 'Text Select', 3000);
        await openAnnotationsTab(page);
        await noteOnMarkup(page, 'Comment on the highlight');
        await done(page, 'comment');
    },
    async newDocument(page) {
        await open(page, 'new-document.png', 'new-document');
        await createCanonicalTextBoxWithPointer(page, 'In a new document', { x: 0.3, y: 0.3 });
        await done(page, 'new-document');
    },
    async whiteboard(page) {
        await openAnnotationsTab(page);
        const before = (await tabs(page)).length;
        await clickAsUser(page, '[data-testid="annotation-new-whiteboard"]');
        await page.waitForFunction(
            (n: number) => document.querySelectorAll('.tab-list .tab[data-tab-id]').length > n,
            { timeout: 15_000 },
            before,
        );
        await waitForPdfLoaded(page, 30_000);
        await waitForViewerInteractive(page, 30_000);
        const layer = await page.waitForSelector(
            '.editor-pane.is-active .page_container[data-page="1"] .pdf-annotation-editor-layer.is-interactive',
            {
                visible: true,
            },
        );
        const box = (await layer!.boundingBox())!;
        for (const y of [0.3, 0.5]) {
            await page.mouse.move(box.x + box.width * 0.2, box.y + box.height * y);
            await page.mouse.down();
            await page.mouse.move(box.x + box.width * 0.7, box.y + box.height * y + 20, { steps: 10 });
            await page.mouse.up();
            await delay(300);
        }
        await done(page, 'whiteboard');
    },
    async labels(page) {
        await open(page, 'labels.pdf');
        await openDocumentSidebarTab(page, 'Pages');
        await clickAsUser(page, '.editor-pane.is-active .pdf-sidebar-pages-disclosure', { timeoutMs: 6000 });
        await clickAsUser(page, '.editor-pane.is-active #page-label-prefix-input', { timeoutMs: 6000 });
        await page.keyboard.type('A-');
        await clickAsUser(page, '.editor-pane.is-active .pdf-sidebar-pages-primary-button', { timeoutMs: 6000 });
        await done(page, 'labels');
    },
    async openingPage(page) {
        await open(page, 'opening.pdf');
        await openDocumentSidebarTab(page, 'Pages');
        await clickAsUser(page, '.editor-pane.is-active .pdf-sidebar-pages-disclosure', { timeoutMs: 6000 });
        await clickAsUser(page, '.editor-pane.is-active #pdf-opening-page-input', { count: 3, timeoutMs: 6000 });
        await page.keyboard.type('3');
        await page.keyboard.press('Enter');
        await done(page, 'opening-page');
    },
    async openCommentHighlight(page) {
        await open(page, 'open-comment.pdf');
        await createTextMarkupWithPointer(page, 'Highlight', 0, 1);
        await clickToolbarButtonWhenEnabled(page, 'Text Select', 3000);
        await openAnnotationsTab(page);
        await done(page, 'open-comment-highlight');
    },
    async structured(page) {
        await open(page, 'structured.pdf');
        await createTextMarkupWithPointer(page, 'Highlight', 0, 2);
        await done(page, 'structured');
    },
    /** One draft that changes what the file already has: bookmarks, labels, opening page. */
    async structuredChanged(page) {
        await open(page, 'structured-back.pdf');
        await createTextMarkupWithPointer(page, 'Highlight', 0, 2);
        await openDocumentSidebarTab(page, 'Bookmarks');
        await clickAsUser(page, '.document-bookmarks-toolbar__actions button');
        await shot(page, 'bookmarks-editing');
        await clickFoundAsUser(
            page,
            () => [...document.querySelectorAll<HTMLElement>('.document-bookmarks-toolbar__actions button')].at(-2),
            null,
            { description: 'add a bookmark at the top level' },
        );
        await page.waitForSelector('.pdf-bookmark-item-input', { visible: true });
        await page.keyboard.type('Added in the draft');
        await page.keyboard.press('Enter');
        await openDocumentSidebarTab(page, 'Pages');
        await clickAsUser(page, '.editor-pane.is-active .pdf-sidebar-pages-disclosure', { timeoutMs: 6000 });
        await clickAsUser(page, '.editor-pane.is-active #page-label-prefix-input', { count: 3, timeoutMs: 6000 });
        await page.keyboard.type('Z-');
        await clickAsUser(page, '.editor-pane.is-active .pdf-sidebar-pages-primary-button', { timeoutMs: 6000 });
        await clickAsUser(page, '.editor-pane.is-active #pdf-opening-page-input', { count: 3, timeoutMs: 6000 });
        await page.keyboard.type('4');
        await page.keyboard.press('Enter');
        await done(page, 'structured-changed');
    },
    settings,
    /** Last, after the language changed: the comment editor stays open when the app dies. */
    async openComment(page) {
        await byText(page, '.tab-list .tab .tab-label', 'open-comment', false);
        await noteOnMarkup(page, 'Comment still open', false);
        await done(page, 'open-comment');
    },
};
/** Saves the active document with the toolbar button: Ctrl+S belongs to the system menu, which driver keys do not reach. */
async function save(page: Page) {
    await clickToolbarButtonWhenEnabled(page, 'Save', 10_000);
    await page.waitForSelector('.editor-pane.is-active .tab.is-active.is-dirty', { hidden: true, timeout: 20_000 });
    await done(page, 'saved');
}
const byText = (page: Page, selector: string, text: string, exact = true) =>
    clickFoundAsUser(
        page,
        (q) =>
            [...document.querySelectorAll<HTMLElement>(q.selector)].find((e) => {
                const own = e.textContent?.trim() ?? '';
                return e.checkVisibility() && (q.exact ? own === q.text : own.includes(q.text));
            }),
        { selector, text, exact },
        { description: `${selector} "${text}"`, timeoutMs: 8000 },
    );
const readSettings = (page: Page) =>
    page.evaluate(() =>
        (window as unknown as { electronAPI: { settings: { get(): Promise<Record<string, unknown>> } } }).electronAPI.settings.get(),
    );
async function settings(page: Page) {
    await clickAsUser(page, 'button[aria-label="Settings"]');
    await clickAsUser(page, '#settings-author', { count: 3 });
    await page.keyboard.type('Drill Author');
    await byText(page, '.settings-theme-options *', 'Dark', false);
    await clickAsUser(page, '#settings-remember-document-view');
    await clickAsUser(page, '.settings-swatch:nth-of-type(5)');
    // Last: the rest of this script reads English labels.
    await byText(page, '.settings-select-trigger', 'English', false);
    await byText(page, '[role="option"]', 'Deutsch', false);
    let saved = await readSettings(page);
    for (let i = 0; i < 40 && saved.locale !== 'de'; i++) {
        await delay(200);
        saved = await readSettings(page);
    }
    writeFileSync(join(out, 'settings-before.json'), JSON.stringify(saved, null, 1));
    assert.equal(saved.authorName, 'Drill Author');
    assert.equal(saved.theme, 'dark');
    assert.equal(saved.locale, 'de');
    assert.equal(saved.rememberDocumentView, true);
    assert.notEqual(saved.defaultAnnotationColor, '#ffd400');
    await done(page, 'settings');
}

const updateStatus = (page: Page) =>
    page.evaluate(() => ({
        // What the settings, the app's dialog and its notices say
        text: ['.settings-updates-status', '.app-modal-overlay', '.app-toast']
            .flatMap((where) => [...document.querySelectorAll(where)].map((e) => e.textContent?.trim() ?? ''))
            .filter(Boolean)
            .join(' // '),
        buttons: [...document.querySelectorAll<HTMLButtonElement>('.settings-updates-actions button')]
            .filter((b) => !b.disabled)
            .map((b) => b.textContent?.trim() ?? ''),
    }));
async function updateTo(page: Page, wanted: RegExp | null, clickButton: RegExp | null, timeoutMs = 90_000) {
    if (!(await page.$('.settings-updates-actions'))) {
        await clickAsUser(page, 'button[aria-label="Einstellungen"], button[aria-label="Settings"]');
        await page.waitForSelector('.settings-updates-actions', { timeout: 10_000 });
    }
    if (clickButton) {
        const elsewhere = await page.evaluate((source) => {
            const modal = document.querySelector('.app-modal-overlay');
            return !!modal && ![...modal.querySelectorAll('button')].some((b) => new RegExp(source, 'u').test(b.textContent ?? ''));
        }, clickButton.source);
        if (elsewhere) {
            await shot(page, 'dialog-closed');
            await page.keyboard.press('Escape');
            await delay(600);
        }
        // A manual check also opens the app's own dialog over the settings: a person uses the button that lies on top.
        await clickFoundAsUser(
            page,
            (source) => {
                const all = [...document.querySelectorAll<HTMLElement>('button')].filter((b) =>
                    new RegExp(source, 'u').test(b.textContent ?? ''),
                );
                const onTop = (b: HTMLElement) => {
                    const { left, top, width, height } = b.getBoundingClientRect();
                    return width > 0 && b.contains(document.elementFromPoint(left + width / 2, top + height / 2));
                };
                return (
                    all.find((b) => b.closest('.app-modal-overlay')) ??
                    all.find((b) => b.closest('.settings-updates-actions') && onTop(b)) ??
                    all.find(onTop) ??
                    all.find((b) => b.closest('.settings-updates-actions'))
                );
            },
            clickButton.source,
            { description: `update button ${clickButton.source}`, timeoutMs: 15_000 },
        ).catch(async (error: unknown) => {
            await shot(page, 'button-out-of-reach');
            throw error;
        });
    }
    let last = '';
    const end = Date.now() + timeoutMs;
    while (wanted && Date.now() < end) {
        const now = await updateStatus(page);
        const line = `${now.text} [${now.buttons.join(' | ')}]`;
        if (line !== last) {
            log(`update: ${line}`);
            last = line;
        }
        if (wanted.test(line)) {
            await shot(page, 'update');
            return;
        }
        await delay(150);
    }
    if (wanted) {
        throw new Error(`Updater did not reach ${wanted.source}; last: ${last}`);
    }
}
const CHECK = /Nach Updates suchen|Check for Updates/u;
const DOWNLOAD = /Herunterladen|Download/u;
// Not the status bar's "restart to update": that one only opens the dialog.
const RESTART = /Installieren und neu starten|Install and Restart/u;
const updateSteps: Record<string, (page: Page) => Promise<void>> = {
    'update-check': (page) => updateTo(page, /\[.*(Herunterladen|Download)/u, CHECK),
    'update-none': (page) => updateTo(page, /neuesten Stand|die neueste Version|up to date/iu, CHECK),
    'update-download': (page) => updateTo(page, /\[.*(neu starten|Restart)/u, DOWNLOAD),
    'update-download-start': (page) => updateTo(page, /[1-9]\d? ?%/u, DOWNLOAD),
    'update-download-fails': (page) => updateTo(page, /fehlgeschlagen|failed|nicht erreichbar|konnte/u, DOWNLOAD, 150_000),
    async 'update-install'(page) {
        await updateTo(page, null, RESTART);
        await delay(1000); // the clicked dialog fades out
        for (let i = 0; i < 200; i++) {
            await delay(150);
            const now = await updateStatus(page).catch(() => null);
            if (!now) {
                log('the app closed its window');
                return;
            }
            const dialog = await page
                .$$eval('[role="dialog"], [role="alertdialog"]', (all) => all.map((d) => d.textContent?.trim()))
                .catch(() => []);
            if (dialog.length) {
                await shot(page, 'dialog');
                log(`dialog: ${JSON.stringify(dialog)}`);
                throw new Error('The app asked something before the restart');
            }
        }
        await shot(page, 'still-open');
        throw new Error('The app did not close within 30 s');
    },
};

const browser = await puppeteer.connect({ browserURL: `http://127.0.0.1:${port}`, defaultViewport: null });
const target = await browser.waitForTarget((t) => t.type() === 'page' && t.url().startsWith('evb-viewer://app/'), { timeout: 60_000 });
const page = (await target.page())!;
assert.ok(page);
await installPageEvaluationShims(page);
try {
    if (step === 'build') {
        for (const name of (
            process.env.DRILL_PARTS ??
            Object.keys(parts)
                .filter((name) => name !== 'structuredChanged')
                .join()
        ).split(',')) {
            await parts[name]!(page);
        }
        writeFileSync(join(out, 'tabs-before.json'), JSON.stringify(await tabs(page), null, 1));
    } else if (step === 'save') {
        await save(page);
    } else if (updateSteps[step]) {
        await updateSteps[step](page);
    } else {
        await shot(page, 'look');
        log(JSON.stringify(await tabs(page)));
    }
} catch (error) {
    await shot(page, 'FAILED').catch(() => undefined);
    log(`FAILED ${error instanceof Error ? error.stack : String(error)}`);
    process.exitCode = 1;
} finally {
    await browser.disconnect();
}
