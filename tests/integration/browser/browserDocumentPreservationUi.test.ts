import { createHash } from 'node:crypto';
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { PDFDocument, PDFDict, PDFHexString, PDFName, PDFArray, PDFNumber, PDFString, StandardFonts } from 'pdf-lib';
import { spawnSync } from 'node:child_process';
import { build } from 'esbuild';
import type { Page } from 'playwright';
import { createPdfConformanceFixture } from '@tests/helpers/createPdfConformanceFixture';
import type { createFileSystemFileHandle as createFixtureFileHandle } from '@tests/unit/app/platform/browserPlatformTestDoubles';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import type { IBrowserLifecycleTestApi } from './documentLifecycleTestHelpers';
import {
    openPdfFromChooser,
    lifecycle,
    waitForOpenFileReady,
    clickCenter,
    readDownloadBytes,
    settleActiveOpen,
} from './documentLifecycleTestHelpers';

describe('browser document lifecycle UI', () => {
    // Keep document preparation in bounded hooks, as in the signature-field cases.
    // The five-second test body covers the real operation and its saved-byte contract.
    describe.each(['rotate'] as const)('historical CMS preservation after browser %s', (operation) => {
        let page: Page;
        let original: PDFDocument;
        let verify: (bytes: Buffer, label: string) => void;
        const source = readFileSync(resolve('tests/fixtures/electron/pdf-preservation/signed.pdf'));
        const evidence = resolve('.devkit/fixes16/evidence/signed-browser');
        beforeAll(async () => {
            mkdirSync(evidence, { recursive: true });
            original = await PDFDocument.load(source);
            const signature = original.context
                .enumerateIndirectObjects()
                .find(([, object]) => object instanceof PDFDict && object.has(PDFName.of('ByteRange')))?.[1];
            if (!(signature instanceof PDFDict)) {
                throw new Error('Fixture signature missing');
            }
            const contents = signature.get(PDFName.of('Contents'));
            if (!(contents instanceof PDFHexString)) {
                throw new Error('Fixture CMS missing');
            }
            const der = Buffer.from(contents.asBytes());
            writeFileSync(resolve(evidence, 'signature.der'), der);
            verify = (bytes: Buffer, label: string) => {
                const ranges = bytes.toString('latin1').match(/\/ByteRange\s*\[\s*(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s*\]/u);
                if (!ranges) {
                    throw new Error('Saved signature ByteRange missing');
                }
                const [a, b, c, d] = ranges.slice(1).map(Number) as [number, number, number, number];
                writeFileSync(
                    resolve(evidence, `${label}.ranges.bin`),
                    Buffer.concat([bytes.subarray(a, a + b), bytes.subarray(c, c + d)]),
                );
                const result = spawnSync(
                    'openssl',
                    [
                        'cms',
                        '-verify',
                        '-binary',
                        '-inform',
                        'DER',
                        '-in',
                        resolve(evidence, 'signature.der'),
                        '-content',
                        resolve(evidence, `${label}.ranges.bin`),
                        '-noverify',
                        '-out',
                        resolve(evidence, `${label}.verified.bin`),
                    ],
                    { encoding: 'utf8' },
                );
                writeFileSync(resolve(evidence, `${label}.cms.log`), result.stderr);
                expect(result.status, `${label}: ${result.stderr}`).toBe(0);
            };
            verify(source, 'original');

            const context = await lifecycle.browser.newContext({ acceptDownloads: true });
            page = await context.newPage();
            await openPdfFromChooser(page, {
                name: 'signed.pdf',
                mimeType: 'application/pdf',
                buffer: source,
            });
            await page.locator('.page_container--rendered canvas').first().waitFor();
            await settleActiveOpen(page);
            await page
                .getByRole('button', {
                    name: 'Toggle Sidebar',
                    exact: true,
                })
                .click();
            await page
                .getByRole('tab', {
                    name: 'Pages',
                    exact: true,
                })
                .click();
        });

        afterAll(async () => {
            await page?.context().close();
        });

        it('preserves the historical CMS digest and saves the page edit', async () => {
            await clickCenter(page, '[data-thumbnail-page="1"]', 'right');
            await page
                .getByRole('menuitem', {
                    name: 'Rotate Clockwise',
                    exact: true,
                })
                .click();
            const download = page.waitForEvent('download');
            await page
                .getByRole('button', {
                    name: 'Save',
                    exact: true,
                })
                .click();
            const saved = await readDownloadBytes(await download);
            verify(saved, operation);
            expect(saved.subarray(0, source.length)).toEqual(source);
            const reopened = await PDFDocument.load(saved);
            expect(reopened.getPage(0).getRotation().angle).toBe(90);
        });
    });
    // T3/T6: a populated signature requires Save As for a rewrite, including
    // above 16 MiB when the signature is compressed. An empty field saves in place.
    describe.each([
        {
            pendingPageLabels: false,
            kind: 'signed',
            paddingBytes: 0,
        },
    ] as const)(
        'signature-field Save after a page edit ($kind, $paddingBytes bytes padding, pending labels $pendingPageLabels)',
        ({ kind, paddingBytes, pendingPageLabels }) => {
            let fixture:
                | {
                      page: Page;
                      bytes: Uint8Array;
                  }
                | undefined;
            const evidenceRoot = process.env.EVB_C10_EVIDENCE_DIR;
            const evidence = evidenceRoot ? resolve(evidenceRoot, `${kind}-${paddingBytes}`) : undefined;
            const signed = kind === 'signed';
            const sha256 = (bytes: Uint8Array) => createHash('sha256').update(bytes).digest('hex');

            beforeAll(async () => {
                const context = await lifecycle.browser.newContext({
                    viewport: {
                        width: 1280,
                        height: 900,
                    },
                });
                const page = await context.newPage();
                const bytes = await createPdfConformanceFixture(kind, { padding: paddingBytes ? new Uint8Array(paddingBytes) : undefined });
                fixture = {
                    page,
                    bytes,
                };
                if (paddingBytes) {
                    expect(bytes.byteLength).toBeGreaterThan(24 * 1024 * 1024);
                }
                if (evidence) {
                    mkdirSync(evidence, { recursive: true });
                    writeFileSync(resolve(evidence, 'source.pdf'), bytes);
                    page.on('console', (message) => {
                        writeFileSync(resolve(evidence, 'console.log'), `${message.type()}: ${message.text()}\n`, { flag: 'a' });
                    });
                    page.on('pageerror', (error) => {
                        writeFileSync(resolve(evidence, 'console.log'), `pageerror: ${error.message}\n`, { flag: 'a' });
                    });
                }
                await page.addInitScript(() => {
                    Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
                });
                await page.goto(lifecycle.origin, { waitUntil: 'domcontentloaded' });
                await waitForOpenFileReady(page);
                // Seed real OPFS files through a binary response, avoiding a large
                // JSON number array over CDP. Only picker handles are substituted.
                // Keep routing until context disposal: disabling interception here
                // can strand in-flight viewer module requests before the first paint.
                const fixtureUrl = `${lifecycle.origin}/c10-signature-source.pdf`;
                await page.route(fixtureUrl, (route) =>
                    route.fulfill({
                        contentType: 'application/pdf',
                        body: Buffer.from(bytes),
                    }),
                );
                const doublesBundle = await build({
                    bundle: true,
                    entryPoints: [resolve(process.cwd(), 'tests/unit/app/platform/browserPlatformTestDoubles.ts')],
                    format: 'iife',
                    globalName: '__evbBrowserPlatformTestDoubles',
                    platform: 'browser',
                    sourcemap: false,
                    tsconfig: resolve(process.cwd(), 'tsconfig.json'),
                    write: false,
                });
                await page.addScriptTag({ content: doublesBundle.outputFiles[0]!.text });
                await page.evaluate(() => {
                    const doubles = Reflect.get(window, '__evbBrowserPlatformTestDoubles') as {
                        createFileSystemFileHandle: typeof createFixtureFileHandle;
                    };
                    Reflect.set(window, '__createSignatureFileHandle', doubles.createFileSystemFileHandle);
                });
                await page.evaluate(async (fixtureUrl) => {
                    const createFileSystemFileHandle = Reflect.get(window, '__createSignatureFileHandle') as typeof createFixtureFileHandle;
                    const directory = await navigator.storage.getDirectory();
                    const original = await directory.getFileHandle('original.pdf', { create: true });
                    const destination = await directory.getFileHandle('signed-copy.pdf', { create: true });
                    const writable = await original.createWritable();
                    await writable.write(await (await fetch(fixtureUrl)).arrayBuffer());
                    await writable.close();
                    const wrap = (fileHandle: FileSystemFileHandle) => {
                        const handle = Object.assign(
                            createFileSystemFileHandle({
                                name: fileHandle.name,
                                getFile: async () => {
                                    const file = await fileHandle.getFile();
                                    return new File([await file.arrayBuffer()], file.name, {
                                        type: file.type,
                                        lastModified: file.lastModified,
                                    });
                                },
                                isSameEntry: async (other: FileSystemHandle): Promise<boolean> => other === handle,
                            }),
                            { createWritable: () => fileHandle.createWritable() },
                        );
                        return handle;
                    };
                    const originalHandle = wrap(original);
                    const destinationHandle = wrap(destination);
                    Reflect.set(window, '__signatureSaveAsPicks', 0);
                    Reflect.set(window, 'showOpenFilePicker', async () => [originalHandle]);
                    Reflect.set(window, 'showSaveFilePicker', async () => {
                        Reflect.set(window, '__signatureSaveAsPicks', Number(Reflect.get(window, '__signatureSaveAsPicks')) + 1);
                        return destinationHandle;
                    });
                }, fixtureUrl);
                await page
                    .getByRole('button', {
                        name: 'Open File',
                        exact: true,
                    })
                    .first()
                    .click();
                await page.locator('.page_container--rendered canvas').first().waitFor();
                await settleActiveOpen(page);
            });

            afterAll(async () => {
                await fixture?.page.context().close();
            });

            it(
                pendingPageLabels
                    ? 'requires Save As for a signed PDF with unsaved page labels'
                    : 'saves rotated unsigned signature fields in place and requires Save As for signed PDFs',
                async () => {
                    if (!fixture) {
                        throw new Error(`Missing signature fixture: ${kind}`);
                    }
                    const { page, bytes } = fixture;
                    const readFile = async (name: string) =>
                        Buffer.from(
                            await page.evaluate(async (name) => {
                                const directory = await navigator.storage.getDirectory();
                                const file = await (await directory.getFileHandle(name)).getFile();
                                return new Promise<string>((resolveBytes, reject) => {
                                    const reader = new FileReader();
                                    reader.onload = () => resolveBytes(String(reader.result).split(',')[1]!);
                                    reader.onerror = () => reject(reader.error);
                                    reader.readAsDataURL(file);
                                });
                            }, name),
                            'base64',
                        );
                    const saveAsPicks = () => page.evaluate(() => Number(Reflect.get(window, '__signatureSaveAsPicks')));
                    if (!(await page.locator('[data-thumbnail-page="1"]').first().isVisible())) {
                        await page
                            .getByRole('button', {
                                name: 'Toggle Sidebar',
                                exact: true,
                            })
                            .click();
                        await page
                            .getByRole('tab', {
                                name: 'Pages',
                                exact: true,
                            })
                            .click();
                    }
                    if (pendingPageLabels) {
                        const installHint = page.locator('.browser-install-dismiss');
                        if (await installHint.isVisible()) {
                            await installHint.click();
                        }
                        const disclosure = page.locator('.pdf-sidebar-pages-disclosure');
                        if ((await disclosure.getAttribute('aria-expanded')) !== 'true') {
                            await disclosure.click();
                        }
                        await page.locator('#page-label-prefix-input').fill('Signed-');
                        await page.getByRole('button', { name: 'Apply numbering', exact: true }).click();
                        await expect
                            .poll(() => page.locator('[data-thumbnail-page="1"] [data-document-thumbnail-label]').innerText())
                            .toContain('Signed-1');
                        await disclosure.click();
                    } else {
                        await clickCenter(page, '[data-thumbnail-page="1"]', 'right');
                        await page
                            .getByRole('menuitem', {
                                name: 'Rotate Clockwise',
                                exact: true,
                            })
                            .click();
                        await expect
                            .poll(() =>
                                page
                                    .locator('.page_container--rendered[data-page="1"]')
                                    .first()
                                    .evaluate((element) => {
                                        const rect = element.getBoundingClientRect();
                                        return rect.width > rect.height;
                                    }),
                            )
                            .toBe(true);
                    }
                    await page.waitForFunction(() => {
                        const api = Reflect.get(window, '__evbTestApi') as IBrowserLifecycleTestApi;
                        return (
                            api.readActiveWorkspaceStateValues?.<{ isPageOperationInProgress: boolean }>(['isPageOperationInProgress'])
                                .isPageOperationInProgress === false
                        );
                    });
                    const save = page.getByRole('button', {
                        name: 'Save',
                        exact: true,
                    });
                    await save.click();
                    // Either file publication or Save As is a completion signal on both
                    // revisions, so the baseline fails on routing, not on a timeout.
                    await expect
                        .poll(async () => (await saveAsPicks()) > 0 || sha256(await readFile('original.pdf')) !== sha256(bytes))
                        .toBe(true);
                    await expect.poll(() => save.getAttribute('aria-busy')).toBe('false');
                    const original = await readFile('original.pdf');
                    const destination = await readFile('signed-copy.pdf');
                    const rotation = (await PDFDocument.load(original)).getPage(0).getRotation().angle;
                    const pickerRequests = await saveAsPicks();
                    const rewritten = Buffer.compare(original, Buffer.from(bytes)) !== 0;
                    const destinationRotation = destination.length
                        ? (await PDFDocument.load(destination)).getPage(0).getRotation().angle
                        : null;
                    if (evidence) {
                        const result = {
                            kind,
                            paddingBytes,
                            saveAsPickerRequests: pickerRequests,
                            originalRewritten: rewritten,
                            originalPage1Rotation: rotation,
                            destinationPage1Rotation: destinationRotation,
                            source: {
                                size: bytes.length,
                                sha256: sha256(bytes),
                            },
                            original: {
                                size: original.length,
                                sha256: sha256(original),
                            },
                            destination: {
                                size: destination.length,
                                sha256: sha256(destination),
                            },
                        };
                        console.info('Signature Save evidence', JSON.stringify(result));
                        writeFileSync(resolve(evidence, 'result.json'), JSON.stringify(result, null, 2));
                        writeFileSync(resolve(evidence, 'original-after-save.pdf'), original);
                        writeFileSync(resolve(evidence, 'destination.pdf'), destination);
                        await page.screenshot({ path: resolve(evidence, 'after-save.png') });
                    }
                    expect(pickerRequests, `${kind}: Save As picker requests`).toBe(signed ? 1 : 0);
                    expect(rewritten, `${kind}: original file rewritten`).toBe(!signed);
                    expect(rotation, `${kind}: saved page 1 rotation`).toBe(signed ? 0 : 90);
                    expect(destinationRotation, `${kind}: destination page 1 rotation`).toBe(signed ? (pendingPageLabels ? 0 : 90) : null);
                    if (pendingPageLabels) {
                        const saved = await PDFDocument.load(destination);
                        const labels = saved.catalog.lookup(PDFName.of('PageLabels'), PDFDict);
                        const range = labels.lookup(PDFName.of('Nums'), PDFArray).lookup(1, PDFDict);
                        expect(range.lookup(PDFName.of('P'), PDFString, PDFHexString).decodeText()).toBe('Signed-');
                    }
                    const reopened = await page.context().newPage();
                    await openPdfFromChooser(reopened, {
                        name: signed ? 'signed-copy.pdf' : 'original.pdf',
                        mimeType: 'application/pdf',
                        buffer: signed ? destination : original,
                    });
                    await expect.poll(() => reopened.locator('.text-layer').first().innerText()).toContain(`Conformance fixture ${kind}`);
                    await expect
                        .poll(() =>
                            reopened
                                .locator('.page_container--rendered[data-page="1"]')
                                .first()
                                .evaluate((element) => {
                                    const rect = element.getBoundingClientRect();
                                    return rect.width > rect.height;
                                }),
                        )
                        .toBe(!pendingPageLabels);
                    if (evidence) {
                        await reopened.screenshot({ path: resolve(evidence, 'reopened.png') });
                    }
                    await reopened.close();
                },
            );
        },
    );

    it('keeps internal links, named, remote, launch, and URI outline targets, and remapped page labels after bookmark rename and page deletion', async () => {
        const pdf = await PDFDocument.create();
        const font = await pdf.embedFont(StandardFonts.Helvetica);
        const pages = Array.from({ length: 4 }, (_, index) => {
            const sheet = pdf.addPage([612, 792]);
            sheet.drawText(`Preservation fixture page ${String(index + 1)}`, { x: 48, y: 720, font, size: 18 });
            return sheet;
        });
        const internalLink = pdf.context.register(
            pdf.context.obj({
                Type: 'Annot',
                Subtype: 'Link',
                Rect: [48, 660, 220, 690],
                Dest: [pages[2]!.ref, PDFName.of('Fit')],
            }),
        );
        pages[0]!.node.set(PDFName.of('Annots'), pdf.context.obj([internalLink]));
        pdf.catalog.set(
            PDFName.of('PageLabels'),
            pdf.context.register(
                pdf.context.obj({
                    Nums: [
                        0,
                        pdf.context.obj({ S: PDFName.of('r'), P: PDFString.of('front-'), St: PDFNumber.of(1) }),
                        2,
                        pdf.context.obj({ S: PDFName.of('D'), P: PDFString.of('chapter-'), St: PDFNumber.of(1) }),
                    ],
                }),
            ),
        );
        pdf.catalog.set(
            PDFName.of('Dests'),
            pdf.context.obj({
                'chapter-three': [pages[2]!.ref, PDFName.of('FitH'), null],
                'remote-chapter': [pages[3]!.ref, PDFName.of('Fit')],
            }),
        );
        const outlines = pdf.context.obj({ Type: PDFName.of('Outlines') });
        const outlinesRef = pdf.context.register(outlines);
        const definitions = [
            { Title: PDFString.of('Chapter'), Dest: [pages[0]!.ref, PDFName.of('XYZ'), null, 600, null] },
            { Title: PDFString.of('Named'), Dest: PDFString.of('chapter-three') },
            {
                Title: PDFString.of('Remote'),
                A: { S: PDFName.of('GoToR'), F: PDFString.of('other.pdf'), D: PDFString.of('remote-chapter'), NewWindow: true },
            },
            { Title: PDFString.of('Launch'), A: { S: PDFName.of('Launch'), F: PDFString.of('tool.exe') } },
            {
                Title: PDFString.of('Site'),
                A: pdf.context.register(pdf.context.obj({ S: PDFName.of('URI'), URI: PDFHexString.fromText('https://example.org/a?b=1') })),
            },
        ];
        const nodes = definitions.map((definition) => {
            const node = pdf.context.obj({ ...definition, Parent: outlinesRef });
            return { node, ref: pdf.context.register(node) };
        });
        nodes.forEach(({ node }, index) => {
            if (index > 0) {
                node.set(PDFName.of('Prev'), nodes[index - 1]!.ref);
            }
            if (index + 1 < nodes.length) {
                node.set(PDFName.of('Next'), nodes[index + 1]!.ref);
            }
        });
        outlines.set(PDFName.of('First'), nodes[0]!.ref);
        outlines.set(PDFName.of('Last'), nodes.at(-1)!.ref);
        outlines.set(PDFName.of('Count'), PDFNumber.of(nodes.length));
        pdf.catalog.set(PDFName.of('Outlines'), outlinesRef);
        const source = Buffer.from(await pdf.save());

        const context = await lifecycle.browser.newContext({ viewport: { width: 1280, height: 800 } });
        const page = await context.newPage();
        try {
            await openPdfFromChooser(page, {
                name: 'links-targets-labels.pdf',
                mimeType: 'application/pdf',
                buffer: source,
            });
            await settleActiveOpen(page);
            await expect.poll(() => page.locator('.page-controls-current-primary').textContent()).toBe('front-i');

            await page.getByRole('button', { name: 'Toggle Sidebar', exact: true }).click();
            await page.getByRole('tab', { name: 'Bookmarks', exact: true }).click();
            await page.locator('.document-bookmarks-toolbar__actions button').first().click();
            const chapterRow = page.locator('.pdf-bookmark-item-row').filter({ hasText: 'Chapter' }).first();
            await chapterRow.hover();
            await chapterRow.locator('.pdf-bookmark-item-actions-trigger').click();
            await page.locator('.bookmarks-context-menu .pdf-context-menu__action').first().click();
            const bookmarkInput = page.locator('.pdf-bookmark-item-input');
            await bookmarkInput.waitFor({ state: 'visible' });
            await bookmarkInput.fill('Chapter renamed');
            await bookmarkInput.press('Enter');
            await expect
                .poll(() => page.locator('.pdf-bookmark-item-row').filter({ hasText: 'Chapter renamed' }).count())
                .toBeGreaterThan(0);

            await page.getByRole('tab', { name: 'Pages', exact: true }).click();
            await page.locator('[data-thumbnail-page="2"]').first().click({ button: 'right' });
            await page.getByRole('menuitem', { name: 'Delete Pages', exact: true }).click();
            await expect.poll(() => page.locator('.page-controls-total').textContent()).toBe('3');
            await settleActiveOpen(page);

            await page.getByRole('button', { name: 'Save options', exact: true }).click();
            const [download] = await Promise.all([
                page.waitForEvent('download'),
                page.getByRole('menuitem', { name: /^Save As/u }).click(),
            ]);
            const saved = await PDFDocument.load(await readDownloadBytes(download));
            expect(saved.getPageCount()).toBe(3);

            // Internal link on page 1 must remap from old page 3 to new page 2.
            const savedLink = saved.getPage(0).node.lookup(PDFName.of('Annots'), PDFArray).lookup(0, PDFDict);
            const savedLinkDest = savedLink.lookup(PDFName.of('Dest'), PDFArray);
            expect(savedLinkDest.get(0)).toEqual(saved.getPage(1).ref);

            // Catalog /Dests must remap chapter-three to new page 2 while outlines retain all target types.
            const savedDests = saved.catalog.lookup(PDFName.of('Dests'), PDFDict);
            expect(savedDests.lookup(PDFName.of('chapter-three'), PDFArray).get(0)).toEqual(saved.getPage(1).ref);
            const savedOutlineRows: Array<{
                title: string;
                dest: string | undefined;
                action: string | undefined;
                uri: string | undefined;
            }> = [];
            let cursor = saved.catalog.lookup(PDFName.of('Outlines'), PDFDict).lookupMaybe(PDFName.of('First'), PDFDict);
            while (cursor) {
                const actionDict = cursor.lookupMaybe(PDFName.of('A'), PDFDict);
                savedOutlineRows.push({
                    title: cursor.lookup(PDFName.of('Title'), PDFString, PDFHexString).decodeText(),
                    dest: cursor.get(PDFName.of('Dest'))?.toString(),
                    action: actionDict?.toString(),
                    uri: actionDict?.lookupMaybe(PDFName.of('URI'), PDFString, PDFHexString)?.decodeText(),
                });
                cursor = cursor.lookupMaybe(PDFName.of('Next'), PDFDict);
            }
            expect(savedOutlineRows.map((row) => row.title)).toEqual(['Chapter renamed', 'Named', 'Remote', 'Launch', 'Site']);
            expect(savedOutlineRows[1]?.dest).toMatch(/chapter-three/u);
            expect(savedOutlineRows[2]?.action).toContain('/GoToR');
            expect(savedOutlineRows[2]?.action).toContain('other.pdf');
            expect(savedOutlineRows[2]?.action).toContain('remote-chapter');
            expect(savedOutlineRows[3]?.action).toContain('/Launch');
            expect(savedOutlineRows[3]?.action).toContain('tool.exe');
            expect(savedOutlineRows[4]?.action).toContain('/URI');
            expect(savedOutlineRows[4]?.uri).toBe('https://example.org/a?b=1');

            // Page labels must remap cleanly: page 1 stays front-i, page 2 starts chapter-1.
            const nums = saved.catalog.lookup(PDFName.of('PageLabels'), PDFDict).lookup(PDFName.of('Nums'), PDFArray);
            const labelRanges: Array<{ start: number; prefix: string }> = [];
            for (let index = 0; index < nums.size(); index += 2) {
                const start = Number(nums.get(index).toString());
                const dict = nums.lookup(index + 1, PDFDict);
                const prefix = dict.lookupMaybe(PDFName.of('P'), PDFString, PDFHexString)?.decodeText() ?? '';
                labelRanges.push({ start, prefix });
            }
            expect(labelRanges).toEqual([
                { start: 0, prefix: 'front-' },
                { start: 1, prefix: 'chapter-' },
            ]);
        } finally {
            await context.close();
        }
    });
});
