// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createFileSystemFileHandle } from '@tests/unit/app/platform/browserPlatformTestDoubles';

function setUserActivation(isActive: boolean) {
    Object.defineProperty(navigator, 'userActivation', {
        configurable: true,
        value: {
            isActive,
            hasBeenActive: isActive,
        },
    });
}

describe('browser file picker adapter', () => {
    afterEach(() => {
        Reflect.deleteProperty(navigator, 'userActivation');
        Reflect.deleteProperty(window, 'showSaveFilePicker');
        document.body.replaceChildren();
    });

    it('ends a pick without user activation as cancelled and leaves no file input behind', async () => {
        setUserActivation(false);
        const { pickFiles } = await import('@app/platform/browser-api/browserFilePickerAdapter');

        await expect(
            pickFiles({
                accept: '.pdf',
                preferFileSystemAccess: false,
            }),
        ).resolves.toEqual([]);
        expect(document.querySelectorAll('input[type="file"]')).toHaveLength(0);
    });

    it('returns the file chosen through an activated pick and removes its input', async () => {
        setUserActivation(true);
        const { pickFiles } = await import('@app/platform/browser-api/browserFilePickerAdapter');
        const chosen = new File(['%PDF-1.7'], 'chosen.pdf', { type: 'application/pdf' });

        const pick = pickFiles({
            accept: '.pdf',
            preferFileSystemAccess: false,
        });
        const input = document.querySelector<HTMLInputElement>('input[type="file"]');
        if (!input) {
            throw new Error('The activated pick did not attach a file input');
        }
        Object.defineProperty(input, 'files', { value: [chosen] });
        input.dispatchEvent(new Event('change'));

        await expect(pick).resolves.toEqual([
            {
                file: chosen,
                handle: null,
            },
        ]);
        expect(document.querySelectorAll('input[type="file"]')).toHaveLength(0);
    });

    it('dispatches a bytes download only while its request is still live', async () => {
        const clicks: string[] = [];
        const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (this: HTMLAnchorElement) {
            clicks.push(this.download);
        });
        const { downloadBrowserBytes } = await import('@app/platform/browser-api/browserFilePickerAdapter');
        const canceled = new AbortController();
        canceled.abort(new DOMException('Optimize canceled', 'AbortError'));

        expect(() => downloadBrowserBytes(Uint8Array.of(1), 'canceled.pdf', 'application/pdf', canceled.signal)).toThrow(
            'Optimize canceled',
        );
        downloadBrowserBytes(Uint8Array.of(1), 'kept.pdf', 'application/pdf', new AbortController().signal);

        expect(clicks).toEqual(['kept.pdf']);
        expect(document.querySelectorAll('a')).toHaveLength(0);
        click.mockRestore();
    });

    it.each(['pick', 'bytes'] as const)('refuses incompatible typed handles with the configured translation through %s', async (path) => {
        const { pickSaveTarget, saveBytesToPickerOrDownload, configureBrowserFilePickerMessages } =
            await import('@app/platform/browser-api/browserFilePickerAdapter');
        configureBrowserFilePickerMessages({ saveExtensionMismatch: (extensions) => `Nicht gespeichert: ${extensions}` });
        try {
            for (const [mimeType, extensions] of [
                ['application/pdf', ['.pdf']],
                ['application/vnd.openxmlformats-officedocument.wordprocessingml.document', ['.docx']],
                ['image/tiff', ['.tif', '.tiff']],
            ] as const) {
                for (const name of ['report.txt', `report${extensions[0]}.txt`, `report${extensions[0]} `]) {
                    const handle = createFileSystemFileHandle({ name });
                    Reflect.set(handle, 'getFile', async () => new File(['sentinel bytes'], name));
                    const writer = vi.spyOn(handle, 'createWritable');
                    let excludesAll = false;
                    Reflect.set(window, 'showSaveFilePicker', async (options: { excludeAcceptAllOption?: boolean }) => {
                        excludesAll = options.excludeAcceptAllOption === true;
                        return handle;
                    });
                    const options = {
                        suggestedName: `report${extensions[0]}`,
                        pickerTypes: [{ accept: { [mimeType]: [...extensions] } }],
                    };
                    const saving =
                        path === 'pick'
                            ? pickSaveTarget(options)
                            : saveBytesToPickerOrDownload(Uint8Array.of(1), {
                                  ...options,
                                  mimeType,
                              });
                    await expect(saving).rejects.toThrow(`Nicht gespeichert: ${extensions.join(', ')}`);
                    expect(excludesAll).toBe(true);
                    expect(await (await handle.getFile()).text()).toBe('sentinel bytes');
                    expect(writer).not.toHaveBeenCalled();
                }
            }
        } finally {
            configureBrowserFilePickerMessages({
                saveExtensionMismatch: (extensions) => `File was not saved. Choose a file name ending in ${extensions}.`,
            });
        }
    });

    it.each(['report.pdf', 'REPORT.DOCX', 'report.tiff'])('keeps the physical typed handle name exactly: %s', async (name) => {
        const { pickSaveTarget } = await import('@app/platform/browser-api/browserFilePickerAdapter');
        const extension = name.toLowerCase().endsWith('.pdf') ? '.pdf' : name.toLowerCase().endsWith('.docx') ? '.docx' : '.tif';
        const extensions = extension === '.tif' ? ['.tif', '.tiff'] : [extension];
        const handle = createFileSystemFileHandle({ name });
        Reflect.set(window, 'showSaveFilePicker', async () => handle);
        await expect(
            pickSaveTarget({
                suggestedName: 'report',
                pickerTypes: [{ accept: { 'application/octet-stream': extensions } }],
            }),
        ).resolves.toMatchObject({
            canceled: false,
            fileName: name,
            handle,
        });
    });
});

function createSinkProbeHandle(name: string, operations: Pick<FileSystemWritableFileStream, 'write' | 'close' | 'abort'>) {
    const handle = createFileSystemFileHandle({ name });
    const writable = Object.assign(new WritableStream(), {
        seek: async (_position: number) => {},
        truncate: async (_size: number) => {},
        ...operations,
    }) satisfies FileSystemWritableFileStream;
    vi.spyOn(handle, 'createWritable').mockResolvedValue(writable);
    return handle;
}

describe('CAP-EXPORT sink outcome probes', () => {
    it('preserves a non-abort close error without publishing and lets abort confirm discard', async () => {
        const { openBrowserOutputSink } = await import('@app/platform/browser-api/browserFilePickerAdapter');
        const failure = new DOMException('disk full', 'QuotaExceededError');
        let published = false;
        const sink = await openBrowserOutputSink(
            {
                fileName: 'output.tiff',
                handle: createSinkProbeHandle('output.tiff', {
                    write: async () => {},
                    close: async () => {
                        throw failure;
                    },
                    abort: async () => {
                        published = false;
                    },
                }),
            },
            { mimeType: 'image/tiff' },
        );
        await sink.write(Uint8Array.of(1));
        await expect(sink.close()).rejects.toBe(failure);
        await expect(sink.abort()).resolves.toBe(true);
        expect(published).toBe(false);
    });

    it('reports publication when cancellation arrives after writable.close starts', async () => {
        const { openBrowserOutputSink } = await import('@app/platform/browser-api/browserFilePickerAdapter');
        const entered = Promise.withResolvers<undefined>();
        const release = Promise.withResolvers<undefined>();
        let published = false;
        const sink = await openBrowserOutputSink(
            {
                fileName: 'output.docx',
                handle: createSinkProbeHandle('output.docx', {
                    write: async () => {},
                    close: async () => {
                        entered.resolve(undefined);
                        await release.promise;
                        published = true;
                    },
                    abort: async () => {
                        throw new Error('already closing');
                    },
                }),
            },
            { mimeType: 'application/octet-stream' },
        );
        const close = sink.close();
        await entered.promise;
        const canceled = sink.abort();
        release.resolve(undefined);
        await expect(close).resolves.toBeUndefined();
        await expect(canceled).resolves.toBe(false);
        expect(published).toBe(true);
    });

    it('does not confirm cancellation when a failed close may still have published', async () => {
        const { openBrowserOutputSink } = await import('@app/platform/browser-api/browserFilePickerAdapter');
        const entered = Promise.withResolvers<undefined>();
        const release = Promise.withResolvers<undefined>();
        const sink = await openBrowserOutputSink(
            {
                fileName: 'late.docx',
                handle: createSinkProbeHandle('late.docx', {
                    write: async () => {},
                    close: async () => {
                        entered.resolve(undefined);
                        await release.promise;
                        throw new DOMException('close failed', 'InvalidStateError');
                    },
                    abort: async () => {
                        throw new DOMException('still closing', 'InvalidStateError');
                    },
                }),
            },
            { mimeType: 'application/octet-stream' },
        );
        await sink.write(Uint8Array.of(1));
        const closeResult = sink.close().catch((error: unknown) => error);
        await entered.promise;
        const canceled = sink.abort().catch((error: unknown) => error);
        release.resolve(undefined);
        expect(await closeResult).toMatchObject({
            name: 'BrowserFileWriteOutcomeError',
            externalWriteCommitted: null,
        });
        expect(await canceled).not.toBe(true);
    });
});
