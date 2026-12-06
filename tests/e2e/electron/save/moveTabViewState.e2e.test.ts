import {copyFileSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {deflateSync} from 'node:zlib';
import {afterEach, describe, expect, it, vi} from 'vitest';
import {createElectronE2ESessionFixture} from '@tests/e2e/electron/helpers/createElectronE2ESessionFixture';
import {createFreeTextAnnotationWithPointer} from '@tests/e2e/electron/helpers/viewerAnnotations';
import {readPdfTextAnnotationRecords} from '@tests/e2e/electron/helpers/fixtures';
import {clickAsUser, clickFoundAsUser} from '@tests/e2e/electron/helpers/userInput';
import {openPdfInApp, waitForPdfLoaded, waitForViewerInteractive} from '@tests/e2e/electron/helpers/viewerCore';
import type {Page} from 'puppeteer-core';
import {LOCALE_MESSAGES} from '@i18n-app';
import {electronAppTempDirPath} from '@scripts/electron-run/electronRunSessionPaths';
const sessionName = `e2e-move-tab-view-state-${Date.now()}`;
const replacementDialogPath = join(electronAppTempDirPath(sessionName), 'cancelled-transfer-replacement.pdf');
const sessions = createElectronE2ESessionFixture({
    sessionName,
    extraEnv: {EVB_E2E_OPEN_DIALOG_PATH: replacementDialogPath},
});
let outputDirectory: string | null = null;

afterEach(() => {
    if (outputDirectory) {
        rmSync(outputDirectory, {
            recursive: true,
            force: true,
        });
    }
    outputDirectory = null;
});

function createSlowTransferFixture(filePath: string, fontMapBytes = 64 * 1024 * 1024) {
    const name = 'Slow transfer';
    const count = 20;
    const objects = new Map<number, Buffer>();
    const text = (value: string) => Buffer.from(value, 'latin1');
    objects.set(1, text('<< /Type /Catalog /Pages 2 0 R >>'));
    objects.set(3, text('<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'));
    let next = 4;
    let fonts = '/F 3 0 R';
    {
        const decoded = Buffer.alloc(fontMapBytes, 0x20);
        decoded.write(
            '/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n1 beginbfrange\n<0000> <FFFF> <0000>\nendbfrange\nendcmap\nend\nend\n',
            'latin1',
        );
        const stream = deflateSync(decoded);
        const descendant = next++;
        objects.set(
            descendant,
            text(
                '<< /Type /Font /Subtype /CIDFontType2 /BaseFont /GlyphLessFont /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 500 /CIDToGIDMap /Identity >>',
            ),
        );
        for (let i = 0; i < 16; i++) {
            const cmap = next++,
                font = next++;
            objects.set(
                cmap,
                Buffer.concat([text(`<< /Length ${stream.length} /Filter /FlateDecode >>\nstream\n`), stream, text('\nendstream')]),
            );
            objects.set(
                font,
                text(
                    `<< /Type /Font /Subtype /Type0 /BaseFont /GlyphLessFont /Encoding /Identity-H /DescendantFonts [${descendant} 0 R] /ToUnicode ${cmap} 0 R >>`,
                ),
            );
            fonts += ` /S${i} ${font} 0 R`;
        }
    }
    const kids: string[] = [];
    for (let page = 1; page <= count; page++) {
        const id = next++,
            contentId = next++;
        kids.push(`${id} 0 R`);
        let content = `BT /F 22 Tf 50 790 Td (${name} / PAGE ${page}) Tj ET\n`;
        for (let row = 0; row < 20; row++) {
            content += `BT /F 12 Tf 55 ${740 - row * 30} Td (Reading marker ${page}.${row} - stable text and geometry) Tj ET\n`;
        }
        for (let font = 0; font < 16; font++) {
            content += `BT /S${font} 10 Tf 460 ${750 - font * 22} Td <0053004C004F0057> Tj ET\n`;
        }
        objects.set(contentId, text(`<< /Length ${content.length} >>\nstream\n${content}endstream`));
        objects.set(
            id,
            text(
                `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << ${fonts} >> >> /Contents ${contentId} 0 R >>`,
            ),
        );
    }
    objects.set(2, text(`<< /Type /Pages /Kids [${kids.join(' ')}] /Count ${count} >>`));
    const header = text('%PDF-1.7\n');
    const parts = [header],
        offsets = [0];
    let length = header.length;
    for (const id of [...objects.keys()].sort((a, b) => a - b)) {
        offsets[id] = length;
        const body = Buffer.concat([text(`${id} 0 obj\n`), objects.get(id)!, text('\nendobj\n')]);
        parts.push(body);
        length += body.length;
    }
    const size = next;
    parts.push(
        text(
            `xref\n0 ${size}\n0000000000 65535 f \n` +
                Array.from({length: size - 1}, (_, i) => `${String(offsets[i + 1]).padStart(10, '0')} 00000 n \n`).join('') +
                `trailer\n<< /Size ${size} /Root 1 0 R >>\nstartxref\n${length}\n%%EOF\n`,
        ),
    );
    writeFileSync(filePath, Buffer.concat(parts));
}

// The page under the middle of the viewport, taken from layout rather than from
// the viewer's own page bookkeeping, which can disagree with what is on screen.

// The restored sidebar slides in after the page is placed; the view is final
// once that slide has ended and the viewer has laid out for its last width.

// Holds the ordinary first geometry answer in the destination, so a move into
// it stays pending until the test releases it.

describe('Move Tab to New Window view state', () => {
    it.each(['annotation', 'save'] as const)(
        'keeps accepted work when a person attempts %s during a move',
        async (action) => {
            const {page: source} = sessions.getSession();
            const appTempDirectory = electronAppTempDirPath(sessions.getSession().name);
            mkdirSync(appTempDirectory, {recursive: true});
            outputDirectory = realpathSync(mkdtempSync(join(appTempDirectory, `transfer-${action}-`)));
            const fixture = join(outputDirectory, `pending-${action}.pdf`);
            createSlowTransferFixture(fixture, 32 * 1024 * 1024);
            await openPdfInApp(source, fixture, 120_000);
            await createFreeTextAnnotationWithPointer(
                source,
                'Captured edit',
                {
                    x: 0.28,
                    y: 0.32,
                },
                1,
            );
            await clickAsUser(source, '.tab-new');
            await clickAsUser(source, '.tab-list .tab:first-child');
            await waitForPdfLoaded(source, 120_000);
            await waitForViewerInteractive(source);
            const oldPages = new Set(await source.browser().pages());
            await clickAsUser(source, '.tab.is-active', {button: 'right'});
            await clickAsUser(source, '[role="menuitem"][data-tab-command="move-to-new-window"]');
            let destination: Page | undefined;
            await vi.waitFor(
                async () => {
                    destination = (await source.browser().pages()).find((page) => !oldPages.has(page));
                    expect(destination).toBeDefined();
                },
                {timeout: 30_000},
            );
            const annotationTexts = (page: Page) =>
                page.$$eval('.pdf-annotation-editor-text-box[data-annotation-kind="text-box"]', (nodes) =>
                    nodes.map((node) => node.textContent?.replace(/[\u200B\uFEFF]/gu, '').trim()),
                );
            const save = (page: Page) =>
                clickFoundAsUser(
                    page,
                    () =>
                        Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-label]')).find(
                            (button) => /^Save(?: \(|$)/u.test(button.getAttribute('aria-label') ?? '') && !button.disabled,
                        ),
                    undefined,
                    {description: 'Save'},
                );
            // On the old app these ordinary controls remain editable. Exercise that
            // same opportunity; accepted work must survive in the moved PDF.
            const moving = await source.$('.workspace-transfer-state');
            if (moving) {
                expect(await source.$eval('.workspace-transfer-state', (node) => node.textContent?.trim())).toBe(
                    LOCALE_MESSAGES.en.tabs.moving,
                );
                expect(
                    await source.$$eval('button[aria-label]', (buttons) =>
                        buttons.some(
                            (button) =>
                                /^Save(?: \(|$)/u.test(button.getAttribute('aria-label') ?? '') && !(button as HTMLButtonElement).disabled,
                        ),
                    ),
                ).toBe(false);
                if (process.env.EVB_R3_EVIDENCE_DIR) {
                    await source.screenshot({path: join(process.env.EVB_R3_EVIDENCE_DIR, `${action}-moving.png`)});
                }
                // Trusted input hits the moving surface, which shields the editor.
                await clickAsUser(source, '.workspace-transfer-state');
                if (action === 'annotation') {
                    await source.keyboard.type('Accepted during move');
                }
            } else if (action === 'annotation') {
                await createFreeTextAnnotationWithPointer(
                    source,
                    'Accepted during move',
                    {
                        x: 0.65,
                        y: 0.55,
                    },
                    1,
                );
            } else {
                await save(source);
            }
            const acceptedInSource = await annotationTexts(source);
            await waitForPdfLoaded(destination!, 120_000);
            const destinationTexts = await annotationTexts(destination!);
            await vi
                .waitFor(
                    async () => {
                        expect(await source.$$eval('.tab-label', (nodes) => nodes.map((node) => node.textContent?.trim()))).not.toContain(
                            `pending-${action}.pdf`,
                        );
                    },
                    {timeout: 10_000},
                )
                .catch(() => undefined);
            const sourceLabels = await source.$$eval('.tab-label', (nodes) => nodes.map((node) => node.textContent?.trim()));
            if (sourceLabels.includes(`pending-${action}.pdf`)) {
                console.log(
                    'TRANSFER_MUTATION_RESULT',
                    JSON.stringify({
                        action,
                        moving: moving !== null,
                        acceptedInSource,
                        destinationTexts,
                        sourceLabels,
                        saved: await readPdfTextAnnotationRecords(fixture),
                    }),
                );
                expect(sourceLabels).not.toContain(`pending-${action}.pdf`);
            }
            await save(destination!);
            await vi.waitFor(
                async () => {
                    expect(await destination!.$('.tab.is-active.is-dirty')).toBeNull();
                },
                {timeout: 30_000},
            );
            const saved = await readPdfTextAnnotationRecords(fixture);
            console.log(
                'TRANSFER_MUTATION_RESULT',
                JSON.stringify({
                    action,
                    moving: moving !== null,
                    acceptedInSource,
                    destinationTexts,
                    sourceLabels,
                    saved,
                }),
            );
            if (process.env.EVB_R3_EVIDENCE_DIR) {
                copyFileSync(fixture, join(process.env.EVB_R3_EVIDENCE_DIR, `${action}-saved.pdf`));
                await source.screenshot({path: join(process.env.EVB_R3_EVIDENCE_DIR, `${action}-source.png`)});
                await destination!.screenshot({path: join(process.env.EVB_R3_EVIDENCE_DIR, `${action}-destination.png`)});
            }
            expect(sourceLabels).not.toContain(`pending-${action}.pdf`);
            expect(destinationTexts).toContain('Captured edit');
            expect(saved).toEqual(expect.arrayContaining([expect.objectContaining({contents: 'Captured edit'})]));
            for (const text of acceptedInSource) {
                expect(destinationTexts).toContain(text);
                expect(saved).toEqual(expect.arrayContaining([expect.objectContaining({contents: text})]));
            }
            expect(moving).not.toBeNull();
        },
        180_000,
    );
});
