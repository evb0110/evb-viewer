import {browserWasmPath} from '@app/platform/browser/browserWasmAssets';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {closeSync} from 'node:fs';
import {mkdtemp, readFile, readdir, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {decodePDFRawStream, PDFArray, PDFDict, PDFDocument, PDFHexString, PDFName, PDFNumber, PDFRawStream, PDFString} from 'pdf-lib';
import UTIF from 'utif';
import {afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi} from 'vitest';
import type {TBrowserDjvuWorkerResponse} from '@app/platform/browser-api/browserDjvuEngine.worker';
import {readLoadedWasmDigest} from '@app/platform/browser/loadWasmWithDeadline';
import * as browserPageOps from '@app/platform/browser/pdfPageEngine';
import {
    BYTES_HEADER,
    FILE_REQUEST_HEADER,
    OPERATION_CODES,
    REQUEST_MAGIC,
    REQUEST_VERSION_FILES,
    RESPONSE_JSON,
    RESPONSE_WRITTEN,
    U32_BYTES,
    WRITTEN_HEADER,
} from '@contracts/browserPageOpsWasm.generated';
import {type IBrowserQpdfFileRunResult, type IBrowserQpdfInterleaveRun} from '@contracts/browserQpdfEngine';
import {createDjvuLibreEngine} from '@djvu-core/djvuLibreEngine';
import type {IDjvuRenderedPage, TDjvuLibreModuleFactory} from '@djvu-core/djvuLibreTypes';
import {executeDesktopQpdfCommand, loadQpdfModuleFactory, type TQpdfEmscriptenFactory} from '@node-runtime/qpdfWasmRunner';
import {extractQpdfWarnings, QPDF_SUCCESS_EXIT_CODES, type TQpdfCommand} from '@pdf-core/qpdfCommands';
import {encodeMultiPageTiffHeader} from '@pdf-core/tiffEncoding';
import {createPdfPageOpsWasmRunner, type IHostIoContext, type IPdfPageOpsWasmRunner} from '@node-runtime/pdfPageOpsWasmRunner';
import {loadStagedWasmFixture, resolvePinnedWasmGlue} from '../stagedWasmFixture';
import {BROWSER_WASM_ORIGIN, installBrowserWasmHostShim, SyncBlob} from './browserWasmHostShim';

const PAGE_OPS_WASM = 'evb-pdf-page-ops.wasm';
const QPDF_WASM = 'evb-qpdf.wasm';
const DJVU_WASM = 'evb-djvulibre.wasm';
const QPDF_GLUE_URL = `${BROWSER_WASM_ORIGIN}${browserWasmPath('evb-qpdf.mjs')}`;
const DJVU_GLUE_URL = `${BROWSER_WASM_ORIGIN}${browserWasmPath('evb-djvulibre.mjs')}`;
const STARTUP_FAILURES = ['instantiate rejection', 'receive throw'] as const;
const encode = new TextEncoder();
const decode = new TextDecoder();
type TStartupFailure = (typeof STARTUP_FAILURES)[number];
type TQpdfFault = TStartupFailure | 'single-stream diagnostic';
type TBrowserQpdfReply =
    {ok: true; data: IBrowserQpdfFileRunResult} | {ok: false; error: string; errorEnvelope?: {code: string; message: string}};

function withThrowingReceive<T extends Pick<Parameters<TQpdfEmscriptenFactory>[0], 'instantiateWasm'>>(
    options: T,
    fault?: TStartupFailure,
): T {
    if (fault !== 'receive throw') {
        return options;
    }
    return {
        ...options,
        instantiateWasm(imports) {
            return options.instantiateWasm(imports, () => {
                throw new Error(fault);
            });
        },
    };
}

function injectInstantiationRejection(fault: TStartupFailure) {
    if (fault === 'instantiate rejection') {
        vi.spyOn(WebAssembly, 'instantiate').mockRejectedValueOnce(new Error(fault));
    }
}

function withQpdfFault(factory: TQpdfEmscriptenFactory, getFault: () => TQpdfFault | undefined): TQpdfEmscriptenFactory {
    return async (options) => {
        const fault = getFault();
        if (fault !== 'single-stream diagnostic') {
            return factory(withThrowingReceive(options, fault));
        }
        const instance = await factory(options);
        return {
            FS: instance.FS,
            callMain(args) {
                const exitCode = instance.callMain(args);
                // A real warning-exit rewrite has staged bytes. Feed the native stream-limit
                // diagnostic at the glue boundary without allocating a multi-GiB stream.
                expect(exitCode).toBe(3);
                options.printErr('WARNING: error decoding stream data for object 4 0: basic_string');
                return exitCode;
            },
        };
    };
}

async function stagedDigest(name: string) {
    const {path} = loadStagedWasmFixture(`public/wasm/${name}`);
    return createHash('sha256')
        .update(await readFile(path))
        .digest('hex');
}

type TFileRequest = Omit<browserPageOps.IFileRequest, 'sourceCount'>;

function frame({operation, pages = [], afterPage = 0, payload = new Uint8Array()}: TFileRequest, sourceCount: number) {
    const bytes = new Uint8Array(FILE_REQUEST_HEADER.bytes + pages.length * U32_BYTES + payload.byteLength);
    const view = new DataView(bytes.buffer);
    bytes.set(encode.encode(REQUEST_MAGIC), FILE_REQUEST_HEADER.magic);
    view.setUint32(FILE_REQUEST_HEADER.version, REQUEST_VERSION_FILES, true);
    view.setUint32(FILE_REQUEST_HEADER.operation, operation, true);
    view.setUint32(FILE_REQUEST_HEADER.sourceCount, sourceCount, true);
    view.setUint32(FILE_REQUEST_HEADER.afterPage, afterPage, true);
    view.setUint32(FILE_REQUEST_HEADER.pageCount, pages.length, true);
    for (const [index, page] of pages.entries()) {
        view.setUint32(FILE_REQUEST_HEADER.bytes + index * U32_BYTES, page, true);
    }
    bytes.set(payload, FILE_REQUEST_HEADER.bytes + pages.length * U32_BYTES);
    return bytes;
}

function written(bytes: Uint8Array) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    expect(view.getUint32(WRITTEN_HEADER.kind, true)).toBe(RESPONSE_WRITTEN);
    return {count: view.getUint32(WRITTEN_HEADER.pageCount, true), length: view.getFloat64(WRITTEN_HEADER.length, true)};
}

function readCatalog(bytes: Uint8Array): unknown {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    expect(view.getUint32(BYTES_HEADER.kind, true)).toBe(RESPONSE_JSON);
    expect(view.getUint32(BYTES_HEADER.dataLength, true)).toBe(bytes.length - BYTES_HEADER.bytes);
    return JSON.parse(decode.decode(bytes.subarray(BYTES_HEADER.bytes)));
}

function runDesktopFrames(
    runner: IPdfPageOpsWasmRunner,
    paths: string[],
    output: string,
    request: TFileRequest,
    verify: boolean,
    baseLength: number,
) {
    const io: IHostIoContext = {
        sources: paths.map((path) => ({path, fd: null, len: null})),
        extraOpenOrder: [],
        sink: {
            path: output,
            fd: null,
            inPlace: false,
            originalLen: 0,
            baseSourceLen: baseLength,
            baseCopied: false,
            writtenAny: false,
            maxLen: 0,
        },
        memory: null,
    };
    try {
        const response = runner.runFileRequest(frame(request, paths.length), io);
        if (verify) {
            expect(written(runner.runFileRequest(frame({operation: OPERATION_CODES.verifyWritten}, 0), io))).toEqual(written(response));
        }
        return response;
    } finally {
        for (const {fd} of [...io.sources, io.sink!]) {
            if (fd !== null) {
                closeSync(fd);
            }
        }
    }
}

async function runBrowserFrames(sources: Uint8Array[], request: TFileRequest, verify: boolean, baseLength: number) {
    // The loader instantiates the staged binary with the production createPageOpsHostImports.
    const engine = await browserPageOps.loadPdfPageOpsWasm();
    const sink = browserPageOps.createMemorySink(0);
    if (baseLength > 0) {
        sink.write(sources[0]!, 0);
    }
    function run(request: browserPageOps.IFileRequest) {
        const result = browserPageOps.runFileRequest(engine, request);
        if (!(result instanceof Uint8Array)) {
            throw new Error(JSON.stringify(result));
        }
        return result;
    }
    try {
        return await browserPageOps.withOpenFiles(
            {
                sources: sources.map((bytes) => ({
                    size: bytes.length,
                    read(into, at) {
                        const range = bytes.subarray(at, at + into.length);
                        if (range.length !== into.length) {
                            throw new Error('Short PDF source read');
                        }
                        into.set(range);
                    },
                })),
                sink,
                async copy(copies) {
                    for (const {source, from, length, at} of copies) {
                        sink.write(sources[source]!.subarray(from, from + length), at);
                    }
                },
            },
            async (open) => {
                const response = run({...request, sourceCount: sources.length});
                if (request.operation === OPERATION_CODES.readCatalog) {
                    return {response, output: undefined};
                }
                const receipt = written(response);
                await open.files.copy(open.copies);
                if (verify) {
                    expect(written(run({operation: OPERATION_CODES.verifyWritten, sourceCount: 0}))).toEqual(receipt);
                }
                return {response, output: sink.finish(receipt.length)};
            },
        );
    } finally {
        sink.close();
    }
}

async function makePdf(markers: string[], {catalog = false, splitStreams = false} = {}) {
    const doc = await PDFDocument.create();
    const pages = markers.map((marker) => {
        const page = doc.addPage([300 + marker.charCodeAt(0), 500]);
        const context = doc.context;
        page.node.addContentStream(context.register(context.flateStream(`/${marker} BMC EMC\n`)));
        if (splitStreams) {
            page.node.addContentStream(context.register(context.flateStream('q Q\n')));
        }
        return page;
    });
    if (catalog) {
        const {context} = doc;
        const outlines = context.obj({Type: 'Outlines', Count: pages.length});
        const root = context.register(outlines);
        const bookmarks = pages.map((page, index) =>
            context.obj({Parent: root, Title: PDFString.of(markers[index]!), Dest: [page.ref, 'Fit']}),
        );
        const refs = bookmarks.map((bookmark) => context.register(bookmark));
        bookmarks.forEach((bookmark, index) => {
            if (index > 0) {
                bookmark.set(PDFName.of('Prev'), refs[index - 1]!);
            }
            if (index + 1 < refs.length) {
                bookmark.set(PDFName.of('Next'), refs[index + 1]!);
            }
        });
        outlines.set(PDFName.of('First'), refs[0]!);
        outlines.set(PDFName.of('Last'), refs.at(-1)!);
        doc.catalog.set(PDFName.of('Outlines'), root);
        doc.catalog.set(
            PDFName.of('PageLabels'),
            context.obj({Nums: markers.flatMap((marker, index) => [index, {P: PDFString.of(marker)}])}),
        );
    }
    return doc.save({useObjectStreams: false});
}

function pageMarkers(doc: PDFDocument) {
    return doc.getPages().map((page) => {
        const contents = page.node.Contents();
        const streams = contents instanceof PDFArray ? contents.asArray().map((ref) => doc.context.lookup(ref)) : [contents];
        return streams.flatMap((stream) => {
            if (!(stream instanceof PDFRawStream)) {
                throw new Error('Expected a PDF content stream');
            }
            return [...decode.decode(decodePDFRawStream(stream).decode()).matchAll(/\/([A-Z]) BMC/gu)].map((match) => match[1]);
        });
    });
}

function catalogTargets(doc: PDFDocument) {
    const {context} = doc;
    const outline = doc.catalog.lookup(PDFName.of('Outlines'), PDFDict);
    const pages = doc.getPages();
    const bookmarks: {title: string; page: number | null}[] = [];
    let item = outline.lookupMaybe(PDFName.of('First'), PDFDict);
    const seen = new Set<PDFDict>();
    while (item) {
        expect(seen.has(item)).toBe(false);
        seen.add(item);
        const destination = item.lookupMaybe(PDFName.of('Dest'), PDFArray)?.get(0);
        const title = item.lookup(PDFName.of('Title'), PDFString, PDFHexString);
        bookmarks.push({title: title.decodeText(), page: destination ? pages.findIndex((page) => page.ref === destination) + 1 : null});
        item = item.lookupMaybe(PDFName.of('Next'), PDFDict);
    }
    const numbers = doc.catalog.lookup(PDFName.of('PageLabels'), PDFDict).lookup(PDFName.of('Nums'), PDFArray);
    const labels = [];
    for (let index = 0; index < numbers.size(); index += 2) {
        const label = context.lookup(numbers.get(index + 1), PDFDict).lookup(PDFName.of('P'), PDFString, PDFHexString);
        labels.push({pageIndex: numbers.lookup(index, PDFNumber).asNumber(), prefix: label.decodeText()});
    }
    return {bookmarks, labels};
}

function expectPopplerPages(path: string, count: number) {
    const info = spawnSync('pdfinfo', ['-box', '-f', '1', '-l', String(count), path], {
        encoding: 'utf8',
        env: {...process.env, LC_ALL: 'C'},
    });
    if ((info.error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') {
        return undefined;
    }
    expect(info.error).toBeUndefined();
    expect(info.status, info.stderr).toBe(0);
    expect(info.stdout).toMatch(new RegExp(`^Pages:\\s+${count}$`, 'mu'));
    return info.stdout;
}

describe.each(['desktop-fd', 'browser-shim'] as const)('%s PageOps and qpdf WASM contract', (host) => {
    let root: string;
    let runner: IPdfPageOpsWasmRunner | undefined;
    let browser: ReturnType<typeof installBrowserWasmHostShim> | undefined;
    let browserQpdf: (request: object) => Promise<TBrowserQpdfReply>;
    let qpdfFactory: TQpdfEmscriptenFactory;
    let djvuFactory: TDjvuLibreModuleFactory;
    let qpdfFault: TQpdfFault | undefined;
    let djvuFault: TStartupFailure | undefined;

    beforeAll(async () => {
        const qpdfGlue = await loadQpdfModuleFactory(resolvePinnedWasmGlue('public/wasm/evb-qpdf.mjs'));
        const djvuGlue = pathToFileURL(resolvePinnedWasmGlue('public/wasm/evb-djvulibre.mjs')).href;
        const {default: realDjvuFactory} = (await import(/* @vite-ignore */ djvuGlue)) as {default: TDjvuLibreModuleFactory};
        qpdfFactory = withQpdfFault(qpdfGlue, () => qpdfFault);
        djvuFactory = (options) => realDjvuFactory(withThrowingReceive(options, djvuFault));
        if (host === 'browser-shim') {
            vi.doMock(QPDF_GLUE_URL, () => ({default: qpdfFactory}));
            vi.doMock(DJVU_GLUE_URL, () => ({default: djvuFactory}));
            browser = installBrowserWasmHostShim(() => root, ([PAGE_OPS_WASM, QPDF_WASM, DJVU_WASM] as const).map(browserWasmPath));
            browserQpdf = await browser.worker<TBrowserQpdfReply>(() => import('@app/platform/browser-api/browserQpdfEngine.worker'));
        }
    });

    beforeEach(async () => {
        root = await mkdtemp(join(tmpdir(), 'evb-wasm-host-parity-'));
        if (host === 'desktop-fd') {
            runner = createPdfPageOpsWasmRunner(loadStagedWasmFixture(`public/wasm/${PAGE_OPS_WASM}`).module);
        }
    });

    afterEach(async () => {
        runner?.dispose();
        qpdfFault = djvuFault = undefined;
        vi.restoreAllMocks();
        try {
            expect(browser?.openHandles.size ?? 0).toBe(0);
        } finally {
            await rm(root, {recursive: true, force: true});
        }
    });

    afterAll(() => {
        if (browser) {
            browserPageOps.discardPdfPageOpsWasm();
            browser.dispose();
            vi.doUnmock(QPDF_GLUE_URL);
            vi.doUnmock(DJVU_GLUE_URL);
        }
    });

    async function runPageOps(request: TFileRequest, sources: Uint8Array[], mode: 'structure' | 'append' | 'read') {
        const outputPath = join(root, 'edited.pdf');
        const baseLength = mode === 'append' ? sources[0]!.length : 0;
        if (host === 'browser-shim') {
            const {response, output} = await runBrowserFrames(sources, request, mode === 'structure', baseLength);
            if (output) {
                expect(output.length).toBe(written(response).length);
                await writeFile(outputPath, output);
            }
            return {response, output, outputPath};
        }
        const paths = sources.map((_, index) => join(root, `source-${index}.pdf`));
        await Promise.all(paths.map((path, index) => writeFile(path, sources[index]!)));
        const response = runDesktopFrames(runner!, paths, outputPath, request, mode === 'structure', baseLength);
        const output = mode === 'read' ? undefined : await readFile(outputPath);
        if (output) {
            expect(output.length).toBe(written(response).length);
        }
        return {response, output, outputPath};
    }

    it('runs the desktop-pinned PageOps and qpdf bytes', async () => {
        const [pageOpsDigest, qpdfDigest] = await Promise.all([stagedDigest(PAGE_OPS_WASM), stagedDigest(QPDF_WASM)]);
        const input = await makePdf(['A']);
        const catalog = await runPageOps({operation: OPERATION_CODES.readCatalog}, [input], 'read');
        expect(readCatalog(catalog.response)).toEqual({bookmarks: [], pageLabels: []});
        expect(await runQpdf('digest', input, {command: 'page-count'})).toMatchObject({exitCode: 0, stdout: '1\n'});
        if (host === 'browser-shim') {
            expect(await (await browserPageOps.loadPdfPageOpsWasm()).digest).toBe(pageOpsDigest);
            const url = `${BROWSER_WASM_ORIGIN}${browserWasmPath(QPDF_WASM)}`;
            expect(await readLoadedWasmDigest(url)).toBe(qpdfDigest);
        }
    });

    it.each([
        {
            name: 'delete',
            request: {operation: OPERATION_CODES.deletePages, pages: [2]},
            order: ['A', 'C'],
            bookmarks: [
                {title: 'A', page: 1},
                {title: 'B', page: null},
                {title: 'C', page: 2},
            ],
        },
        {
            name: 'reorder',
            request: {operation: OPERATION_CODES.reorderPages, pages: [3, 1, 2]},
            order: ['C', 'A', 'B'],
            bookmarks: [
                {title: 'A', page: 2},
                {title: 'B', page: 3},
                {title: 'C', page: 1},
            ],
        },
        {
            name: 'insert',
            request: {operation: OPERATION_CODES.insertPages, afterPage: 1},
            order: ['A', 'X', 'B', 'C'],
            bookmarks: [
                {title: 'A', page: 1},
                {title: 'B', page: 3},
                {title: 'C', page: 4},
            ],
        },
    ])('$name preserves page streams and remaps bookmarks and page labels', async ({name, request, order, bookmarks}) => {
        const sources = [await makePdf(['A', 'B', 'C'], {catalog: true})];
        if (name === 'insert') {
            sources.push(await makePdf(['X'], {catalog: true}));
        }
        const {response, output, outputPath} = await runPageOps(request, sources, 'structure');
        expect(written(response).count).toBe(order.length);
        const saved = await PDFDocument.load(output!);
        expect(pageMarkers(saved)).toEqual(order.map((marker) => [marker]));
        const labels = order.map((prefix, pageIndex) => ({prefix, pageIndex}));
        expect(catalogTargets(saved)).toEqual({bookmarks, labels});
        expectPopplerPages(outputPath, order.length);
        const catalog = await runPageOps({operation: OPERATION_CODES.readCatalog}, [output!], 'read');
        expect(readCatalog(catalog.response)).toEqual({
            bookmarks: bookmarks.map(({title, page}) => expect.objectContaining({title, pageIndex: page === null ? null : page - 1})),
            pageLabels: labels,
        });
    });

    it.each([
        {
            name: 'crop',
            request: {
                operation: OPERATION_CODES.cropFile,
                pages: [2],
                payload: encode.encode(JSON.stringify({top: 20, bottom: 30, left: 40, right: 50})),
            },
            crop: {x: 40, y: 30, width: 276, height: 450},
            rotation: 0,
        },
        {
            name: 'rotate',
            request: {
                operation: OPERATION_CODES.saveMutations,
                payload: encode.encode(
                    JSON.stringify({mutations: {pageRotations: [{pageIndex: 1, angle: 90}]}, modifiedAt: 'D:20260101000000Z'}),
                ),
            },
            crop: {x: 0, y: 0, width: 366, height: 500},
            rotation: 90,
        },
    ])('$name appends a revision that changes only the selected page geometry', async ({request, crop, rotation}) => {
        const source = await makePdf(['A', 'B']);
        const {response, output, outputPath} = await runPageOps(request, [source], 'append');
        expect(written(response).count).toBe(2);
        expect(output!.length).toBeGreaterThan(source.length);
        expect(Buffer.from(output!.subarray(0, source.length))).toEqual(Buffer.from(source));
        const pdf = await PDFDocument.load(output!);
        expect(pageMarkers(pdf)).toEqual([['A'], ['B']]);
        expect(pdf.getPages().map((page) => page.getMediaBox())).toEqual([
            {x: 0, y: 0, width: 365, height: 500},
            {x: 0, y: 0, width: 366, height: 500},
        ]);
        expect(pdf.getPages().map((page) => page.getCropBox())).toEqual([{x: 0, y: 0, width: 365, height: 500}, crop]);
        expect(pdf.getPages().map((page) => page.getRotation().angle)).toEqual([0, rotation]);
        const info = expectPopplerPages(outputPath, 2);
        if (info) {
            expect(info).toMatch(new RegExp(`^Page\\s+2 rot:\\s+${rotation}$`, 'mu'));
            const line = info.match(/^Page\s+2 CropBox:\s+(.+)$/mu)?.[1];
            expect(line?.trim().split(/\s+/u).map(Number)).toEqual([crop.x, crop.y, crop.x + crop.width, crop.y + crop.height]);
        }
    });
    type TQpdfOperation =
        | {command: 'check' | 'page-count' | 'rewrite'}
        | {command: 'compact-interleave'; secondary: Uint8Array; runs: IBrowserQpdfInterleaveRun[]}
        | {command: 'page-subset'; pages: number[]};

    async function runQpdf(name: string, input: Uint8Array, request: TQpdfOperation) {
        const outputFile = `${name}.pdf`;
        const outputPath = join(root, outputFile);
        const readsOnly = request.command === 'check' || request.command === 'page-count';
        if (host === 'browser-shim') {
            const blob = new SyncBlob(input);
            let payload: object;
            if (request.command === 'compact-interleave') {
                payload = {
                    command: request.command,
                    primaryInput: blob,
                    secondaryInput: new SyncBlob(request.secondary),
                    runs: request.runs,
                    outputFile,
                };
            } else if (request.command === 'page-subset') {
                const rejected = await browserQpdf({
                    type: 'run',
                    payload: {command: 'page-subset', input: blob, range: request.pages.join(','), outputFile},
                });
                expect(rejected).toMatchObject({ok: false, error: 'Invalid browser qpdf engine request'});
                payload = {
                    command: 'compact-interleave',
                    primaryInput: blob,
                    secondaryInput: blob,
                    runs: request.pages.map((page) => ({source: 'primary', firstPage: page, lastPage: page})),
                    outputFile,
                };
            } else {
                payload = {command: request.command, input: blob, ...(readsOnly ? {} : {outputFile})};
            }
            const reply = await browserQpdf({type: 'run', payload});
            if (!reply.ok) {
                throw Object.assign(new Error(reply.error), {code: reply.errorEnvelope?.code});
            }
            if (!readsOnly) {
                expect(reply.data.outputLength).toBe((await readFile(outputPath)).length);
            }
            return {...reply.data, outputPath};
        }

        const inputPath = join(root, '入力 input.pdf');
        await writeFile(inputPath, input);
        let command: TQpdfCommand;
        if (request.command === 'compact-interleave') {
            const secondaryPath = join(root, 'secondary.pdf');
            await writeFile(secondaryPath, request.secondary);
            command = {
                command: 'assemble-pages',
                primaryInputPath: inputPath,
                pages: request.runs.map(({source, firstPage, lastPage}) => {
                    const range = firstPage === lastPage ? String(firstPage) : `${firstPage}-${lastPage}`;
                    return source === 'primary' ? {source, range} : {source: 'file', inputPath: secondaryPath, range};
                }),
                coalesceContents: true,
                outputPath,
            };
        } else if (request.command === 'page-subset') {
            command = {command: request.command, inputPath, outputPath, range: request.pages.join(',')};
        } else {
            command = {command: request.command, inputPath, outputPath};
        }
        const {module} = loadStagedWasmFixture(`public/wasm/${QPDF_WASM}`);
        const result = await executeDesktopQpdfCommand(module, qpdfFactory, command, {allowedExitCodes: QPDF_SUCCESS_EXIT_CODES});
        return {...result, outputPath};
    }

    async function expectQpdfPages(path: string, markers: string[]) {
        const pdf = await PDFDocument.load(await readFile(path));
        expect(pageMarkers(pdf)).toEqual(markers.map((marker) => [marker]));
        expectPopplerPages(path, markers.length);
        return pdf;
    }

    async function damagedXrefPdf() {
        const input = Buffer.from(await makePdf(['A', 'B']));
        const damaged = input.toString('latin1').replace(/startxref\s+\d+/u, 'startxref\n1');
        return Buffer.from(damaged, 'latin1');
    }

    it('checks, counts and rewrites a clean PDF', async () => {
        const input = await makePdf(['A', 'B']);
        expect(await runQpdf('check', input, {command: 'check'})).toMatchObject({
            exitCode: 0,
            stdout: expect.stringContaining('No syntax or stream encoding errors found'),
            stderr: '',
        });
        expect(await runQpdf('count', input, {command: 'page-count'})).toMatchObject({exitCode: 0, stdout: '2\n', stderr: ''});
        const result = await runQpdf('rewrite', input, {command: 'rewrite'});
        expect(result).toMatchObject({exitCode: 0, stderr: ''});
        await expectQpdfPages(result.outputPath, ['A', 'B']);
    });

    it('interleaves primary and secondary page runs and coalesces their streams', async () => {
        const primary = await makePdf(['A', 'B'], {splitStreams: true});
        const secondary = await makePdf(['X', 'Y', 'Z'], {splitStreams: true});
        const input = await PDFDocument.load(primary);
        expect(input.getPage(0).node.Contents()).toBeInstanceOf(PDFArray);
        const result = await runQpdf('interleave', primary, {
            command: 'compact-interleave',
            secondary,
            runs: [
                {source: 'primary', firstPage: 2, lastPage: 2},
                {source: 'secondary', firstPage: 2, lastPage: 3},
                {source: 'primary', firstPage: 1, lastPage: 1},
            ],
        });
        expect(result).toMatchObject({exitCode: 0, stderr: ''});
        const pdf = await expectQpdfPages(result.outputPath, ['B', 'Y', 'Z', 'A']);
        for (const page of pdf.getPages()) {
            expect(page.node.Contents()).toBeInstanceOf(PDFRawStream);
        }
    });

    it('selects pages in order via page-subset or browser compact-interleave', async () => {
        const result = await runQpdf('subset', await makePdf(['A', 'B', 'C']), {command: 'page-subset', pages: [3, 1]});
        expect(result).toMatchObject({exitCode: 0, stderr: ''});
        await expectQpdfPages(result.outputPath, ['C', 'A']);
    });

    it('publishes a repaired PDF with warning exit 3', async () => {
        const result = await runQpdf('repair', await damagedXrefPdf(), {command: 'rewrite'});
        expect(result.exitCode).toBe(3);
        expect(extractQpdfWarnings(result.stderr)).toEqual(expect.arrayContaining([expect.stringMatching(/file is damaged/u)]));
        await expectQpdfPages(result.outputPath, ['A', 'B']);
    });

    it('refuses to publish a warning-exit rewrite with a single-stream limit diagnostic', async () => {
        qpdfFault = 'single-stream diagnostic';
        await expect(runQpdf('refused', await damagedXrefPdf(), {command: 'rewrite'})).rejects.toMatchObject({
            code: 'too-large',
            message: expect.stringMatching(/error decoding stream data for object 4 0: basic_string/u),
        });
        const output = readFile(join(root, 'refused.pdf'));
        if (host === 'desktop-fd') {
            await expect(output).rejects.toMatchObject({code: 'ENOENT'});
            expect(await readdir(root)).toEqual(['入力 input.pdf']);
        } else {
            expect((await output).length).toBe(0);
        }
    });

    it.each(STARTUP_FAILURES)(
        'qpdf reports a startup %s and executes the next command',
        async (fault) => {
            const input = await makePdf(['A', 'B']);
            qpdfFault = fault;
            injectInstantiationRejection(fault);
            await expect(runQpdf('failed', input, {command: 'page-count'})).rejects.toMatchObject({
                code: host === 'desktop-fd' ? 'native-failure' : 'qpdf-engine-unavailable',
                message: expect.stringContaining(fault),
            });
            qpdfFault = undefined;
            expect(await runQpdf('recovered', input, {command: 'page-count'})).toMatchObject({exitCode: 0, stdout: '2\n'});
        },
        3000,
    );

    it.each(STARTUP_FAILURES)(
        'DjVu reports a startup %s and renders after recovery',
        async (fault) => {
            const initBytes = await readFile('tests/fixtures/djvu/sources/photo-art.djvu');
            const options = {pixelFormat: 'rgba', targetWidth: 32, targetHeight: 24} as const;
            let raster: IDjvuRenderedPage;
            djvuFault = fault;
            injectInstantiationRejection(fault);
            if (browser) {
                // Each fault starts in a cold worker. Its retry uses the same worker.
                vi.resetModules();
                const browserDjvu = await browser.worker<TBrowserDjvuWorkerResponse>(
                    () => import('@app/platform/browser-api/browserDjvuEngine.worker'),
                );
                const open = {type: 'open', initBytes: Uint8Array.from(initBytes).buffer, hasComponents: false};
                expect(await browserDjvu(open)).toMatchObject({ok: false, error: fault});
                djvuFault = undefined;
                expect(await browserDjvu(open)).toMatchObject({ok: true});
                expect(await browserDjvu({type: 'getDocInfo'})).toMatchObject({ok: true, data: {pageCount: 1}});
                const rendered = await browserDjvu({type: 'renderPage', pageNumber: 1, options});
                if (!rendered.ok) {
                    throw new Error(rendered.error);
                }
                raster = rendered.data as IDjvuRenderedPage;
            } else {
                const {module} = loadStagedWasmFixture(`public/wasm/${DJVU_WASM}`);
                const engine = createDjvuLibreEngine({loadEngine: async () => ({module, factory: djvuFactory})});
                try {
                    await expect(engine.openDocument({initBytes})).rejects.toThrow(fault);
                    djvuFault = undefined;
                    const doc = await engine.openDocument({initBytes});
                    try {
                        expect((await doc.getDocInfo()).pageCount).toBe(1);
                        raster = await doc.renderPage(1, options);
                    } finally {
                        doc.close();
                    }
                } finally {
                    engine.dispose();
                }
            }
            expect(raster).toMatchObject({width: 32, height: 24, present: true, format: 'rgba'});
            const {header, firstDataOffset, totalByteLength} = encodeMultiPageTiffHeader([
                {width: 32, height: 24, dataLength: raster.bytes.length},
            ]);
            const tiff = new Uint8Array(totalByteLength);
            tiff.set(header);
            tiff.set(raster.bytes, firstDataOffset);
            const frames = UTIF.decode(tiff);
            expect(frames).toHaveLength(1);
            UTIF.decodeImage(tiff, frames[0]!);
            expect(frames[0]).toMatchObject({width: 32, height: 24});
            expect(UTIF.toRGBA8(frames[0]!)).toEqual(raster.bytes);
        },
        3000,
    );
});
