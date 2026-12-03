import {resolve} from 'node:path';
import {describe, expect, it} from 'vitest';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {activateMenuItemAsUser, clickAsUser, revealForPointer} from '@tests/e2e/electron/helpers/userInput';
import {openPdfInApp, waitForPdfLoaded} from '@tests/e2e/electron/helpers/viewerCore';
import type {IE2EWindow} from '@tests/e2e/electron/helpers/e2EWindow';
import {waitForAnimationFrames} from '@tests/e2e/electron/helpers/viewerVirtualizationContract';
import {createLargeAssistantImage} from '@tests/fixtures/electron/createLargeAssistantImage';

// Opening the picker must discover both providers before the first model turn.
describe('Electron E2E - assistant model discovery', () => {
    const fixture = createElectronE2ESessionFixture({
        sessionName: () => `e2e-assistant-model-picker-${Date.now()}`,
        timeoutMs: 60_000,
        isolateAssistantTools: true,
        extraEnv: {CODEX_CLI_PATH: resolve(`tests/fixtures/electron/codex-model-picker.${process.platform === 'win32' ? 'cmd' : 'mjs'}`)},
    });

    async function openAssistantDocument() {
        const {page} = fixture.getSession();
        await page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
        });
        await page.reload();
        await openPdfInApp(page, resolve('tests/fixtures/release/packaged-core-smoke.pdf'));
        await waitForPdfLoaded(page);
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
        await clickAsUser(page, '.composer-input');
        return page;
    }

    it('shows the installed setup’s reported models and a runnable default without inserting Sol 6.1', async () => {
        const page = await openAssistantDocument();
        const inputInset = await page.$eval('.composer-input', (input) => {
            const style = getComputedStyle(input);
            return input.clientLeft + Number.parseFloat(style.paddingLeft);
        });
        expect(inputInset, 'Composer text should have a compact inline inset').toBeLessThanOrEqual(12);
        await clickAsUser(page, '.picker-trigger');
        await page.waitForSelector('[data-rail-tab="codex"]:not(:disabled)', {visible: true});
        await clickAsUser(page, '[data-rail-tab="codex"]');
        await page.waitForFunction(() =>
            [...document.querySelectorAll('[role="option"]')].some((row) => /GPT-\d+(?:\.\d+)?-Astra/.test(row.textContent ?? '')),
        );
        const rowLabels = () =>
            page.evaluate(() =>
                [...document.querySelectorAll('[data-model-picker-content] [role="option"]')].map(
                    (row) => row.querySelector('.row-name')?.firstChild?.textContent ?? row.textContent?.trim() ?? '',
                ),
            );
        // Older releases fold under "Show more", as in T3 Code; the reported current models list first.
        expect(await rowLabels()).toEqual(['GPT-6-Astra', 'GPT-6-Luna', 'Show more']);
        // The reasoning column lists the selected model's levels with its default marked.
        expect(await page.$$eval('[data-model-picker-effort] .effort-label', (labels) => labels.map((label) => label.textContent))).toEqual(
            ['Low', 'Medium', 'High', 'Extra High', 'Max', 'Ultra'],
        );
        // Keyboard: the levels and speeds are radio groups, so the arrows select; the star is no part of an option.
        const triggerLabel = () => page.$eval('.picker-trigger', (button) => button.getAttribute('aria-label') ?? '');
        expect(await triggerLabel()).toBe('Codex · GPT-6-Astra · Medium · Standard');
        expect(await page.$$eval('[data-model-picker-content] [role="option"] button', (buttons) => buttons.length)).toBe(0);
        await clickAsUser(page, '[data-model-picker-effort] [data-effort-level][aria-checked="true"]');
        await page.keyboard.press('ArrowDown');
        await page.waitForFunction(
            () => document.querySelector('.picker-trigger')?.getAttribute('aria-label') === 'Codex · GPT-6-Astra · High · Standard',
        );
        expect(await page.$$eval('.speed-segment', (segments) => segments.map((segment) => (segment as HTMLElement).tabIndex))).toEqual([
            0, -1,
        ]);
        await clickAsUser(page, '.speed-segment[aria-checked="true"]');
        await page.keyboard.press('ArrowRight');
        await page.waitForFunction(
            () => document.querySelector('.picker-trigger')?.getAttribute('aria-label') === 'Codex · GPT-6-Astra · High · Fast',
        );
        // Back to the defaults, which the later tests send with.
        await page.keyboard.press('ArrowLeft');
        await clickAsUser(page, '[data-model-picker-effort] [data-effort-id="medium"]');
        await page.waitForFunction(
            () => document.querySelector('.picker-trigger')?.getAttribute('aria-label') === 'Codex · GPT-6-Astra · Medium · Standard',
        );
        await clickAsUser(page, '[data-model-picker-content] .picker-row.is-more');
        const codex = await rowLabels();
        expect(codex).toEqual([
            'GPT-6-Astra',
            'GPT-6-Luna',
            'GPT-6-Sol',
            'GPT-5.6-Sol',
            'GPT-5.6-Terra',
            'GPT-5.6-Luna',
            'GPT-5.5',
            'Show less',
        ]);
        expect(codex).not.toContain('GPT-6.1-Sol');
        const state = await page.evaluate(async () => (window as IE2EWindow).electronAPI!.agent.getAssistantState());
        const setup = state.instances.find((instance) => instance.id === 'codex')!;
        expect(setup.models.some((model) => model.id === setup.defaultModel)).toBe(true);
        expect(await page.$('.assistant-message.is-user')).toBeNull();
        await clickAsUser(page, '[data-model-picker-effort] [role="radio"]');
        await page.keyboard.press('ArrowDown');
        expect
            .soft(
                await page.$eval('[data-model-picker-effort] [data-effort-id="medium"]', (row) => row.getAttribute('aria-checked')),
                'Effort arrow navigation selects the next reported level',
            )
            .toBe('true');
        await clickAsUser(page, '.speed-segment[aria-checked="true"]');
        await page.keyboard.press('ArrowRight');
        expect
            .soft(
                await page.$eval('.speed-segment:last-child', (row) => row.getAttribute('aria-checked')),
                'Speed arrow navigation selects Fast',
            )
            .toBe('true');
        expect
            .soft(
                await page.$$eval(
                    '.speed-segment',
                    (rows) => rows.filter((row) => row instanceof HTMLElement && row.tabIndex === 0).length,
                ),
                'Each radio group has one tab stop',
            )
            .toBe(1);
        await page.keyboard.press('ArrowRight');
        expect
            .soft(
                await page.$eval('.speed-segment:first-child', (row) => row.getAttribute('aria-checked')),
                'Speed navigation wraps to Standard',
            )
            .toBe('true');
        await fixture.getSession().command('screenshot', ['assistant-keyboard-radio-choices']);
        const pickerLayout = await page.evaluate(() => {
            const measure = (selector: string) => {
                const element = document.querySelector(selector);
                if (!element) {
                    throw new Error(`Missing ${selector}`);
                }
                const bounds = element.getBoundingClientRect();
                return {top: bounds.top, bottom: bounds.bottom, height: bounds.height, scrollTop: element.scrollTop};
            };
            return {
                efforts: measure('[data-model-picker-effort]'),
                speed: measure('.picker-footer'),
                body: measure('.picker-body'),
                models: measure('[data-model-picker-content]'),
                list: measure('.picker-list'),
                popup: measure('[data-model-picker]'),
            };
        });
        console.log('Picker geometry', pickerLayout);
        expect(pickerLayout.efforts.bottom, 'Effort choices must remain above the speed footer').toBeLessThanOrEqual(
            pickerLayout.speed.top,
        );
    }, 60_000);

    it('keeps the accepted image prompt visible when the local provider answers', async () => {
        const page = await openAssistantDocument();
        const png = createLargeAssistantImage();
        expect(png.length).toBeGreaterThan(2 * 1024 * 1024);
        await page.evaluate(async (base64) => {
            const bytes = Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
            await navigator.clipboard.write([new ClipboardItem({'image/png': new Blob([bytes], {type: 'image/png'})})]);
        }, png.toString('base64'));
        await clickAsUser(page, '.composer-input');
        await page.waitForFunction(() => document.activeElement?.matches('.composer-input') === true);
        await activateMenuItemAsUser(page, {accelerator: 'CmdOrCtrl+V'});
        await page.waitForSelector('.composer-image img');
        await page.keyboard.type('Explain this image.');
        await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await page.keyboard.press('Enter');
        await page.waitForFunction(() =>
            document.querySelector('.assistant-message:not(.is-user)')?.textContent?.includes('Image received.'),
        );
        expect(await page.$eval('.assistant-timeline', (element) => element.textContent)).toContain('Explain this image.');
        expect(await page.$eval('.message-images img', (image) => (image as HTMLImageElement).naturalWidth)).toBe(1200);
        await page.reload();
        await waitForPdfLoaded(page);
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.assistant-message.is-user');
        expect(await page.$eval('.assistant-timeline', (element) => element.textContent)).toContain('Explain this image.');
        await page.waitForFunction(() => (document.querySelector('.message-images img') as HTMLImageElement | null)?.naturalWidth);
        expect(await page.$eval('.message-images img', (image) => (image as HTMLImageElement).naturalWidth)).toBe(1200);
    }, 60_000);

    it('keeps following tied to conversation scrolling instead of nested work scrolling', async () => {
        const page = await openAssistantDocument();
        await page.keyboard.type(`AP-B02 tool activity ${'Document context for the assistant. '.repeat(30)}`);
        await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await page.keyboard.press('Enter');
        await page.waitForFunction(() =>
            document.querySelector('.assistant-message:not(.is-user):last-of-type')?.textContent?.includes('Local tool fixture finished.'),
        );
        const formatted = '.assistant-message:not(.is-user):has(a)';
        expect
            .soft(await page.$eval(formatted, (element) => element.textContent), 'Markdown references decode once outside code')
            .toContain('Character references: A & B © 😀 &copy;. Search and &amp;.');
        expect
            .soft(await page.$eval(formatted, (element) => element.textContent), 'Raw inline HTML keeps its references literal')
            .toContain('Literal HTML: <code>&amp;&amp;copy;</code>.');
        expect
            .soft(await page.$eval(formatted + ' a', (link) => link.getAttribute('href')), 'Link references preserve query parameters')
            .toBe('https://example.com/?a=1&b=2');
        const timeline = await page.$('.assistant-timeline');
        const bounds = await timeline?.boundingBox();
        if (!bounds) {
            throw new Error('Missing conversation viewport');
        }
        await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height - 20);
        await page.mouse.wheel({deltaY: -12});
        await page.waitForFunction(() => {
            const viewport = document.querySelector('.assistant-timeline');
            if (!viewport) {
                return false;
            }
            const gap = viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop;
            return gap > 2 && gap < 48;
        });
        expect.soft(await page.$('.scroll-to-end'), 'A short upward scroll must expose the resume-following control').not.toBeNull();
        await fixture.getSession().command('screenshot', ['assistant-short-upward-scroll']);
        await page.mouse.move(bounds.x + 10, bounds.y + bounds.height - 20);
        await page.mouse.wheel({deltaY: 12});
        await page.waitForFunction(() => {
            const viewport = document.querySelector('.assistant-timeline');
            return viewport && viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop < 2;
        });
        await page.waitForSelector('.scroll-to-end', {hidden: true});

        // Restore the conversation to start the nested-scroll case with following enabled.
        await page.reload();
        await waitForPdfLoaded(page);
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.work-summary');
        await page.waitForSelector('.provider-banner.is-checking', {hidden: true});
        await page.waitForSelector('.scroll-to-end', {hidden: true});
        // A taller conversation, as when the provider banner collapses, keeps following:
        // the browser pulls scrollTop back to the end, and that is not the reader scrolling.
        const naturalSize = await page.evaluate((): [number, number] => [window.innerWidth, window.innerHeight]);
        const naturalHeight = await page.$eval('.assistant-timeline', (viewport) => viewport.clientHeight);
        await fixture.getSession().command('windowResize', [naturalSize[0], naturalSize[1] - 100]);
        await page.waitForFunction(
            (height) => {
                const viewport = document.querySelector('.assistant-timeline');
                return viewport && viewport.clientHeight < height && viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop < 2;
            },
            {},
            naturalHeight,
        );
        await fixture.getSession().command('windowResize', naturalSize);
        await page.waitForFunction(
            (height) => (document.querySelector('.assistant-timeline')?.clientHeight ?? 0) >= height,
            {},
            naturalHeight,
        );
        await waitForAnimationFrames(page, 2);
        expect.soft(await page.$('.scroll-to-end'), 'A taller conversation keeps following its end').toBeNull();
        const disclosureTop = await page.$eval('.work-summary', (summary) => summary.getBoundingClientRect().top);
        await clickAsUser(page, '.work-summary');
        await fixture.getSession().command('screenshot', ['assistant-open-work-position']);
        expect.soft(await page.$('.scroll-to-end'), 'Opening work details releases following for the reader').not.toBeNull();
        expect
            .soft(
                await page.$eval('.work-summary', (summary) => summary.getBoundingClientRect().top),
                'Opening work preserves its visible position',
            )
            .toBeCloseTo(disclosureTop, 0);
        await clickAsUser(page, '.work-entry summary');
        await page.waitForFunction(() => {
            const entries = document.querySelector('.work-entries');
            return entries && entries.scrollHeight - entries.clientHeight > 24;
        });
        await revealForPointer(page, '.work-entries');
        const resume = await page.$('.scroll-to-end');
        if (resume) {
            await clickAsUser(page, resume);
        }
        await revealForPointer(page, '.work-entries');
        await page.waitForSelector('.scroll-to-end', {hidden: true});
        await page.mouse.wheel({deltaY: 80});
        await page.waitForFunction(() => (document.querySelector('.work-entries')?.scrollTop ?? 0) > 24);
        const outerTop = await page.$eval('.assistant-timeline', (viewport) => viewport.scrollTop);
        const innerTop = await page.$eval('.work-entries', (viewport) => viewport.scrollTop);
        await page.mouse.wheel({deltaY: -12});
        await page.waitForFunction((top) => (document.querySelector('.work-entries')?.scrollTop ?? top) < top - 2, {}, innerTop);
        expect(await page.$eval('.assistant-timeline', (viewport) => viewport.scrollTop)).toBe(outerTop);
        expect(await page.$('.scroll-to-end'), 'Scrolling work details must keep conversation following enabled').toBeNull();
        await fixture.getSession().command('windowResize', [900, 572]);
        await page.waitForFunction(() => {
            const viewport = document.querySelector('.assistant-timeline');
            return viewport && viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop < 2;
        });
        await fixture.getSession().command('screenshot', ['assistant-following-after-nested-scroll']);
    }, 60_000);

    it('projects live tool activity and restores its conversation after eviction and restart', async () => {
        let page = await openAssistantDocument();
        await page.keyboard.type('AP-B02 tool activity');
        await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await page.keyboard.press('Enter');
        // Read the live group so a restored earlier turn cannot satisfy this wait.
        await page.waitForFunction(() => {
            const rows = [...document.querySelectorAll('.work-group.is-running .work-entry')].map((row) => row.textContent ?? '');
            return rows.some((row) => row.includes('read_document')) && rows.some((row) => row.includes('search_document'));
        });
        // The group row names the running action in words; raw tool names stay in the expanded rows.
        const summary = await page.$eval('.work-group.is-running summary', (element) => element.textContent ?? '');
        expect(summary).toContain('Searching the document');
        expect(summary).not.toContain('evb_');
        await page.waitForFunction(() =>
            document.querySelector('.assistant-message:not(.is-user):last-of-type')?.textContent?.includes('Local tool fixture finished.'),
        );

        // Populate the production cache through ordinary state requests. This is
        // setup for returning to the real open document, not a second chat store.
        await page.evaluate(async () => {
            const agent = (window as IE2EWindow).electronAPI!.agent;
            for (let index = 0; index < 65; index += 1) {
                await agent.getAssistantState({
                    scope: {
                        kind: 'document',
                        key: `eviction-setup-${index}`,
                        title: null,
                    },
                });
            }
        });
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.composer-input:not(:disabled)', {visible: true});
        await page.waitForSelector('.assistant-message.is-user');
        expect(await page.$eval('.assistant-timeline', (element) => element.textContent)).toContain('AP-B02 tool activity');

        ({page} = await fixture.restart({
            hard: true,
            clean: false,
        }));
        await waitForPdfLoaded(page);
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.assistant-message.is-user');
        expect(await page.$eval('.assistant-timeline', (element) => element.textContent)).toContain('AP-B02 tool activity');
    }, 120_000);
    it('preserves every table-like line inside assistant fenced code', async () => {
        const page = await openAssistantDocument();
        await page.keyboard.type('AP-B01 fenced table');
        await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
        await page.keyboard.press('Enter');
        const message = '.assistant-message:not(.is-user):last-of-type';
        await page.waitForFunction((selector) => document.querySelector(selector)?.textContent?.includes('After'), {}, message);
        expect(await page.$eval(message + ' pre', (element) => element.textContent)).toBe(
            'const value = 1;\n| a | b |\n| --- | --- |\n| c | d |',
        );
        expect(await page.$(message + ' table')).toBeNull();
        await fixture.getSession().command('screenshot', ['ap-b01-fenced-table']);
    }, 60_000);

    it('#1909 keeps the assistant timeline stable without scrollbar oscillation across wrap widths', async () => {
        const page = await openAssistantDocument();
        const naturalSize = await page.evaluate((): [number, number] => [window.innerWidth, window.innerHeight]);
        await fixture.getSession().command('windowResize', [1440, 1020]);
        try {
            if (await page.$('.assistant-message')) {
                await clickAsUser(page, 'button[aria-label="New chat"]');
                await page.waitForSelector('.timeline-empty', {visible: true});
                await clickAsUser(page, '.composer-input');
            }
            await page.keyboard.type('1909 timeline wrap stability');
            await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
            await page.keyboard.press('Enter');
            await page.waitForFunction(() =>
                document.querySelector('.assistant-timeline')?.textContent?.includes('corrected its destination to page 198.'),
            );

            const sampleTimeline = (frames: number) =>
                page.evaluate(
                    (count) =>
                        new Promise<
                            Array<{
                                clientWidth: number;
                                bodyHeight: number;
                                scrollHeight: number;
                                clientHeight: number;
                                scrollTop: number;
                                anchorHeight: string;
                            }>
                        >((resolveSamples) => {
                            const samples: Array<{
                                clientWidth: number;
                                bodyHeight: number;
                                scrollHeight: number;
                                clientHeight: number;
                                scrollTop: number;
                                anchorHeight: string;
                            }> = [];
                            const tick = () => {
                                const vp = document.querySelector<HTMLElement>('.assistant-timeline');
                                const body = document.querySelector<HTMLElement>('.timeline-content');
                                const anchor = document.querySelector<HTMLElement>('.timeline-anchor-space');
                                if (vp && body && anchor) {
                                    samples.push({
                                        clientWidth: vp.clientWidth,
                                        bodyHeight: body.offsetHeight,
                                        scrollHeight: vp.scrollHeight,
                                        clientHeight: vp.clientHeight,
                                        scrollTop: vp.scrollTop,
                                        anchorHeight: anchor.style.height,
                                    });
                                }
                                if (samples.length >= count) {
                                    resolveSamples(samples);
                                } else {
                                    requestAnimationFrame(tick);
                                }
                            };
                            requestAnimationFrame(tick);
                        }),
                    frames,
                );

            const assertStable = (label: string, samples: Awaited<ReturnType<typeof sampleTimeline>>, expectFitsViewport: boolean) => {
                expect(new Set(samples.map((s) => s.clientWidth)).size, `${label}: clientWidth`).toBe(1);
                expect(new Set(samples.map((s) => s.bodyHeight)).size, `${label}: bodyHeight`).toBe(1);
                expect(new Set(samples.map((s) => s.scrollTop)).size, `${label}: scrollTop`).toBe(1);
                expect(new Set(samples.map((s) => s.anchorHeight)).size, `${label}: anchorHeight`).toBe(1);
                if (expectFitsViewport) {
                    const last = samples.at(-1)!;
                    expect(last.anchorHeight, `${label}: first turn needs no anchor spacer`).toBe('0px');
                    expect(last.scrollTop, `${label}: first turn starts at top`).toBe(0);
                    expect(last.scrollHeight, `${label}: no phantom vertical overflow`).toBeLessThanOrEqual(last.clientHeight);
                }
            };

            assertStable('default-width', await sampleTimeline(15), true);

            for (const targetWidth of [400, 416, 432, 448, 464]) {
                const resizer = await page.$('.agent-assistant-resizer');
                const panel = await page.$('.agent-assistant-panel');
                const resizerBox = await resizer?.boundingBox();
                const panelBox = await panel?.boundingBox();
                if (!resizerBox || !panelBox) {
                    throw new Error('Missing assistant panel resize handles');
                }
                const deltaX = panelBox.width - targetWidth;
                await page.mouse.move(resizerBox.x + resizerBox.width / 2, resizerBox.y + 100);
                await page.mouse.down();
                await page.mouse.move(resizerBox.x + resizerBox.width / 2 + deltaX, resizerBox.y + 100, {steps: 4});
                await page.mouse.up();
                const achievedWidth = await page.$eval('.agent-assistant-panel', (el) => el.getBoundingClientRect().width);
                expect(Math.abs(achievedWidth - targetWidth), `width-${targetWidth}: panel resized`).toBeLessThanOrEqual(4);
                assertStable(`width-${targetWidth}`, await sampleTimeline(12), true);
            }

            // Turn 2 still anchors near the top without oscillating.
            await clickAsUser(page, '.composer-input');
            await page.keyboard.type('Follow up');
            await page.waitForSelector('.composer-send:not(:disabled)', {visible: true});
            await page.keyboard.press('Enter');
            await page.waitForFunction(() => document.querySelector('.assistant-timeline')?.textContent?.includes('Image received.'));
            await page.waitForSelector('.composer-send:disabled', {visible: true});
            await waitForAnimationFrames(page, 2);
            const turn2Samples = await sampleTimeline(12);
            assertStable('turn-2', turn2Samples, false);
            expect(Number.parseFloat(turn2Samples.at(-1)!.anchorHeight)).toBeGreaterThan(0);
            expect(turn2Samples.at(-1)!.scrollTop).toBeGreaterThan(0);
        } finally {
            await fixture.getSession().command('windowResize', naturalSize);
        }
    });

    it('manages provider instances cleanly in Settings without PATH wrapper discovery', async () => {
        const {page} = fixture.getSession();
        await page.evaluate(async () => {
            await (window as IE2EWindow).electronAPI?.settings.save({assistantPanelEnabled: true});
        });
        await page.reload();
        const activeSettings = '[data-workspace-active="true"]';
        await clickAsUser(page, 'button[aria-label="Settings"]');
        await page.waitForSelector(`${activeSettings} .providers-rail`, {visible: true});

        const railNames = () =>
            page.$$eval(`${activeSettings} .provider-rail-name`, (nodes) => nodes.map((node) => node.textContent?.trim() ?? ''));
        expect(await railNames()).toEqual(['Codex', 'Claude']);
        await page.setViewport({width: 1280, height: 820});
        try {
            await page.$eval(`${activeSettings} .providers-header`, (element) => element.scrollIntoView({block: 'start'}));
            await fixture.getSession().command('screenshot', ['assistant-settings-providers-default']);

            // Verify wide T3 split: no in-app sign-in buttons, independent detail scroll, sticky header, and scroll reset on switch.
            const preScroll = await page.evaluate((scope) => {
                const buttons = [...document.querySelectorAll<HTMLButtonElement>(`${scope} .providers-detail-pane button`)].map(
                    (button) => button.textContent?.trim() ?? '',
                );
                const splitHost = document.querySelector<HTMLElement>(`${scope} .providers-split-host`)!;
                const pane = document.querySelector<HTMLElement>(`${scope} .providers-detail-pane`)!;
                const header = document.querySelector<HTMLElement>(`${scope} .provider-detail-header`)!;
                const rect = pane.getBoundingClientRect();
                return {
                    hasSignInButton: buttons.some((label) => label === 'Sign in' || label === 'Sign in with device code'),
                    splitHostWidth: splitHost.getBoundingClientRect().width,
                    canScroll: pane.scrollHeight > pane.clientHeight,
                    headerPosition: getComputedStyle(header).position,
                    centerX: rect.left + rect.width / 2,
                    centerY: rect.top + rect.height / 2,
                };
            }, activeSettings);
            expect(preScroll.hasSignInButton).toBe(false);
            expect(preScroll.splitHostWidth).toBeGreaterThanOrEqual(768);
            expect(preScroll.headerPosition).toBe('sticky');
            expect(preScroll.canScroll).toBe(true);
            await page.mouse.move(preScroll.centerX, preScroll.centerY);
            await page.mouse.wheel({deltaY: 240});
            await expect
                .poll(() =>
                    page.evaluate((scope) => {
                        const pane = document.querySelector<HTMLElement>(`${scope} .providers-detail-pane`)!;
                        const header = document.querySelector<HTMLElement>(`${scope} .provider-detail-header`)!;
                        return pane.scrollTop > 0 && Math.abs(header.getBoundingClientRect().top - pane.getBoundingClientRect().top) <= 2;
                    }, activeSettings),
                )
                .toBe(true);
            await clickAsUser(page, `${activeSettings} button[aria-label="Select Claude"]`);
            expect(await page.$eval(`${activeSettings} .providers-detail-pane`, (element) => element.scrollTop)).toBe(0);
            await clickAsUser(page, `${activeSettings} button[aria-label="Select Codex"]`);
        } finally {
            await page.setViewport(null);
        }

        // Add a custom Codex provider via the Add provider modal.
        await clickAsUser(page, `${activeSettings} .providers-add-row`);
        await page.waitForSelector('[role="dialog"]', {visible: true});
        const displayNameInput = await page.$('[role="dialog"] input[placeholder="Codex"]');
        if (!displayNameInput) {
            throw new Error('Missing Add provider display name input');
        }
        await clickAsUser(page, displayNameInput);
        await page.keyboard.type('Proxy B');
        const binaryPathInput = await page.$('[role="dialog"] input[placeholder="codex"]');
        if (!binaryPathInput) {
            throw new Error('Missing Add provider binary path input');
        }
        const fixtureBinary = resolve(`tests/fixtures/electron/codex-model-picker.${process.platform === 'win32' ? 'cmd' : 'mjs'}`);
        await clickAsUser(page, binaryPathInput);
        await page.keyboard.type(fixtureBinary);
        const submitButton = await page.evaluateHandle(() =>
            [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
                (button) => button.textContent?.trim() === 'Add provider',
            ),
        );
        const submitElement = submitButton.asElement();
        if (!submitElement) {
            throw new Error('Missing Add provider submit button');
        }
        await clickAsUser(page, submitElement as never);
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await expect.poll(railNames).toEqual(['Codex', 'Proxy B', 'Claude']);

        // Disable the default Codex slot immediately (no Save button).
        await clickAsUser(page, `${activeSettings} button[aria-label="Enable Codex"]`);
        await expect
            .poll(() =>
                page.evaluate((scope) => {
                    const row = [...document.querySelectorAll(`${scope} .provider-rail-row`)].find(
                        (item) => item.querySelector('.provider-rail-name')?.textContent?.trim() === 'Codex',
                    );
                    return row?.querySelector('.rail-status-text')?.textContent?.trim() ?? '';
                }, activeSettings),
            )
            .toBe('Disabled');
        await fixture.getSession().command('screenshot', ['assistant-settings-providers-customized']);

        // Open a document and verify the picker shows only Proxy B (not disabled Codex).
        await openPdfInApp(page, resolve('tests/fixtures/release/packaged-core-smoke.pdf'));
        await waitForPdfLoaded(page);
        await clickAsUser(page, 'button[aria-label="Toggle EVB Assistant"]');
        await page.waitForSelector('.picker-trigger', {visible: true});
        await clickAsUser(page, '.picker-trigger');
        await page.waitForSelector('[data-rail-tab="codex_proxy_b"]:not(:disabled)', {visible: true});
        expect(await page.$('[data-rail-tab="codex"]')).toBeNull();
        expect(await page.$('[data-rail-tab="codex_proxy_b"]')).not.toBeNull();

        // Return to Settings, reset Codex and delete Proxy B, and verify neither resurrects.
        await page.keyboard.press('Escape');
        await page.waitForSelector('[data-model-picker]', {hidden: true});
        await clickAsUser(page, 'button[aria-label="Settings"]');
        await page.waitForSelector(`${activeSettings} .providers-rail`, {visible: true});
        await clickAsUser(page, `${activeSettings} button[aria-label="Select Codex"]`);
        await clickAsUser(page, `${activeSettings} button[aria-label="Reset"]`);
        await page.waitForSelector('[role="dialog"]', {visible: true});
        const confirmReset = await page.evaluateHandle(() =>
            [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
                (button) => button.textContent?.trim() === 'Reset',
            ),
        );
        await clickAsUser(page, confirmReset.asElement() as never);
        await page.waitForSelector('[role="dialog"]', {hidden: true});

        await clickAsUser(page, `${activeSettings} button[aria-label="Select Proxy B"]`);
        await clickAsUser(page, `${activeSettings} button[aria-label="Delete"]`);
        await page.waitForSelector('[role="dialog"]', {visible: true});
        const confirmDelete = await page.evaluateHandle(() =>
            [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
                (button) => button.textContent?.trim() === 'Delete',
            ),
        );
        await clickAsUser(page, confirmDelete.asElement() as never);
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await expect.poll(railNames).toEqual(['Codex', 'Claude']);

        // Add an opt-in Pi provider, verify PI_CODING_AGENT_DIR hints and Pi icon, then delete it cleanly.
        await clickAsUser(page, `${activeSettings} .providers-add-row`);
        await page.waitForSelector('[role="dialog"]', {visible: true});
        const piRadio = await page.evaluateHandle(() =>
            [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] [role="radio"]')].find(
                (button) => button.textContent?.trim() === 'Pi',
            ),
        );
        const piRadioElement = piRadio.asElement();
        if (!piRadioElement) {
            throw new Error('Missing Pi driver option in Add provider dialog');
        }
        await clickAsUser(page, piRadioElement as never);
        await page.waitForSelector('[role="dialog"] input[placeholder="~/.pi/agent"]', {visible: true});
        const submitPi = await page.evaluateHandle(() =>
            [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
                (button) => button.textContent?.trim() === 'Add provider',
            ),
        );
        await clickAsUser(page, submitPi.asElement() as never);
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await expect.poll(railNames).toEqual(['Codex', 'Claude', 'Pi']);
        await page.waitForSelector(`${activeSettings} input[placeholder="~/.pi/agent"]`, {visible: true});
        await clickAsUser(page, `${activeSettings} button[aria-label="Delete"]`);
        await page.waitForSelector('[role="dialog"]', {visible: true});
        const confirmDeletePi = await page.evaluateHandle(() =>
            [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find(
                (button) => button.textContent?.trim() === 'Delete',
            ),
        );
        await clickAsUser(page, confirmDeletePi.asElement() as never);
        await page.waitForSelector('[role="dialog"]', {hidden: true});
        await expect.poll(railNames).toEqual(['Codex', 'Claude']);

        await page.reload();
        await clickAsUser(page, 'button[aria-label="Settings"]');
        await page.waitForSelector(`${activeSettings} .providers-rail`, {visible: true});
        expect(await railNames()).toEqual(['Codex', 'Claude']);
    });
});
