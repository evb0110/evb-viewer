import { closeSync, fstatSync, openSync, readSync } from 'node:fs';
import { copyFile, mkdtemp, readFile, rm, truncate } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { expect, it, onTestFinished } from 'vitest';
import { createDjvuLibreEngine, type IDjvuLibreDocument, type TDjvuLibreModuleFactory } from '@djvu-core/djvuLibreEngine';
import { loadStagedWasmFixture, resolvePinnedWasmGlue } from '../stagedWasmFixture';

const source = 'tests/fixtures/djvu/sources/indirect';
const firstComponent = 'low-dpi.djvu';
const lateComponent = 'high-dpi.djvu';
const render = (doc: IDjvuLibreDocument, page: number) => doc.renderPage(page, { pixelFormat: 'rgb' });

async function describeLatePage(doc: IDjvuLibreDocument) {
    const { pageCount } = await doc.getDocInfo();
    const { width, height, dpi } = await doc.getPageInfo(2);
    const { bytes, ...rendered } = await render(doc, 2);
    return { info: { pageCount, width, height, dpi, rendered }, rgb: Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength) };
}

it('decodes matching RGB through positional files and async browser components, then reopens after a late truncated component', async () => {
    const { module } = loadStagedWasmFixture('public/wasm/evb-djvulibre.wasm');
    const glue = resolvePinnedWasmGlue('public/wasm/evb-djvulibre.mjs');
    const { default: factory } = (await import(pathToFileURL(glue).href)) as { default: TDjvuLibreModuleFactory };
    const loadEngine = async () => ({ module, factory });
    const desktop = createDjvuLibreEngine({ loadEngine });
    const browser = createDjvuLibreEngine({ loadEngine });
    const dir = await mkdtemp(join(tmpdir(), 'evb-djvu-host-parity-'));
    onTestFinished(async () => {
        desktop.dispose();
        browser.dispose();
        await rm(dir, { recursive: true, force: true });
    });
    const initBytes = await readFile(join(source, 'index.djvu'));
    const components = new Map<string, Blob>();
    for (const name of [firstComponent, lateComponent]) {
        await copyFile(join(source, name), join(dir, name));
        components.set(name, new Blob([Uint8Array.from(await readFile(join(source, name)))]));
    }

    const openDesktop = () =>
        desktop.openDocument({
            initBytes,
            readComponentSync(name) {
                expect(components.has(name)).toBe(true);
                const fd = openSync(join(dir, name), 'r');
                try {
                    const bytes = Buffer.alloc(fstatSync(fd).size);
                    const count = readSync(fd, bytes, 0, bytes.length, 0);
                    return bytes.subarray(0, count);
                } finally {
                    closeSync(fd);
                }
            },
        });
    const openBrowser = () =>
        browser.openDocument({
            initBytes,
            async readComponentAsync(name) {
                return new Uint8Array(await components.get(name)!.arrayBuffer());
            },
        });
    const withDocument = async <T>(open: () => Promise<IDjvuLibreDocument>, run: (doc: IDjvuLibreDocument) => Promise<T>) => {
        const doc = await open();
        try {
            return await run(doc);
        } finally {
            doc.close();
        }
    };

    const clean = await withDocument(openDesktop, describeLatePage);
    expect(clean.info).toEqual({
        pageCount: 2,
        width: 512,
        height: 512,
        dpi: 300,
        rendered: { width: 512, height: 512, format: 'rgb', present: true },
    });
    expect(clean.rgb).toHaveLength(512 * 512 * 3);
    const expectLatePage = async (open: () => Promise<IDjvuLibreDocument>) => {
        const actual = await withDocument(open, describeLatePage);
        expect(actual.info).toEqual(clean.info);
        expect(actual.rgb.equals(clean.rgb)).toBe(true);
    };
    await expectLatePage(openBrowser);

    const latePath = join(dir, lateComponent);
    const goodBlob = components.get(lateComponent)!;
    const damageDesktop = () => truncate(latePath, 16);
    const damageBrowser = () => components.set(lateComponent, goodBlob.slice(0, 16));
    for (const [open, damage] of [
        [openDesktop, damageDesktop],
        [openBrowser, damageBrowser],
    ] as const) {
        await withDocument(open, async (doc) => {
            expect(await render(doc, 1)).toMatchObject({ width: 640, height: 480, present: true });
            // Retain FORM:DJVU and its declared size. The rest of the component cannot be read.
            await damage();
            await expect(render(doc, 2).then(({ present }) => present)).rejects.toThrow(/EOF/u);
        });
    }

    await copyFile(join(source, lateComponent), latePath);
    components.set(lateComponent, goodBlob);
    await expectLatePage(openDesktop);
    await expectLatePage(openBrowser);
});
