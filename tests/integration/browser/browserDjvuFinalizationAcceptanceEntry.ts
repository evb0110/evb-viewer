// fallow-ignore-file unused-file -- bundled by browserDjvuFinalizationAcceptance.test.ts for Chromium.

import { PDFDocument, rgb } from 'pdf-lib';
import { browserDjvuCapability } from '@app/platform/browser-api/browserDjvuCapability';
import { browserDurableDjvuJobs } from '@app/platform/browser-api/browserDurableDjvuJobs';
import { browserDocumentStore } from '@app/platform/browserDocumentStore';
import type { IDjvuConvertResult, IDjvuOpenResult } from '@contracts/electronApiDjvu';
import { requireRequestId } from '@contracts/shared';
import { openPickedIndirectDjvu, completeBrowserDjvuOpeningLease } from '@app/platform/browser-api/browserDjvuComponents';
import { openDocumentPaths } from '@app/platform/browser-api/browserWorkingCopyService';
import { runBrowserDjvuConversion } from '@app/platform/browser-api/browserDjvuConversion';
import { createBrowserImageExportCapability } from '@app/platform/browser-api/createBrowserImageExportCapability';
import { requirePageNumber } from '@contracts/pageNumbers';

async function runBrowserDjvuFinalizationAcceptance() {
    const fixtureResponse = await fetch('/fixtures/bitonal-faint-pencil.djvu');
    if (!fixtureResponse.ok) {
        throw new Error(`Failed to load browser DjVu fixture: ${fixtureResponse.status}`);
    }
    const fixtureBytes = new Uint8Array(await fixtureResponse.arrayBuffer());
    const sourcePath = await browserDocumentStore.createStoredDocument('browser-djvu-finalization.djvu', fixtureBytes, {
        mimeType: 'image/vnd.djvu',
        kind: 'source',
        retention: 'transient',
        saveKind: 'generic',
    });
    const outputPath = await browserDocumentStore.createStoredDocument('browser-djvu-finalization.pdf', new Uint8Array(), {
        mimeType: 'application/pdf',
        kind: 'working',
        retention: 'transient',
        saveKind: 'pdf',
    });

    let stopOpenCompletion = () => {};
    try {
        const openRequestId = requireRequestId('browser-djvu-open-finalization');
        const openCompletion = new Promise<IDjvuOpenResult>((resolve) => {
            stopOpenCompletion = browserDjvuCapability.onOpenComplete((result) => {
                if (result.requestId === openRequestId) {
                    resolve(result);
                }
            });
        });
        const openHandle = await browserDjvuCapability.startOpenForViewing(sourcePath, openRequestId);
        const openResult = await openCompletion;
        const openTerminalState = browserDurableDjvuJobs.getState(openHandle.jobId);
        if (!openResult.success) {
            throw new Error(`Browser DjVu open did not succeed: ${openResult.error ?? 'unknown error'}`);
        }
        const requestId = requireRequestId('browser-djvu-finalization');
        const completion = new Promise<IDjvuConvertResult>((resolve) => {
            const stop = browserDjvuCapability.onConvertComplete((result) => {
                if (result.requestId === requestId) {
                    stop();
                    resolve(result);
                }
            });
        });
        const handle = await browserDjvuCapability.startConvertToPdf(sourcePath, outputPath, {
            pdfStrategy: 'direct',
            preserveBookmarks: false,
            requestId,
            subsample: 4,
        });
        const result = await completion;
        const terminalState = browserDurableDjvuJobs.getState(handle.jobId);
        const generatedPdfPath = result.pdfPath;
        if (!result.success || !generatedPdfPath) {
            throw new Error(`Browser DjVu conversion did not produce a PDF: ${result.error ?? 'unknown error'}`);
        }
        const generatedPdfBytes = await browserDocumentStore.read(generatedPdfPath);
        const reopenedPdf = await PDFDocument.load(generatedPdfBytes);
        return {
            sourceByteLength: fixtureBytes.byteLength,
            openSuccess: openResult.success,
            openPageCount: openResult.pageCount,
            openTerminalStatus: openTerminalState?.status ?? null,
            resultSuccess: result.success,
            terminalStatus: terminalState?.status ?? null,
            generatedPdfHeader: new TextDecoder().decode(generatedPdfBytes.slice(0, 5)),
            reopenedPageCount: reopenedPdf.getPageCount(),
        };
    } finally {
        stopOpenCompletion();
        browserDurableDjvuJobs.clearForTests();
        await browserDjvuCapability.releaseViewingPath(sourcePath).catch(() => undefined);
        await browserDocumentStore.remove(outputPath).catch(() => undefined);
        await browserDocumentStore.remove(sourcePath).catch(() => undefined);
    }
}

Reflect.set(globalThis, '__evbRunBrowserDjvuFinalizationAcceptance', runBrowserDjvuFinalizationAcceptance);

function encodeBase64(bytes: Uint8Array) {
    let binary = '';
    for (let offset = 0; offset < bytes.byteLength; offset += 0x8000) {
        binary += String.fromCharCode(...bytes.subarray(offset, offset + 0x8000));
    }
    return btoa(binary);
}

async function stageDjvuFixture(fixturePath: string) {
    const fixtureResponse = await fetch(fixturePath);
    if (!fixtureResponse.ok) {
        throw new Error(`Failed to load browser DjVu fixture: ${fixtureResponse.status}`);
    }
    return browserDocumentStore.createStoredDocument(
        'browser-djvu-image-export.djvu',
        new Uint8Array(await fixtureResponse.arrayBuffer()),
        {
            mimeType: 'image/vnd.djvu',
            kind: 'source',
            retention: 'transient',
            saveKind: 'generic',
        },
    );
}

async function stageIndirectDjvu() {
    async function file(name: string) {
        const response = await fetch(`/fixtures/indirect/${name}`);
        return new File([await response.blob()], name);
    }
    const result = await openPickedIndirectDjvu(
        { file: await file('index.djvu') },
        [await file('high-dpi.djvu'), await file('low-dpi.djvu')],
        openDocumentPaths,
    );
    if (result?.kind !== 'djvu') {
        throw new Error('Indirect DjVu did not open');
    }
    return result.originalPath;
}

async function installDirectDjvuJpegAcceptance(indirect: boolean) {
    const source = indirect ? await stageIndirectDjvu() : await stageDjvuFixture('/fixtures/mixed-dpi.djvu');
    const output = await browserDocumentStore.createStoredDocument('direct-jpeg.pdf', new Uint8Array(), {
        mimeType: 'application/pdf',
        kind: 'working',
        retention: 'transient',
        saveKind: 'pdf',
    });
    document.body.innerHTML = '<button>Export direct PDF</button>';
    document.querySelector('button')!.addEventListener('click', (event) => {
        if (!event.isTrusted) {
            throw new Error('Direct export requires trusted input');
        }
        void (async () => {
            try {
                const result = await runBrowserDjvuConversion(
                    source,
                    output,
                    { pdfStrategy: 'direct', preserveBookmarks: false, subsample: 2 },
                    [2, 1],
                    { reportSourceText: true },
                );
                if (!result.success || !result.pdfPath) {
                    throw new Error(result.error ?? 'Direct DjVu export did not produce a PDF');
                }
                const bytes = await browserDocumentStore.read(result.pdfPath);
                Reflect.set(globalThis, '__evbDirectDjvuJpegResult', { pdf: encodeBase64(bytes), notice: result.notice });
            } catch (error) {
                Reflect.set(globalThis, '__evbDirectDjvuJpegResult', { error: String(error) });
            } finally {
                completeBrowserDjvuOpeningLease(source);
                await browserDocumentStore.remove(output);
                await browserDocumentStore.remove(source);
            }
        })();
    });
}

Reflect.set(globalThis, '__evbInstallDirectDjvuJpegAcceptance', installDirectDjvuJpegAcceptance);

async function stagePdfFixture(pageCount = 1) {
    const document = await PDFDocument.create();
    for (let page = 0; page < pageCount; page += 1) {
        const added = document.addPage([72, 144]);
        added.drawRectangle({
            x: 0,
            y: 0,
            width: 72,
            height: 144,
            color: rgb((page + 1) / 10, 0.2, 0.3),
        });
    }
    return browserDocumentStore.createStoredDocument('browser-pdf-image-export.pdf', await document.save(), {
        mimeType: 'application/pdf',
        kind: 'source',
        retention: 'transient',
        saveKind: 'generic',
    });
}

// Test-owned OPFS entries exercise the actual renderer, encoders and file sinks.
async function readDirectoryImages(directory: FileSystemDirectoryHandle) {
    const files: Array<{
        name: string;
        bytesBase64: string;
        decodable: boolean;
    }> = [];
    const entries = Reflect.get(directory, 'entries') as () => AsyncIterable<[string, FileSystemHandle]>;
    for await (const [name, entry] of entries.call(directory)) {
        if (entry.kind !== 'file') {
            continue;
        }
        const file = await (entry as FileSystemFileHandle).getFile();
        const bytes = new Uint8Array(await file.arrayBuffer());
        const decodable =
            bytes[0] === 0xff || bytes[0] === 0x89
                ? await createImageBitmap(file).then(
                      (bitmap) => {
                          bitmap.close();
                          return true;
                      },
                      () => false,
                  )
                : false;
        files.push({
            name,
            bytesBase64: encodeBase64(bytes),
            decodable,
        });
    }
    return files.sort((a, b) => a.name.localeCompare(b.name));
}

async function installFolderFailureAcceptance(mode: string) {
    const source = await stagePdfFixture(2);
    const root = await navigator.storage.getDirectory();
    const directory = await root.getDirectoryHandle(`failed-${crypto.randomUUID()}`, { create: true });
    Reflect.set(window, 'showDirectoryPicker', async () => directory);
    const failedImages = Promise.withResolvers<Awaited<ReturnType<typeof readDirectoryImages>>>();
    Reflect.set(globalThis, '__evbReadFailedFolderImages', () => failedImages.promise);
    const toBlob = HTMLCanvasElement.prototype.toBlob;
    const createWritable = FileSystemFileHandle.prototype.createWritable;
    const getFile = FileSystemFileHandle.prototype.getFile;
    let encodes = 0;
    HTMLCanvasElement.prototype.toBlob = function (...args) {
        encodes += 1;
        if (mode === 'encode' && encodes === 2) {
            void readDirectoryImages(directory).then((files) => {
                failedImages.resolve(files);
                args[0](null);
            }, failedImages.reject);
            return;
        }
        return toBlob.apply(this, args);
    };
    let failedHandleName: string | null = null;
    FileSystemFileHandle.prototype.createWritable = async function (options) {
        if (this.name !== 'document-pages-002.jpg') {
            return createWritable.call(this, options);
        }
        failedHandleName = this.name;
        // Replace the claimed empty entry before refusing the writer. Removing
        // it inside abort() can race Chromium releasing the writer's lock.
        if (mode === 'replaced') {
            await directory.removeEntry(this.name);
            const replacement = await directory.getFileHandle(this.name, { create: true });
            const out = await createWritable.call(replacement);
            await out.write('external revision');
            await out.close();
        }
        if (mode === 'open' || mode === 'replaced') {
            throw new Error('second page writer refused');
        }
        const writer = await createWritable.call(this, options);
        if (mode === 'close-unknown') {
            const close = writer.close.bind(writer);
            writer.close = async () => {
                await close();
                throw new Error('close receipt lost');
            };
            writer.abort = async () => {
                throw new Error('abort outcome unknown');
            };
        } else {
            writer.write = async () => {
                throw new Error('second page write failed');
            };
            const abort = writer.abort.bind(writer);
            writer.abort = async () => {
                if (mode === 'abort-unknown') {
                    await abort();
                    throw new Error('abort receipt lost');
                }
                await abort();
                if (mode === 'nonempty') {
                    const out = await createWritable.call(this);
                    await out.write('external revision');
                    await out.close();
                }
            };
        }
        return writer;
    };
    if (mode === 'changed-empty') {
        let reads = 0;
        FileSystemFileHandle.prototype.getFile = async function () {
            const file = await getFile.call(this);
            if (this.name === 'document-pages-002.jpg' && ++reads > 1) {
                return new File([], file.name, { lastModified: file.lastModified + 1 });
            }
            return file;
        };
    }
    document.body.insertAdjacentHTML(
        'beforeend',
        '<button id="folder-failure-export">Export pages</button><output id="folder-failure-result"></output>',
    );
    document.querySelector('#folder-failure-export')!.addEventListener(
        'click',
        async (event) => {
            if (!event.isTrusted) {
                throw new Error('Folder export requires trusted input');
            }
            let error = '';
            try {
                await createBrowserImageExportCapability().exportPdfToImages(
                    source,
                    [requirePageNumber(1), requirePageNumber(2)],
                    requireRequestId('failed-folder'),
                    'pdf',
                );
            } catch (failure) {
                error = failure instanceof Error ? failure.message : String(failure);
            } finally {
                HTMLCanvasElement.prototype.toBlob = toBlob;
                FileSystemFileHandle.prototype.createWritable = createWritable;
                FileSystemFileHandle.prototype.getFile = getFile;
            }
            if (mode === 'encode') {
                await failedImages.promise;
            }
            const failed = await readDirectoryImages(directory);
            const recent = await browserDocumentStore.getRecentFiles();
            const retainedOutputs = await Promise.all(
                recent
                    .filter((item) => /document-pages/u.test(item.fileName))
                    .map((item) => browserDocumentStore.exists(item.originalPath)),
            );
            const retry =
                mode === 'encode'
                    ? await createBrowserImageExportCapability().exportPdfToImages(
                          source,
                          [requirePageNumber(1), requirePageNumber(2)],
                          requireRequestId('retry-folder'),
                          'pdf',
                      )
                    : null;
            const result = {
                error,
                failed,
                retried: retry ? await readDirectoryImages(directory) : [],
                retainedOutputs,
                failedHandle: failedHandleName,
            };
            document.querySelector('#folder-failure-result')!.textContent = JSON.stringify(result);
            await browserDocumentStore.remove(source);
        },
        { once: true },
    );
}
Reflect.set(globalThis, '__evbInstallFolderFailureAcceptance', installFolderFailureAcceptance);

// Hold the first vacancy response until its rival has observed the vacancy or
// queued on the directory lock. The assertions read real OPFS files; these
// gates only arrange the reported overlap without wall-clock delays.
async function installConcurrentFolderAcceptance() {
    const source = await stagePdfFixture(2);
    const working = await browserDocumentStore.cloneAsWorkingCopy(source);
    const { createBrowserDocumentsFileCapability } = await import('@app/platform/browser-api/createBrowserDocumentsFileCapability');
    const root = await navigator.storage.getDirectory();
    const saveHandle = await root.getFileHandle(`concurrent-save-${crypto.randomUUID()}.pdf`, { create: true });
    Reflect.set(window, 'showSaveFilePicker', async () => saveHandle);
    const directory = await root.getDirectoryHandle(`concurrent-${crypto.randomUUID()}`, { create: true });
    Reflect.set(window, 'showDirectoryPicker', async () => directory);
    const vacancyReached = Promise.withResolvers<undefined>();
    const vacanciesReleased = Promise.withResolvers<undefined>();
    const writerOpened = Promise.withResolvers<undefined>();
    const writerReleased = Promise.withResolvers<undefined>();
    const getFileHandle = FileSystemDirectoryHandle.prototype.getFileHandle;
    const createWritable = FileSystemFileHandle.prototype.createWritable;
    const request = navigator.locks.request;
    let vacancyReads = 0;
    let firstPageWriters = 0;
    let directoryRequests = 0;
    FileSystemDirectoryHandle.prototype.getFileHandle = async function (name, options) {
        try {
            return await getFileHandle.call(this, name, options);
        } catch (error) {
            if (
                this.name === directory.name &&
                name === 'document-pages-001.jpg' &&
                !options?.create &&
                error instanceof DOMException &&
                error.name === 'NotFoundError'
            ) {
                vacancyReads += 1;
                vacancyReached.resolve(undefined);
                if (vacancyReads === 2) {
                    vacanciesReleased.resolve(undefined);
                }
                await vacanciesReleased.promise;
            }
            throw error;
        }
    };
    Reflect.set(navigator.locks, 'request', function (...args: unknown[]) {
        if (args[0] === 'evb-viewer:browser-directory-export' && ++directoryRequests === 2) {
            vacanciesReleased.resolve(undefined);
            writerReleased.resolve(undefined);
        }
        return Reflect.apply(request, navigator.locks, args);
    });
    FileSystemFileHandle.prototype.createWritable = async function (options) {
        if (!/^document-pages-001(?:-\d+)?\.jpg$/u.test(this.name)) {
            return createWritable.call(this, options);
        }
        firstPageWriters += 1;
        if (firstPageWriters === 2) {
            await writerOpened.promise;
            return createWritable.call(this, options);
        }
        const writer = await createWritable.call(this, options);
        const write = writer.write.bind(writer);
        writer.write = async (chunk) => {
            writerOpened.resolve(undefined);
            await writerReleased.promise;
            await write(chunk);
        };
        return writer;
    };
    document.body.insertAdjacentHTML(
        'beforeend',
        '<button id="concurrent-folder-export">Export twice</button><output id="concurrent-folder-result"></output>',
    );
    document.querySelector('#concurrent-folder-export')!.addEventListener(
        'click',
        async (event) => {
            if (!event.isTrusted) {
                throw new Error('Concurrent exports require trusted input');
            }
            const capability = createBrowserImageExportCapability();
            const pages = [requirePageNumber(1), requirePageNumber(2)];
            try {
                const first = capability.exportPdfToImages(source, pages, requireRequestId('concurrent-first'), 'pdf');
                await vacancyReached.promise;
                const revision = await browserDocumentStore.getDocumentRevision(working);
                await createBrowserDocumentsFileCapability({ clearSearchCaches: () => {} }).savePdfAs(working, undefined, {
                    expectedDocumentRevisionToken: revision.token,
                });
                const savedPages = (await PDFDocument.load(await (await saveHandle.getFile()).arrayBuffer())).getPageCount();
                const second = capability
                    .exportPdfToImages(source, pages, requireRequestId('concurrent-rival'), 'pdf')
                    .finally(() => writerReleased.resolve(undefined));
                const results = await Promise.all([first, second]);
                document.querySelector('#concurrent-folder-result')!.textContent = JSON.stringify({
                    results,
                    savedPages,
                    files: await readDirectoryImages(directory),
                });
            } finally {
                FileSystemDirectoryHandle.prototype.getFileHandle = getFileHandle;
                FileSystemFileHandle.prototype.createWritable = createWritable;
                Reflect.set(navigator.locks, 'request', request);
                await browserDocumentStore.remove(working);
                await browserDocumentStore.remove(source);
                await root.removeEntry(saveHandle.name);
            }
        },
        { once: true },
    );
}
Reflect.set(globalThis, '__evbInstallConcurrentFolderAcceptance', installConcurrentFolderAcceptance);
