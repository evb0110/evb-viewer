import {clickAsUser} from '@tests/e2e/electron/helpers/userInput';
import {describe, expect, it} from 'vitest';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {createMultiPageTextFixturePdf} from '@tests/e2e/electron/helpers/fixtures';
import {openPdfInApp, waitForPdfLoaded} from '@tests/e2e/electron/helpers/viewerCore';
import type {Page} from 'puppeteer-core';

const sessions = createElectronE2ESessionFixture({sessionName: () => `e2e-empty-workspace-toolbar-${Date.now()}`});

async function readToolbar(page: Page) {
    return page.evaluate(() => {
        const toolbar = document.querySelector<HTMLElement>('#editor-global-toolbar-host [role="toolbar"]');
        const rect = toolbar?.getBoundingClientRect();
        const controls = Array.from(toolbar?.querySelectorAll<HTMLElement>('button, input') ?? [])
            .filter((element) => {
                const r = element.getBoundingClientRect();
                return r.width > 0 && r.height > 0 && getComputedStyle(element).visibility !== 'hidden';
            })
            .map((element) => ({
                disabled: 'disabled' in element ? (element as HTMLButtonElement).disabled : false,
                label: element.getAttribute('aria-label') ?? element.getAttribute('title') ?? '',
                text: element.textContent?.trim() ?? '',
                left: Math.round(element.getBoundingClientRect().left),
            }));
        const rightControls = Array.from(
            document.querySelectorAll<HTMLElement>(
                '#editor-global-toolbar-host button[aria-label*="Assistant"], #editor-global-toolbar-host button[aria-label*="Settings"]',
            ),
        ).map((element) => {
            const r = element.getBoundingClientRect();
            return {
                label: element.getAttribute('aria-label'),
                right: Math.round(r.right),
            };
        });
        return {
            height: rect ? Math.round(rect.height) : 0,
            viewportWidth: window.innerWidth,
            controls,
            rightControls,
        };
    });
}

// Resize the real window, then read the toolbar once its collapse tier has
// settled for the new width.
async function readToolbarAtWidth(session: ReturnType<typeof sessions.getSession>, width: number) {
    await session.command('windowResize', [width, 700]);
    await expect.poll(() => session.page.evaluate(() => window.innerWidth)).toBe(width);
    await session.page.evaluate(
        () =>
            new Promise((resolve) => {
                requestAnimationFrame(() => requestAnimationFrame(resolve));
            }),
    );
    return readToolbar(session.page);
}

describe('empty workspace toolbar contract', () => {
    it('keeps document controls visible and disabled, without shifting the toolbar when a document opens', async () => {
        const session = sessions.getSession();
        await session.page.waitForSelector('#editor-global-toolbar-host [role="toolbar"]', {timeout: 20_000});
        // A wide window shows every inline control; the 900 px baseline collapses some.
        const emptyWide = await readToolbarAtWidth(session, 1600);
        const empty = await readToolbarAtWidth(session, 900);

        const pdfPath = await createMultiPageTextFixturePdf(`empty-toolbar-${Date.now()}.pdf`, 2);
        await openPdfInApp(session.page, pdfPath);
        await waitForPdfLoaded(session.page);
        const documentToolbar = await readToolbar(session.page);
        const documentWide = await readToolbarAtWidth(session, 1600);

        expect(empty.height, 'empty workspace must render the document toolbar row').toBeGreaterThan(0);
        const expectedLabels = ['Toggle Sidebar', 'Save', 'Print', 'Undo', 'Redo'];
        for (const label of expectedLabels) {
            const control = empty.controls.find((item) => item.label === label || item.text === label);
            expect(control, `${label} must be visible in the empty workspace`).toBeTruthy();
            expect(control?.disabled, `${label} is disabled without a document`).toBe(true);
        }
        expect(
            empty.controls.some((item) => /page/i.test(`${item.label} ${item.text}`)),
            'page navigation is visible',
        ).toBe(true);
        expect(
            empty.controls.some((item) => /zoom|fit width|fit height|%/i.test(`${item.label} ${item.text}`)),
            'zoom is visible',
        ).toBe(true);
        expect(empty.rightControls.length).toBeGreaterThan(0);
        expect(empty.viewportWidth, 'measure the supported 900 px window after its native bounds settle').toBe(900);
        expect(documentToolbar.viewportWidth, 'opening a document must keep the same settled window width').toBe(900);
        expect(documentToolbar.height).toBe(empty.height);
        expect(
            documentToolbar.controls.map((item) => item.left),
            'opening a document must not add, remove or move toolbar controls',
        ).toEqual(empty.controls.map((item) => item.left));
        expect(documentWide.viewportWidth).toBe(1600);
        expect(
            documentWide.controls.map((item) => item.left),
            'opening a document must not add, remove or move controls in a wide window',
        ).toEqual(emptyWide.controls.map((item) => item.left));
        expect(documentToolbar.rightControls.map((item) => item.label)).toEqual(empty.rightControls.map((item) => item.label));
        expect(documentToolbar.rightControls.map((item) => item.right)).toEqual(empty.rightControls.map((item) => item.right));
    }, 90_000);

    it('sheds one toolbar cluster per tier across narrow desktop widths without overflowing or emptying the bar', async () => {
        const session = sessions.getSession();
        await session.page.waitForSelector('#editor-global-toolbar-host [role="toolbar"]', {timeout: 20_000});
        const previousAssistantEnabled = await session.page.evaluate(async () => {
            const api = (
                window as Window & {
                    electronAPI?: {
                        settings: {
                            get: () => Promise<{assistantPanelEnabled?: boolean}>;
                            save: (patch: {assistantPanelEnabled: boolean}) => Promise<unknown>;
                        };
                    };
                }
            ).electronAPI;
            const current = await api!.settings.get();
            await api!.settings.save({assistantPanelEnabled: true});
            return current.assistantPanelEnabled === true;
        });
        try {
            await session.page.reload({waitUntil: 'domcontentloaded'});
            await session.page.waitForSelector('#editor-global-toolbar-host [role="toolbar"]', {timeout: 20_000});
            const pdfPath = await createMultiPageTextFixturePdf(`toolbar-collapse-tiers-${Date.now()}.pdf`, 4);
            await openPdfInApp(session.page, pdfPath);
            await waitForPdfLoaded(session.page);

            const readState = async (width: number) => {
                await readToolbarAtWidth(session, width);
                const state = await session.page.evaluate(() => {
                    const toolbar = document.querySelector<HTMLElement>('#editor-global-toolbar-host [role="toolbar"]');
                    const shell = toolbar?.closest<HTMLElement>('.editor-global-toolbar-shell');
                    const inline = Array.from(shell?.querySelectorAll<HTMLElement>('button[aria-label]') ?? [])
                        .filter((button) => {
                            const rect = button.getBoundingClientRect();
                            return rect.width > 8 && rect.height > 8 && getComputedStyle(button).visibility !== 'hidden';
                        })
                        .map((button) => ({
                            label: button.getAttribute('aria-label') ?? '',
                            right: button.getBoundingClientRect().right,
                        }));
                    return {
                        layout: toolbar?.dataset.toolbarLayout ?? '',
                        overflow: toolbar ? Math.round(toolbar.scrollWidth - toolbar.clientWidth) : -1,
                        clipped: inline.filter((button) => button.right > window.innerWidth + 1).map((button) => button.label),
                        inlineLabels: inline.map((button) => button.label),
                    };
                });
                await clickAsUser(session.page, 'button[aria-label="More tools"]');
                await session.page.waitForSelector('.overflow-menu [role="menuitem"]', {timeout: 5_000});
                const menuLabels = await session.page.$$eval('.overflow-menu [role="menuitem"]', (items) =>
                    items.map((item) => (item.textContent ?? '').trim().replace(/\s+/g, ' ')),
                );
                await session.page.keyboard.press('Escape');
                return {
                    ...state,
                    menuLabels,
                };
            };

            const expectStep = (
                state: Awaited<ReturnType<typeof readState>>,
                expectedInline: string[],
                expectedCollapsed: Array<{inlineLabel: string; menuPrefix: string}>,
            ) => {
                const evidence = JSON.stringify(state);
                expect(state.layout, evidence).toBe('desktop-assistant');
                expect(state.overflow, evidence).toBeLessThanOrEqual(1);
                expect(state.clipped, evidence).toEqual([]);
                for (const label of expectedInline) {
                    expect(state.inlineLabels, evidence).toContain(label);
                }
                for (const item of expectedCollapsed) {
                    expect(state.inlineLabels, evidence).not.toContain(item.inlineLabel);
                    expect(
                        state.menuLabels.some((menuLabel) => menuLabel.startsWith(item.menuPrefix)),
                        `${item.menuPrefix} must move to More tools: ${evidence}`,
                    ).toBe(true);
                }
            };

            // 1000 px: region tools (Screenshot/Crop) collapse while interaction tools (Hand/Text Select) stay inline.
            expectStep(
                await readState(1000),
                ['Save', 'Print', 'Undo', 'Redo', 'Zoom Out', 'Zoom In', 'Hand Tool', 'Text Select'],
                [
                    {inlineLabel: 'Screenshot', menuPrefix: 'Screenshot'},
                    {inlineLabel: 'Crop Pages', menuPrefix: 'Crop'},
                ],
            );

            // 832 px (half-screen desktop): Undo/Redo collapse while Save, Print, and Zoom +/- stay inline.
            expectStep(
                await readState(832),
                ['Toggle Sidebar', 'Save', 'Print', 'Zoom Out', 'Zoom In', 'Settings'],
                [
                    {inlineLabel: 'Hand Tool', menuPrefix: 'Hand Tool'},
                    {inlineLabel: 'Undo', menuPrefix: 'Undo'},
                    {inlineLabel: 'Redo', menuPrefix: 'Redo'},
                ],
            );

            // 740 px: Save/Print collapse while Zoom +/- still stay inline.
            expectStep(
                await readState(740),
                ['Toggle Sidebar', 'Zoom Out', 'Zoom In', 'Settings'],
                [
                    {inlineLabel: 'Save', menuPrefix: 'Save'},
                    {inlineLabel: 'Print', menuPrefix: 'Print'},
                ],
            );

            // 640 px: Zoom +/- collapse while shell controls (Sidebar, Settings) remain inline.
            const at640 = await readState(640);
            expectStep(at640, ['Toggle Sidebar', 'Settings'], []);
            expect(at640.inlineLabels).not.toContain('Zoom Out');
            expect(at640.inlineLabels).not.toContain('Zoom In');
        } finally {
            await session.page.evaluate(async (restore) => {
                await (
                    window as Window & {
                        electronAPI?: {
                            settings: {
                                save: (patch: {assistantPanelEnabled: boolean}) => Promise<unknown>;
                            };
                        };
                    }
                ).electronAPI!.settings.save({assistantPanelEnabled: restore});
            }, previousAssistantEnabled);
            await readToolbarAtWidth(session, 900);
        }
    });
});

// I1, #1608: the real tab menu must acknowledge a rejected clipboard write.
// This is the one real-app regression for the shared clipboard/shell pattern.
it('#1608 shows feedback when Copy path is denied by the clipboard', async () => {
    const session = sessions.getSession();
    const pdfPath = await createMultiPageTextFixturePdf(`clipboard-failure-${Date.now()}.pdf`, 1);
    await openPdfInApp(session.page, pdfPath);
    await waitForPdfLoaded(session.page);
    await session.page.evaluate(() => {
        const clipboard = navigator.clipboard;
        Object.defineProperty(clipboard, '__step1608OriginalWriteText', {
            value: Object.getOwnPropertyDescriptor(clipboard, 'writeText'),
            configurable: true,
        });
        Object.defineProperty(clipboard, 'writeText', {
            configurable: true,
            value: async () => {
                throw new DOMException('Clipboard write denied for #1608', 'NotAllowedError');
            },
        });
    });
    try {
        await clickAsUser(session.page, '.tab.is-active[data-tab-id]', {button: 'right'});
        await clickAsUser(session.page, '[data-tab-command="copy-path"]');
        await expect
            .poll(
                () =>
                    session.page.$$eval('[role="status"], [role="alert"]', (nodes) =>
                        nodes.map((node) => node.textContent ?? '').join(' '),
                    ),
                {timeout: 1_000},
            )
            .toMatch(
                /(?:failed|unable|could not|denied|not allowed).*(?:cop|clipboard)|(?:cop|clipboard).*(?:failed|unable|could not|denied|not allowed)/i,
            );
    } finally {
        await session.page.evaluate(() => {
            const original = Reflect.get(navigator.clipboard, '__step1608OriginalWriteText');
            if (original) {
                Object.defineProperty(navigator.clipboard, 'writeText', original);
            } else {
                Reflect.deleteProperty(navigator.clipboard, 'writeText');
            }
            Reflect.deleteProperty(navigator.clipboard, '__step1608OriginalWriteText');
        });
    }
});

interface IFocusRingState {
    matchesSelector: boolean;
    focusVisible: boolean;
    outlineStyle: string;
    hasVisibleInsetRing: boolean;
    radii: [number, number, number, number];
    containerInnerRadius: number | null;
}

async function readActiveFocusRing(page: Page, selector: string, containerSelector?: string): Promise<IFocusRingState> {
    return page.evaluate(
        (sel, containerSel) => {
            const active = document.activeElement;
            if (!(active instanceof HTMLElement) || !active.matches(sel)) {
                return {
                    matchesSelector: false,
                    focusVisible: false,
                    outlineStyle: '',
                    hasVisibleInsetRing: false,
                    radii: [0, 0, 0, 0] as [number, number, number, number],
                    containerInnerRadius: null,
                };
            }
            const style = getComputedStyle(active);
            const boxShadow = style.boxShadow;
            const spreadMatch = boxShadow.match(/0px\s+0px\s+0px\s+(\d+(?:\.\d+)?)px/);
            const spread = spreadMatch ? Number.parseFloat(spreadMatch[1] ?? '0') : 0;
            const isTransparent = /\/\s*0(?:\.0+)?\)/.test(boxShadow) || /rgba\([^)]*,\s*0(?:\.0+)?\)/.test(boxShadow);
            const hasVisibleInsetRing = boxShadow.includes('inset') && spread >= 0.9 && !isTransparent;
            let containerInnerRadius: number | null = null;
            if (containerSel) {
                const container = active.closest<HTMLElement>(containerSel);
                if (container) {
                    const cs = getComputedStyle(container);
                    const outer = Number.parseFloat(cs.borderTopLeftRadius) || 0;
                    const border = Number.parseFloat(cs.borderTopWidth) || 0;
                    containerInnerRadius = Math.max(0, outer - border);
                }
            }
            return {
                matchesSelector: true,
                focusVisible: active.matches(':focus-visible'),
                outlineStyle: style.outlineStyle,
                hasVisibleInsetRing,
                radii: [
                    Number.parseFloat(style.borderTopLeftRadius) || 0,
                    Number.parseFloat(style.borderTopRightRadius) || 0,
                    Number.parseFloat(style.borderBottomRightRadius) || 0,
                    Number.parseFloat(style.borderBottomLeftRadius) || 0,
                ] as [number, number, number, number],
                containerInnerRadius,
            };
        },
        selector,
        containerSelector,
    );
}

async function tabUntilFocused(page: Page, selector: string, direction: 'forward' | 'backward' = 'forward', maxSteps = 30) {
    const visited: string[] = [];
    for (let step = 0; step < maxSteps; step += 1) {
        if (direction === 'backward') {
            await page.keyboard.down('Shift');
            await page.keyboard.press('Tab');
            await page.keyboard.up('Shift');
        } else {
            await page.keyboard.press('Tab');
        }
        const info = await page.evaluate((sel) => {
            const active = document.activeElement;
            if (!(active instanceof HTMLElement)) {
                return {
                    matched: false,
                    desc: String(active?.tagName ?? 'null'),
                };
            }
            return {
                matched: active.matches(sel),
                desc: `${active.tagName.toLowerCase()}.${Array.from(active.classList).slice(0, 2).join('.')}[aria-label=${active.getAttribute('aria-label') ?? ''}]`,
            };
        }, selector);
        if (info.matched) {
            return;
        }
        visited.push(info.desc);
    }
    throw new Error(
        `Keyboard Tab (${direction}) did not reach ${selector} within ${maxSteps} steps; visited: ${visited.slice(0, 8).join(' -> ')}`,
    );
}

async function expectPaintedInsetFocus(
    page: Page,
    selector: string,
    expectedCorners: readonly [boolean, boolean, boolean, boolean],
    containerSelector?: string,
) {
    await expect
        .poll(() => readActiveFocusRing(page, selector, containerSelector), {timeout: 2_000})
        .toMatchObject({
            matchesSelector: true,
            focusVisible: true,
            outlineStyle: 'none',
            hasVisibleInsetRing: true,
        });
    const state = await readActiveFocusRing(page, selector, containerSelector);
    const targetRadius = state.containerInnerRadius;
    for (let i = 0; i < 4; i += 1) {
        if (expectedCorners[i]) {
            if (targetRadius !== null) {
                expect(
                    Math.abs((state.radii[i] ?? 0) - targetRadius),
                    `${selector} corner[${i}] should match inner radius ${targetRadius}`,
                ).toBeLessThanOrEqual(1.5);
            } else {
                expect(state.radii[i], `${selector} corner[${i}] should be rounded`).toBeGreaterThan(0);
            }
        } else {
            expect(state.radii[i], `${selector} corner[${i}] should stay square`).toBe(0);
        }
    }
}

async function focusPageDisplayByKeyboard(page: Page) {
    await clickAsUser(page, '.page-controls-display');
    await expect
        .poll(() => page.evaluate(() => document.activeElement?.classList.contains('page-controls-inline-input') === true), {
            timeout: 2_000,
        })
        .toBe(true);
    await page.keyboard.press('Escape');
    await expect
        .poll(() => page.evaluate(() => document.activeElement?.matches('.page-controls-display') === true), {timeout: 2_000})
        .toBe(true);
}

it('paints rounded inset focus rings aligned with container corners via keyboard Tab', async () => {
    const session = sessions.getSession();
    const pdfPath = await createMultiPageTextFixturePdf(`rounded-outlines-${Date.now()}.pdf`, 5);
    await openPdfInApp(session.page, pdfPath);
    await waitForPdfLoaded(session.page);

    await readToolbarAtWidth(session, 1440);
    // Open sidebar, jump to middle page 3 via thumbnail so Back, First/Prev, and Next/Last are all enabled, then switch to Search.
    await clickAsUser(session.page, 'button[aria-label*="Sidebar" i]');
    await session.page.waitForSelector('[data-document-thumbnail-item]:nth-of-type(3)', {timeout: 10_000});
    await clickAsUser(session.page, '[data-document-thumbnail-item]:nth-of-type(3)');
    await clickAsUser(session.page, '.app-sidebar-shell__tabs-trigger[id*="search" i], [role="tab"][aria-label*="Search" i]');
    await session.page.waitForSelector('.search-toggle-group .search-toggle', {timeout: 10_000});

    // Tab forward from search input through the search toggle segmented group.
    await clickAsUser(session.page, '.document-search-bar input');
    await tabUntilFocused(session.page, '.search-toggle-group .search-toggle:first-child');
    await expectPaintedInsetFocus(
        session.page,
        '.search-toggle-group .search-toggle:first-child',
        [true, false, false, true],
        '.search-toggle-group',
    );
    await tabUntilFocused(session.page, '.search-toggle-group .search-toggle:nth-child(2)');
    await expectPaintedInsetFocus(
        session.page,
        '.search-toggle-group .search-toggle:nth-child(2)',
        [false, false, false, false],
        '.search-toggle-group',
    );
    await tabUntilFocused(session.page, '.search-toggle-group .search-toggle:last-child');
    await expectPaintedInsetFocus(
        session.page,
        '.search-toggle-group .search-toggle:last-child',
        [false, true, true, false],
        '.search-toggle-group',
    );

    // Focus page display by opening & cancelling inline edit with Escape, then Tab through toolbar groups.
    await focusPageDisplayByKeyboard(session.page);
    await tabUntilFocused(session.page, '.zoom-controls .zoom-controls-item:first-child button');
    await expectPaintedInsetFocus(
        session.page,
        '.zoom-controls .zoom-controls-item:first-child button',
        [true, false, false, true],
        '.zoom-controls',
    );
    await tabUntilFocused(session.page, '.zoom-controls .zoom-controls-item:last-child button');
    await expectPaintedInsetFocus(
        session.page,
        '.zoom-controls .zoom-controls-item:last-child button',
        [false, true, true, false],
        '.zoom-controls',
    );
    await tabUntilFocused(session.page, '.toolbar-icon-button');
    await expectPaintedInsetFocus(session.page, '.toolbar-icon-button', [true, true, true, true]);

    // Walk backward across page-controls, nav-history, save-split trigger, and active tab.
    await tabUntilFocused(session.page, '.page-controls .page-controls-item:first-child button', 'backward');
    await expectPaintedInsetFocus(
        session.page,
        '.page-controls .page-controls-item:first-child button',
        [true, false, false, true],
        '.page-controls',
    );
    await tabUntilFocused(session.page, '.toolbar-nav-history .toolbar-nav-history-item:first-child button', 'backward');
    await expectPaintedInsetFocus(
        session.page,
        '.toolbar-nav-history .toolbar-nav-history-item:first-child button',
        [true, false, false, true],
        '.toolbar-nav-history',
    );
    await tabUntilFocused(session.page, '.save-split.is-primary-disabled .save-split-trigger', 'backward');
    await expectPaintedInsetFocus(session.page, '.save-split.is-primary-disabled .save-split-trigger', [true, true, true, true]);
    await tabUntilFocused(session.page, '.tab.is-active', 'backward');
    await expectPaintedInsetFocus(session.page, '.tab.is-active', [true, true, false, false]);

    // Close sidebar and narrow to 460 px: zoom +/- steps and page edge buttons collapse, so remaining outer segments take the inner radius.
    await clickAsUser(session.page, 'button[aria-label*="Sidebar" i]');
    await readToolbarAtWidth(session, 460);
    await clickAsUser(session.page, '.page-controls .page-controls-item:nth-child(4) button');
    await expect
        .poll(() =>
            session.page.evaluate(() => {
                const prev = document.querySelector<HTMLButtonElement>('.page-controls .page-controls-item:nth-child(2) button');
                const next = document.querySelector<HTMLButtonElement>('.page-controls .page-controls-item:nth-child(4) button');
                return {prevDisabled: prev?.disabled ?? true, nextDisabled: next?.disabled ?? true};
            }),
        )
        .toEqual({prevDisabled: false, nextDisabled: false});
    await focusPageDisplayByKeyboard(session.page);
    await tabUntilFocused(session.page, '.page-controls .page-controls-item:nth-child(2) button', 'backward');
    await expectPaintedInsetFocus(
        session.page,
        '.page-controls .page-controls-item:nth-child(2) button',
        [true, false, false, true],
        '.page-controls',
    );
    await tabUntilFocused(session.page, '.page-controls .page-controls-item:nth-child(4) button');
    await expectPaintedInsetFocus(
        session.page,
        '.page-controls .page-controls-item:nth-child(4) button',
        [false, true, true, false],
        '.page-controls',
    );
    await tabUntilFocused(session.page, '.zoom-controls .zoom-controls-display');
    await expectPaintedInsetFocus(session.page, '.zoom-controls .zoom-controls-display', [true, true, true, true], '.zoom-controls');
});
