import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { build } from 'esbuild';
import { PDFDocument } from 'pdf-lib';
import { expect, it } from 'vitest';
import type { Page } from 'playwright';
import { createMirrorPublisher, isPublishedToMirror, publicVerificationAssets, publishBuild } from '@scripts/deployYandex';
import { BROWSER_WASM_IMMUTABLE_CACHE, browserWasmCohorts } from '@scripts/stage-browser-wasm.mjs';
import { closeChromiumBrowser, connectOrLaunchChromium } from './browserIntegrationChromium';

const bucket = 'pw10c';
const digest = (body: Buffer) => createHash('sha256').update(body).digest('hex');
const asset = (key: string, body: Buffer<ArrayBuffer>) => ({ key, body, sha256: digest(body) });

async function browserBuild(name: string, binary: Buffer<ArrayBuffer>, glue: Buffer<ArrayBuffer>, pageOps: Buffer<ArrayBuffer>) {
    const cohorts = browserWasmCohorts((source) => {
        switch (source) {
            case 'public/wasm/evb-qpdf.wasm':
                return digest(binary);
            case 'public/wasm/evb-qpdf.mjs':
                return digest(glue);
            case 'public/wasm/evb-pdf-page-ops.wasm':
                return digest(pageOps);
            default:
                return digest(Buffer.from(source));
        }
    });
    const engineKeys = new Set(cohorts.filter(({ mirror }) => mirror).flatMap(({ members }) => members.map(({ key }) => key)));
    const allMembers = cohorts.flatMap(({ members }) => members);
    const keyFor = (file: string) => allMembers.find(({ name }) => name === file)!.key;
    const wasm = asset(keyFor('evb-qpdf.wasm'), binary);
    const factory = asset(keyFor('evb-qpdf.mjs'), glue);
    const pageEngine = asset(keyFor('evb-pdf-page-ops.wasm'), pageOps);
    const threaded = keyFor('evb-scan-cleanup-threads.wasm');
    const worker = `_nuxt/qpdf-${name}.js`;

    const bundle = async (contents: string) => {
        const result = await build({
            stdin: { contents, resolveDir: process.cwd(), loader: 'ts' },
            bundle: true,
            format: 'esm',
            write: false,
            plugins: [
                {
                    name: 'fixture-wasm-cohort',
                    setup(builder) {
                        builder.onLoad({ filter: /browserWasmAssets\.generated\.json$/ }, () => ({
                            loader: 'json',
                            contents: JSON.stringify(Object.fromEntries(allMembers.map(({ name, key }) => [name, { path: `/${key}` }]))),
                        }));
                    },
                },
            ],
        });
        return Buffer.from(result.outputFiles[0]!.contents);
    };
    const workerCode = await bundle(`
        import './app/platform/browser-api/browserQpdfEngine.worker';
        self.postMessage({isolated: self.crossOriginIsolated});
    `);
    const appCode = await bundle(`
        import {warmBrowserPdfOpenEngines} from './app/platform/browser-api/warmBrowserPdfOpenEngines';
        warmBrowserPdfOpenEngines();
        window.startQpdf = () => new Worker('/${worker}', {type: 'module'});
    `);
    return {
        assets: [
            asset(
                'index.html',
                Buffer.from(`<!doctype html><title>${name}</title><script type="module" src="/_nuxt/app-${name}.js"></script>`),
            ),
            asset(`_nuxt/app-${name}.js`, appCode),
            asset(worker, workerCode),
            wasm,
            factory,
            pageEngine,
            asset(threaded, binary),
        ].filter(({ key }) => isPublishedToMirror(key, engineKeys)),
        wasm,
        factory,
        threaded,
        worker,
    };
}

async function runQpdf(page: Page, pdf: Uint8Array) {
    return page.evaluate(
        async (input) => {
            const worker = (window as Window & { startQpdf?: () => Worker }).startQpdf?.();
            if (!worker) {
                throw new Error('The viewer fixture did not load.');
            }
            let isolated: boolean | undefined;
            try {
                return await new Promise((resolve, reject) => {
                    worker.onerror = (event) => reject(new Error(event.message));
                    worker.onmessage = ({ data }) => {
                        if ('isolated' in data) {
                            isolated = data.isolated;
                        } else if (data.id === 1) {
                            resolve({ isolated, reply: data });
                        }
                    };
                    worker.postMessage({ id: 1, type: 'run', payload: { command: 'page-count', input: new Uint8Array(input) } });
                });
            } finally {
                worker.terminate();
            }
        },
        [...pdf],
    );
}

it('keeps both real qpdf workers usable across mirror rollover, failed updates and rollback', async () => {
    const [binary, glue, pageOps] = await Promise.all([
        readFile('public/wasm/evb-qpdf.wasm'),
        readFile('public/wasm/evb-qpdf.mjs'),
        readFile('public/wasm/evb-pdf-page-ops.wasm'),
    ]);
    const a = await browserBuild('A', binary, glue, pageOps);
    // A custom section changes the actual engine bytes without altering its instruction or import ABI.
    const b = await browserBuild(
        'B',
        Buffer.concat([binary, Buffer.from([0, 2, 1, 66])]),
        Buffer.concat([glue, Buffer.from('\n// cohort B\n')]),
        pageOps,
    );
    expect(a.wasm.key).not.toBe(b.wasm.key);
    expect(a.factory.key).not.toBe(b.factory.key);

    const objects = new Map<string, { body: Buffer; headers: Record<string, string> }>();
    const writes: string[] = [];
    let conflict = '';
    let corrupt = '';
    let failIndex = false;
    const server = createServer(async (request, response) => {
        const requested = request.url!.slice(1);
        const storeRequest = requested.startsWith(`${bucket}/`);
        const key = storeRequest ? requested.slice(bucket.length + 1) : requested || 'index.html';
        if (request.method === 'PUT') {
            const body = Buffer.concat(await Array.fromAsync(request as AsyncIterable<Buffer>));
            const headers = Object.fromEntries(
                Object.entries(request.headers).filter((entry): entry is [string, string] => typeof entry[1] === 'string'),
            );
            if (key === conflict) {
                conflict = '';
                objects.set(key, objects.get(a.wasm.key)!);
            }
            if (request.headers['if-none-match'] === '*' && objects.has(key)) {
                response.writeHead(412).end();
                return;
            }
            writes.push(key);
            objects.set(key, { body, headers });
            if (key === 'index.html' && failIndex) {
                failIndex = false;
                response.writeHead(500).end();
                return;
            }
            response.writeHead(200).end();
            return;
        }
        const object = objects.get(!storeRequest && key === corrupt ? a.factory.key : key);
        if (!object) {
            response.writeHead(404).end();
            return;
        }
        const headers = Object.fromEntries(
            Object.entries(object.headers).filter(([name]) => ['content-type', 'content-encoding', 'cache-control'].includes(name)),
        );
        response.writeHead(200, headers).end(request.method === 'GET' ? object.body : undefined);
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const address = server.address();
    if (!address || typeof address === 'string') {
        throw new Error('Expected a loopback TCP server.');
    }
    const origin = `http://127.0.0.1:${address.port}`;
    const publisher = createMirrorPublisher(
        (method, key, options) => fetch(`${origin}/${key}`, { method, headers: options?.headers ?? {}, body: options?.body ?? null }),
        bucket,
        origin,
    );
    const deploy = (build: typeof a) => {
        let receipt = '';
        return publishBuild(build.assets, {
            upload: (entry) => publisher.put(entry),
            verify: publisher.verify,
            publishIndex: async (index) => {
                receipt = await publisher.publishIndex(index, publicVerificationAssets(build.assets), { source_sha: build.wasm.sha256 });
            },
        }).then(() => receipt);
    };

    const browser = await connectOrLaunchChromium();
    try {
        const pdf = await PDFDocument.create();
        pdf.addPage();
        const input = await pdf.save();
        const receipt = await deploy(a);
        const context = await browser.newContext();
        const tabA = await context.newPage();
        const warm = tabA.waitForResponse(`${origin}/${a.wasm.key}`);
        await tabA.goto(origin);
        const warmed = await warm;
        expect(await warmed.finished()).toBeNull();
        expect(warmed.headers()['cache-control']).toBe(BROWSER_WASM_IMMUTABLE_CACHE);
        expect(warmed.headers()['content-type']).toBe('application/wasm');
        expect(await tabA.evaluate(() => crossOriginIsolated)).toBe(false);
        expect((await fetch(`${origin}/${a.threaded}`)).status).toBe(404);

        writes.length = 0;
        await deploy(a);
        expect(writes.filter((key) => a.assets.some((entry) => entry.key === key))).toEqual(['index.html']);

        conflict = b.wasm.key;
        await expect(deploy(b)).rejects.toThrow(/differs in decoded bytes or headers/u);
        expect(objects.get(b.wasm.key)).toBe(objects.get(a.wasm.key));
        expect(await (await fetch(origin)).text()).toContain('<title>A</title>');
        objects.delete(b.wasm.key);

        corrupt = b.factory.key;
        await expect(deploy(b)).rejects.toThrow(/differs in decoded bytes or headers/u);
        expect(await (await fetch(origin)).text()).toContain('<title>A</title>');
        corrupt = '';

        failIndex = true;
        await expect(deploy(b)).rejects.toThrow(/Upload failed: index.html/u);
        expect(await (await fetch(origin)).text()).toContain('<title>A</title>');
        await deploy(b);

        const tabB = await context.newPage();
        await tabB.goto(origin);
        expect(await tabB.title()).toBe('B');
        expect(await tabB.evaluate(() => crossOriginIsolated)).toBe(false);

        const oldWorker = tabA.waitForRequest(`${origin}/${a.worker}`);
        const oldWasm = tabA.waitForRequest(`${origin}/${a.wasm.key}`);
        const oldGlue = tabA.waitForRequest(`${origin}/${a.factory.key}`);
        const result = { isolated: false, reply: { ok: true, data: { exitCode: 0, stdout: '1\n' } } };
        expect(await runQpdf(tabA, input)).toMatchObject(result);
        expect((await oldWasm).url()).toBe(warmed.url());
        await Promise.all([oldWorker, oldGlue]);
        expect(await runQpdf(tabB, input)).toMatchObject(result);

        // The rollback verifies each dependency before writing the saved shell.
        const oldObject = objects.get(a.factory.key)!;
        objects.set(a.factory.key, objects.get(b.factory.key)!);
        await expect(publisher.rollback(receipt)).rejects.toThrow(/differs in decoded bytes or headers/u);
        expect(await (await fetch(origin)).text()).toContain('<title>B</title>');
        objects.set(a.factory.key, oldObject);
        writes.length = 0;
        await publisher.rollback(receipt);
        expect(writes).toEqual(['index.html']);
        const restored = await fetch(origin);
        expect(restored.headers.get('cache-control')).toBe('no-cache, max-age=0, must-revalidate');
        expect(await restored.text()).toContain('<title>A</title>');
        expect(await runQpdf(tabB, input)).toMatchObject(result);
    } finally {
        await closeChromiumBrowser(browser);
        await new Promise<void>((resolve) => server.close(() => resolve()));
    }
});
