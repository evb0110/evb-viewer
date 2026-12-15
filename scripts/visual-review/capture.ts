import { createHash } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import type { Browser, Locator, Page } from 'playwright';
import { LOCALE_MESSAGES } from '@i18n-app';
import {
    chooseViewerFile,
    collectConsoleProblems,
    openBrowserViewer,
    seedBrowserViewer,
    settleActiveOpen,
    waitForViewer,
} from '@tests/integration/browser/browserViewer';
import { inspectLayout } from './inspect';
import { FIXTURES } from './states';
import type { ICase } from './plan';

export function sha256(data: Buffer) {
    return createHash('sha256').update(data).digest('hex');
}

function openScene(browser: Browser, item: ICase) {
    const { profile, locale } = item;
    const { width, height, touch, theme, forcedColors } = profile;
    return browser.newContext({
        timezoneId: 'UTC',
        locale,
        viewport: { width, height },
        deviceScaleFactor: 1,
        isMobile: touch,
        hasTouch: touch,
        colorScheme: theme,
        forcedColors: forcedColors ? 'active' : 'none',
        reducedMotion: 'reduce',
    });
}

async function loadPdf(path: string) {
    const locked = path === FIXTURES.locked;
    const bytes = await readFile(path);
    const buffer = locked ? Buffer.from(bytes.toString('utf8'), 'base64') : bytes;
    return {
        fixture: { path, sha256: sha256(buffer) },
        file: {
            name: locked ? 'Annual report and supplementary material for contributors.pdf' : basename(path),
            buffer,
            mimeType: 'application/pdf',
        },
    };
}

async function reachState(page: Page, origin: string, item: ICase, chooseFiles: (label: string) => Promise<void>) {
    const { state, locale, profile } = item;
    const messages = LOCALE_MESSAGES[locale];
    const { theme, uiScale, forcedColors } = profile;
    await seedBrowserViewer(page, origin, { locale, theme, uiScale });
    await openBrowserViewer(page, origin);
    // The desktop reserves an empty status row until its workspace mounts.
    // The recent list can already look stable while that row is still blank.
    if (!profile.touch) {
        await page.getByRole('contentinfo').waitFor();
    }
    await page.waitForFunction(
        (expected) => {
            const root = document.documentElement;
            return (
                root.lang === expected.locale &&
                root.classList.contains(expected.theme) &&
                getComputedStyle(root).getPropertyValue('--app-ui-scale').trim() === expected.scale &&
                matchMedia('(forced-colors: active)').matches === expected.forcedColors
            );
        },
        { locale, theme, scale: uiScale === 'large' ? '1.25' : '1', forcedColors },
    );
    const fixture = state.fixture;
    if (fixture) {
        await chooseFiles(messages.toolbar.openPdf);
        if (fixture !== 'locked') {
            await settleActiveOpen(page);
            await page.locator('.page_container--rendered[data-page="1"]:not([aria-busy="true"]) canvas').first().waitFor();
            await waitForViewer(page);
        }
    }
    const witness = await state.show({ page, messages, compact: profile.touch, chooseFiles });
    await witness.waitFor();
    await page.mouse.move(0, 0);
    const replacesReader = state.replacesReader === 'always' || (state.replacesReader === 'compact' && profile.touch);
    const violations = fixture && fixture !== 'locked' && !replacesReader ? await waitForViewer(page) : [];
    return { witness, violations };
}

const SCREENSHOT_OPTIONS = { caret: 'initial' } as const;

async function stableImage(page: Page, witness: Locator) {
    // Playwright's temporary screenshot styles invalidate the paint between frames.
    // Apply them once. Keep the app's actual focus ring and remove only the dev overlay.
    // Forced colors can override a transparent caret. Keep it still without blurring the field.
    await page.addStyleTag({
        content: '[data-feedback-toolbar]{display:none!important} * {caret-color:transparent!important;caret-animation:manual!important}',
    });
    await page.evaluate(async () => {
        await document.fonts.ready;
    });
    await page.screenshot({ animations: 'disabled' });
    let previous: Buffer | undefined;
    for (let i = 0; i < 8; i++) {
        const image = await page.screenshot(SCREENSHOT_OPTIONS);
        if (previous?.equals(image)) {
            if (!(await witness.isVisible())) {
                throw new Error('The state disappeared during capture');
            }
            return image;
        }
        previous = image;
    }
    throw new Error('The viewport kept changing across eight screenshots');
}

export async function capture(browser: Browser, origin: string, out: string, item: ICase) {
    const context = await openScene(browser, item);
    try {
        const page = await context.newPage();
        page.setDefaultTimeout(20_000);
        const { id, profile, locale, state } = item;
        const notes = collectConsoleProblems(page);
        const fixtures: { path: string; sha256: string }[] = [];
        const base = {
            id,
            state: state.id,
            review: state.review,
            profile,
            locale,
            fixtures,
            notes,
        };
        try {
            const paths = state.fixture ? [FIXTURES[state.fixture]] : (state.files ?? []);
            const inputs = await Promise.all(paths.map(loadPdf));
            fixtures.push(...inputs.map((input) => input.fixture));
            const { witness, violations } = await reachState(page, origin, item, (label) =>
                chooseViewerFile(
                    page,
                    inputs.map((input) => input.file),
                    label,
                ),
            );
            const bytes = await stableImage(page, witness);
            notes.push(...violations, ...(await page.evaluate(inspectLayout)));
            const image = `images/${id}.png`;
            const aria = `accessibility/${id}.txt`;
            await writeFile(join(out, image), bytes);
            await writeFile(join(out, aria), await page.locator('body').ariaSnapshot());
            return { ...base, image, aria, sha256: sha256(bytes), error: null, diagnostic: null };
        } catch (error) {
            const diagnostic = `failures/${id}.png`;
            const bytes = await page.screenshot({ ...SCREENSHOT_OPTIONS, timeout: 3000 }).catch(() => null);
            if (bytes) {
                await writeFile(join(out, diagnostic), bytes);
            }
            return {
                ...base,
                image: null,
                aria: null,
                sha256: null,
                error: error instanceof Error ? error.message : String(error),
                diagnostic: bytes ? diagnostic : null,
            };
        }
    } finally {
        await context.close();
    }
}
export type TCapture = Awaited<ReturnType<typeof capture>>;
