import type { Locator, Page } from 'playwright';
import type { LOCALE_MESSAGES, TLocale } from '@i18n-app';

export const FIXTURES = {
    text: 'tests/fixtures/browser/rtl-ocr/saved-rtl-ocr.pdf',
    comments: 'tests/fixtures/electron/reader-highlight-replies.pdf',
    scan: 'tests/fixtures/electron/scans/reckendorf-1895-scan-2-pages.pdf',
    locked: 'tests/fixtures/electron/password-protected.pdf.b64',
} as const satisfies Readonly<Record<string, string>>;

interface IScene {
    readonly page: Page;
    readonly messages: (typeof LOCALE_MESSAGES)[TLocale];
    readonly compact: boolean;
    readonly chooseFiles: (label: string) => Promise<void>;
}

export interface IState {
    readonly id: string;
    readonly review: string;
    /** The reader cannot settle if this screen replaces its page track. */
    readonly replacesReader?: 'always' | 'compact';
    readonly fixture: keyof typeof FIXTURES | null;
    readonly files?: readonly string[];
    /** Return the visible witness that distinguishes this state from the previous screen. */
    readonly show: (scene: IScene) => Promise<Locator>;
}

function button(page: Page | Locator, name: string) {
    return page.getByRole('button', { name, exact: true });
}

// Commands move to the overflow menu at different widths and interface scales.
async function command({ page, messages }: IScene, name: string) {
    const direct = button(page, name);
    if (await direct.isVisible()) {
        await direct.click();
        return;
    }
    await button(page, messages.toolbar.moreTools).click();
    await page.getByRole('menuitem', { name, exact: true }).click();
    await page.getByRole('menu').waitFor({ state: 'hidden' });
}

// Start's rail becomes the app menu on a phone, which may name the entry differently.
async function startSection({ page, messages, compact }: IScene, name: string, menuName = name) {
    if (!compact) {
        await button(page.locator('.start-shell'), name).click();
        return;
    }
    await button(page, messages.toolbar.appMenu).click();
    await page.getByRole('menuitem', { name: menuName, exact: true }).click();
    await page.getByRole('menu').waitFor({ state: 'hidden' });
}

async function showSearch(scene: IScene, query: string) {
    const { page, messages, compact } = scene;
    if (compact) {
        await button(page, messages.menu.find).click();
    } else {
        await button(page, messages.toolbar.toggleSidebar).click();
        await page.getByRole('tab', { name: messages.sidebar.search, exact: true }).click();
    }
    const input = page.locator(compact ? '#editor-global-search-host input' : '.document-search-bar input:visible');
    await input.fill(query);
    await input.press('Enter');
}

async function printDialog(scene: IScene) {
    const { page, messages } = scene;
    await command(scene, messages.toolbar.print);
    return page.getByRole('dialog', { name: messages.print.title, exact: true });
}

async function ocrDialog(scene: IScene) {
    await command(scene, scene.messages.ocr.button);
    const dialog = scene.page.getByRole('dialog', { name: scene.messages.ocr.runTitle });
    await dialog.locator('.language-summary, .language-chip-toggle').first().waitFor();
    return dialog;
}

export const STATES = [
    {
        id: 'start',
        review: 'Check the empty file list, rail, primary action and disabled controls.',
        fixture: null,
        show: async ({ page, messages }) => page.getByText(messages.emptyState.noRecentFiles, { exact: true }),
    },
    {
        id: 'settings',
        review: 'Check the selected theme, interface size, labels and hint wrapping.',
        fixture: null,
        show: async (scene) => {
            const { page, messages } = scene;
            await startSection(scene, messages.toolbar.settings);
            return page.getByRole('textbox', { name: messages.settings.author, exact: true });
        },
    },
    {
        id: 'combine',
        review: 'Check the file drop area, file-type explanation and chooser.',
        fixture: null,
        show: async (scene) => {
            const { page, messages } = scene;
            await startSection(scene, messages.dialogs.combineFiles, messages.menu.combineFiles);
            return button(page, messages.combinePdf.chooseFiles);
        },
    },
    {
        id: 'combine-ready',
        review: 'Check filename truncation, file order and the placement of reorder and remove controls.',
        fixture: null,
        files: [FIXTURES.text, FIXTURES.scan, FIXTURES.comments],
        show: async (scene) => {
            const { page, messages, chooseFiles } = scene;
            await startSection(scene, messages.dialogs.combineFiles, messages.menu.combineFiles);
            await chooseFiles(messages.combinePdf.chooseFiles);
            return page.locator('[data-combine-row][aria-setsize="3"]').first();
        },
    },
    {
        id: 'password',
        review: 'Check the long filename, password field and dialog footer. No password is submitted.',
        fixture: 'locked',
        show: async ({ page, messages }) =>
            page.getByRole('dialog', { name: messages.errors.file.passwordPromptTitle }).locator('input[type=password]'),
    },
    {
        id: 'reader',
        review: 'Check the scanned text, page boundaries, toolbar and reading position.',
        fixture: 'text',
        show: async ({ page }) => page.locator('.page_container--rendered[data-page="1"] canvas').first(),
    },
    {
        id: 'tools',
        review: 'Check menu bounds, disabled actions, section dividers and keyboard selection.',
        fixture: 'text',
        show: async ({ page, messages, compact }) => {
            const name = compact ? messages.toolbar.moreTools : messages.toolbar.appMenu;
            await button(page, name).click();
            const menu = page.getByRole('menu', { name, exact: true });
            await menu.waitFor();
            await page.keyboard.press('Home');
            return menu.locator('[role=menuitem]:focus');
        },
    },
    {
        id: 'pages',
        review: 'Check thumbnail proportions, selected page and page action controls.',
        fixture: 'text',
        show: async ({ page, messages }) => {
            await button(page, messages.toolbar.toggleSidebar).click();
            const thumbnail = page.locator('[data-thumbnail-page="1"]');
            await thumbnail.getByRole('button').click();
            return page.locator('[data-thumbnail-page="1"][aria-selected=true] canvas');
        },
    },
    {
        id: 'search',
        review: 'Check the active highlight against the Arabic word السلام and the result text.',
        fixture: 'text',
        show: async (scene) => {
            await showSearch(scene, 'السلام');
            if (!scene.compact) {
                await scene.page.locator('.document-search-result:visible').click();
            }
            return scene.page.locator('.pdf-search-highlight--current').filter({ hasText: 'السلام' }).first();
        },
    },
    {
        id: 'search-empty',
        review: 'Check the no-results message and whether search controls remain usable.',
        fixture: 'text',
        show: async (scene) => {
            await showSearch(scene, 'no-matches');
            return scene.page.getByText(scene.messages.searchResults.noResults, { exact: true }).filter({ visible: true }).first();
        },
    },
    {
        id: 'annotations',
        review: 'Check replies, annotation styles and alignment with the yellow highlight.',
        fixture: 'comments',
        show: async ({ page, messages }) => {
            await button(page, messages.toolbar.toggleSidebar).click();
            await page.getByRole('tab', { name: messages.sidebar.annotations, exact: true }).click();
            return page.getByTestId('document-sidebar').getByText('Reader reply on highlight', { exact: true });
        },
    },
    {
        id: 'text-review',
        replacesReader: 'compact',
        review: 'Check the direction of OCR paragraphs, panel controls and the reading area.',
        fixture: 'text',
        show: async (scene) => {
            await command(scene, scene.messages.textReview.title);
            return scene.page.getByTestId('text-review').getByRole('textbox').first();
        },
    },
    {
        id: 'crop',
        review: 'Check the crop preview, units, margin values and page-range controls after a drag.',
        fixture: 'text',
        show: async (scene) => {
            const { page, messages } = scene;
            await command(scene, messages.toolbar.crop);
            await page.locator('.crop-overlay.is-active').waitFor();
            const rect = await page.locator('.page_container--rendered[data-page="1"]').boundingBox();
            if (!rect) {
                throw new Error('The first page is not visible for cropping');
            }
            await page.mouse.move(rect.x + rect.width * 0.15, rect.y + rect.height * 0.3);
            await page.mouse.down();
            await page.mouse.move(rect.x + rect.width * 0.85, rect.y + rect.height * 0.72, { steps: 5 });
            await page.mouse.up();
            return page.getByRole('dialog', { name: messages.crop.dialogTitle, exact: true }).locator('.crop-preview-area');
        },
    },
    {
        id: 'print',
        review: 'Check long layout choices, orientation and the print summary.',
        fixture: 'text',
        show: async (scene) => button(await printDialog(scene), scene.messages.print.layoutFacingFirstSingle),
    },
    {
        id: 'print-error',
        review: 'Check the invalid range, disabled Print action and keyboard focus on the selected layout.',
        fixture: 'text',
        show: async (scene) => {
            const dialog = await printDialog(scene);
            const input = dialog.getByRole('textbox', { name: scene.messages.print.scopeRange, exact: true });
            await input.fill('7-');
            await input.press('Tab');
            return dialog.getByText(scene.messages.print.invalidRange, { exact: true });
        },
    },
    {
        id: 'ocr',
        review: 'Check scope, recognition options and action labels. No models are downloaded.',
        fixture: 'scan',
        show: ocrDialog,
    },
    {
        id: 'ocr-languages',
        review: 'Check the focused language search prompt, language choices and pinned footer after scrolling.',
        fixture: 'scan',
        show: async (scene) => {
            const dialog = await ocrDialog(scene);
            const summary = dialog.locator('.language-summary');
            if (await summary.isVisible()) {
                await summary.click();
            }
            const input = scene.page.getByRole('textbox', { name: scene.messages.ocr.languagePicker.searchPlaceholder, exact: true });
            await input.click();
            return input.and(scene.page.locator(':focus'));
        },
    },
    {
        id: 'cleanup',
        replacesReader: 'always',
        review: 'Check the cleaned preview, page indicators and inspector after detection.',
        fixture: 'scan',
        show: async (scene) => {
            await command(scene, scene.messages.scanCleanup.button);
            const preview = scene.page
                .locator(
                    '.scan-cleanup-surface[data-detection-status="completed"] .cleaned-outputs img.preview-pixel:not(.is-outgoing):not(.is-incoming)',
                )
                .first();
            await preview.waitFor({ timeout: 60_000 });
            await preview.evaluate(async (image: HTMLImageElement) => image.decode());
            return preview;
        },
    },
] as const satisfies readonly IState[];
