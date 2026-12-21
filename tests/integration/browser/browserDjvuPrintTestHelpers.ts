import { execFile } from 'node:child_process';
import { readFile, unlink, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { promisify } from 'node:util';
import { decodePng as decode } from '@scripts/lib/raster-io-codec.mjs';
import type { Page } from 'playwright';
import { expect } from 'vitest';
import { resolveExternalPdfOracle } from '@tests/helpers/externalPdfOracle';

const run = promisify(execFile);
const sourceDpi = 300;
export const printPages = [
    { width: 2_200, height: 2_800, rgb: [218, 35, 40], points: [528, 672] },
    { width: 400, height: 400, rgb: [230, 185, 20], points: [96, 96] },
    { width: 2_800, height: 2_200, rgb: [32, 205, 51], points: [672, 528] },
    { width: 400, height: 400, rgb: [225, 35, 177], points: [96, 96] },
    { width: 2_400, height: 2_800, rgb: [36, 56, 219], points: [576, 672] },
] as const;

export async function createLargePrintDjvu(dir: string) {
    const djvuPages = await Promise.all(
        printPages.map(async ({ width, height, rgb }, index) => {
            const input = join(dir, `page-${index + 1}.ppm`);
            const output = join(dir, `sheet-${index + 1}.djvu`);
            const header = Buffer.from(`P6\n${width} ${height}\n255\n`);
            const ppm = Buffer.allocUnsafe(header.length + width * height * 3);
            header.copy(ppm);
            let random = index + 1;
            let offset = header.length;
            const swatchLeft = Math.floor((width * 3) / 8);
            const swatchRight = Math.ceil((width * 5) / 8);
            const swatchTop = Math.floor((height * 3) / 8);
            const swatchBottom = Math.ceil((height * 5) / 8);
            const r = rgb[0];
            const g = rgb[1];
            const b = rgb[2];
            // Seeded texture provides real encoded PDF image data (>16 MiB OPFS
            // threshold for pages 1,3,5). The center swatch identifies the page
            // independently of the texture and both PDF renderers.
            for (let y = 0; y < height; y += 1) {
                const inSwatchRow = y > swatchTop && y < swatchBottom;
                for (let x = 0; x < width; x += 1) {
                    random ^= random << 13;
                    random ^= random >>> 17;
                    random ^= random << 5;
                    if (inSwatchRow && x > swatchLeft && x < swatchRight) {
                        ppm[offset++] = r;
                        ppm[offset++] = g;
                        ppm[offset++] = b;
                    } else {
                        const gray = random & 255;
                        ppm[offset++] = gray;
                        ppm[offset++] = gray;
                        ppm[offset++] = gray;
                    }
                }
            }
            await writeFile(input, ppm);
            try {
                await run('c44', ['-dpi', String(sourceDpi), '-slice', '140', '-crcbfull', input, output]);
            } finally {
                await unlink(input).catch(() => {});
            }
            return output;
        }),
    );
    const djvu = join(dir, 'opfs-print.djvu');
    await run('djvm', ['-create', djvu, ...djvuPages]);
    return djvu;
}

export function expectSwatch(actual: readonly number[], expected: readonly number[]) {
    for (const [index, channel] of expected.entries()) {
        expect(Math.abs(actual[index]! - channel)).toBeLessThan(24);
    }
}

export async function verifyTransientDjvuPrintPdf(pdf: string, dir: string) {
    await run('qpdf', ['--check', pdf]);
    const selected = [printPages[0], printPages[2], printPages[4]];
    const { stdout } = await run(resolveExternalPdfOracle('pdfinfo'), ['-f', '1', '-l', '3', '-box', pdf]);
    expect(stdout).toMatch(/^Pages:\s+3$/mu);
    const boxes = [...stdout.matchAll(/^Page\s+\d+\s+MediaBox:\s+([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)/gmu)];
    expect(boxes.map(([, ...box]) => box.map(Number))).toEqual(selected.map(({ points }) => [0, 0, ...points]));
    const prefix = join(dir, 'poppler');
    await run(resolveExternalPdfOracle('pdftoppm'), ['-r', '16', '-png', pdf, prefix]);
    for (const [index, { rgb }] of selected.entries()) {
        const image = decode(await readFile(`${prefix}-${index + 1}.png`));
        const center = (Math.floor(image.height / 2) * image.width + Math.floor(image.width / 2)) * image.channels;
        expectSwatch(Array.from(image.data.slice(center, center + 3)), rgb);
    }
}

interface IStoreSnapshot {
    path: string;
    size: number;
    writeClosed: boolean;
}
interface IPrintedSheet {
    points: number[];
    rgb: number[];
    pixels: number;
}
interface IPrintTrace {
    held: boolean;
    pending: number;
    snapshot: IStoreSnapshot | null;
    reads: number[];
    fullReads: number;
    printCalls: IPrintedSheet[][];
    workerStarted: number;
    workerTerminated: number;
    urlBytes: number;
    createdUrls: string[];
}
export interface IDjvuPrintProbe {
    arm(): void;
    resume(): void;
    trace: IPrintTrace;
    directories(): Promise<string[]>;
    checkSnapshot(): Promise<boolean>;
    downloadSnapshot(): void;
}

export async function installDjvuPrintProbe(page: Page) {
    // The worker reads the structured-cloned File synchronously. Stop it at
    // the first physical read after a sheet has been encoded. A canceled job
    // must terminate that worker even when it cannot process more messages.
    await page.context().route(/\/engine\.worker[.-]/u, async (route) => {
        const response = await route.fetch();
        const instrument = `
            (() => {
                let gate;
                self.addEventListener('message', event => {
                    if (event.data && typeof event.data === 'object' && '__printGate' in event.data) {
                        gate = event.data.__printGate;
                        delete event.data.__printGate;
                    }
                }, true);
                const read = FileReaderSync.prototype.readAsArrayBuffer;
                FileReaderSync.prototype.readAsArrayBuffer = function (blob) {
                    if (gate) {
                        const held = Atomics.compareExchange(gate, 0, 1, 2) === 1;
                        self.postMessage({ __printRange: blob.size, held });
                        if (held) Atomics.wait(gate, 0, 2);
                    }
                    return read.call(this, blob);
                };
            })();
        `;
        await route.fulfill({ response, body: instrument + (await response.text()) });
    });
    await page.addInitScript(() => {
        const key = '__djvuPrintProbe';
        if (window !== window.top) {
            const probe = Reflect.get(window.top!, key) as IDjvuPrintProbe | undefined;
            if (!probe) {
                return;
            }
            const create = URL.createObjectURL.bind(URL);
            URL.createObjectURL = (object) => {
                const url = create(object);
                if ('size' in object) {
                    probe.trace.urlBytes += object.size;
                    probe.trace.createdUrls.push(url);
                }
                return url;
            };
            window.print = () => {
                // Same print boundary and small canvas sampling as the PDF print UI spec.
                const css = Array.from(document.querySelectorAll('style'), (style) => style.textContent).join('\n');
                const points = [...css.matchAll(/size:\s*([\d.]+)pt ([\d.]+)pt/gu)].map(([, width, height]) => [
                    Number(width),
                    Number(height),
                ]);
                const sheets = Array.from(document.querySelectorAll<HTMLImageElement>('.browser-print-page img'), (image, index) => {
                    const sample = document.createElement('canvas');
                    sample.width = 1;
                    sample.height = 1;
                    const context = sample.getContext('2d')!;
                    context.drawImage(image, Math.floor(image.naturalWidth / 2), Math.floor(image.naturalHeight / 2), 1, 1, 0, 0, 1, 1);
                    return {
                        points: points[index]!,
                        rgb: Array.from(context.getImageData(0, 0, 1, 1).data.slice(0, 3)),
                        pixels: image.naturalWidth * image.naturalHeight,
                    };
                });
                probe.trace.printCalls.push(sheets);
            };
            return;
        }

        Reflect.set(window, '__allowRendererFileOpenForAutomation', () => true);
        window.sessionStorage.setItem('evb-viewer:browser:open-picker-mode', 'input');
        const trace: IPrintTrace = {
            held: false,
            pending: 0,
            snapshot: null,
            reads: [],
            fullReads: 0,
            printCalls: [],
            workerStarted: 0,
            workerTerminated: 0,
            urlBytes: 0,
            createdUrls: [],
        };
        let hold = false;
        let gate: Int32Array;
        let workers = new WeakSet<Worker>();
        let armed = false;
        let snapshot: File | undefined;
        const nativeGetDirectory = FileSystemDirectoryHandle.prototype.getDirectoryHandle;
        const nativeGetHandle = FileSystemDirectoryHandle.prototype.getFileHandle;
        const nativeGetFile = FileSystemFileHandle.prototype.getFile;
        const nativeSlice = Blob.prototype.slice;
        const nativeArrayBuffer = Blob.prototype.arrayBuffer;
        const nativeBytes = Blob.prototype.bytes;
        const nativeText = Blob.prototype.text;
        const nativeStream = Blob.prototype.stream;
        const directories = new WeakMap<FileSystemDirectoryHandle, string>();
        const paths = new WeakMap<FileSystemFileHandle, string>();
        const backing = new WeakMap<Blob, number>();
        const writtenAndClosed = new Set<string>();

        FileSystemDirectoryHandle.prototype.getDirectoryHandle = async function (name, options) {
            const dir = await nativeGetDirectory.call(this, name, options);
            directories.set(dir, [directories.get(this), name].filter(Boolean).join('/'));
            return dir;
        };
        FileSystemDirectoryHandle.prototype.getFileHandle = async function (name, options) {
            const handle = await nativeGetHandle.call(this, name, options);
            paths.set(handle, [directories.get(this), name].filter(Boolean).join('/'));
            return handle;
        };
        FileSystemFileHandle.prototype.getFile = async function () {
            const file = await nativeGetFile.call(this);
            const path = paths.get(this);
            if (armed && path?.startsWith('documents/') && path.endsWith('.pdf') && file.size > 0) {
                if (!trace.snapshot) {
                    trace.snapshot = { path, size: file.size, writeClosed: writtenAndClosed.has(path) };
                    snapshot = file;
                }
                if (trace.snapshot.path === path) {
                    backing.set(file, file.size);
                }
            }
            return file;
        };
        Blob.prototype.slice = function (start, end, type) {
            const result = nativeSlice.call(this, start, end, type);
            const source = backing.get(this);
            if (source) {
                backing.set(result, source);
            }
            return result;
        };
        function recordFullRead(blob: Blob) {
            const source = backing.get(blob);
            if (source === blob.size) {
                trace.fullReads += 1;
            }
        }
        Blob.prototype.bytes = function () {
            recordFullRead(this);
            return nativeBytes.call(this);
        };
        Blob.prototype.text = function () {
            recordFullRead(this);
            return nativeText.call(this);
        };
        Blob.prototype.stream = function () {
            recordFullRead(this);
            return nativeStream.call(this);
        };
        Blob.prototype.arrayBuffer = function () {
            recordFullRead(this);
            return nativeArrayBuffer.call(this);
        };

        const NativeWorker = window.Worker;
        window.Worker = class extends NativeWorker {
            public constructor(url: string | URL, options?: WorkerOptions) {
                super(url, options);
                if (String(url).includes('engine.worker') || options?.name === 'Document engine') {
                    let inFlight = false;
                    const post = this.postMessage.bind(this) as (message: unknown, transfer?: Transferable[]) => void;
                    this.postMessage = ((message: { inputs?: unknown[] } | null | undefined, transfer?: Transferable[]) => {
                        const inputs = Array.isArray(message?.inputs) ? message.inputs : [];
                        if (!inputs.some((file) => file instanceof Blob && backing.has(file))) {
                            post(message, transfer);
                            return;
                        }
                        if (!workers.has(this)) {
                            workers.add(this);
                            trace.workerStarted += 1;
                        }
                        inFlight = true;
                        trace.pending += 1;
                        if (hold && trace.createdUrls.length > 0) {
                            hold = false;
                            Atomics.store(gate, 0, 1);
                        }
                        post({ ...message, __printGate: gate }, transfer);
                    }) as Worker['postMessage'];
                    this.addEventListener('message', (event) => {
                        if (event.data && typeof event.data.__printRange === 'number') {
                            event.stopImmediatePropagation();
                            const size = event.data.__printRange;
                            trace.reads.push(size);
                            if (size === trace.snapshot?.size) {
                                trace.fullReads += 1;
                            }
                            if (event.data.held) {
                                trace.held = true;
                            }
                        } else if (inFlight && event.data && (event.data.type === 'result' || event.data.type === 'error')) {
                            inFlight = false;
                            trace.pending -= 1;
                        }
                    });
                    const terminate = this.terminate.bind(this);
                    this.terminate = () => {
                        terminate();
                        if (inFlight && workers.has(this)) {
                            inFlight = false;
                            trace.workerTerminated += 1;
                            trace.pending -= 1;
                        }
                    };
                }
                if (!String(url).includes('opfsStore.worker')) {
                    return;
                }
                const requests = new Map<number, { op: string; arg: string | number | undefined; copyInTarget: string | undefined }>();
                const files = new Map<number, string>();
                const writes = new Set<number>();
                const post = this.postMessage.bind(this) as (message: unknown, transfer?: Transferable[]) => void;
                this.postMessage = ((message: { id?: number; op?: string; args?: unknown[] }, transfer?: Transferable[]) => {
                    if (message.id !== undefined && message.op && Array.isArray(message.args)) {
                        const [first, second] = message.args;
                        const copyInTarget =
                            message.op === 'copyIn' &&
                            typeof second === 'string' &&
                            (typeof first === 'string' || (first instanceof Blob && first.size > 0))
                                ? second
                                : undefined;
                        requests.set(message.id, {
                            op: message.op,
                            arg: typeof first === 'string' || typeof first === 'number' ? first : undefined,
                            copyInTarget,
                        });
                        if (armed && message.op === 'read' && first === trace.snapshot?.path) {
                            trace.fullReads += 1;
                        }
                    }
                    post(message, transfer);
                }) as Worker['postMessage'];
                this.addEventListener(
                    'message',
                    ({ data }: MessageEvent<{ id: number; ok?: boolean; result?: unknown; error?: unknown }>) => {
                        const request = requests.get(data.id);
                        requests.delete(data.id);
                        if (!request || data.error) {
                            return;
                        }
                        if (request.copyInTarget) {
                            // `opfsStore.worker` `copyIn` streams into a new file, flushes, and closes its sync handle before replying.
                            writtenAndClosed.add(request.copyInTarget);
                        }
                        const { arg } = request;
                        if (request.op === 'open' && typeof arg === 'string' && typeof data.result === 'number') {
                            files.set(data.result, arg);
                        }
                        if (typeof arg === 'number') {
                            if (request.op === 'writeAt') {
                                writes.add(arg);
                            } else if (request.op === 'close') {
                                const path = files.get(arg);
                                if (path && writes.delete(arg)) {
                                    writtenAndClosed.add(path);
                                }
                                files.delete(arg);
                            }
                        }
                    },
                );
            }
        };
        async function documentDirectories() {
            return nativeGetDirectory.call(await navigator.storage.getDirectory(), 'documents');
        }
        const probe: IDjvuPrintProbe = {
            arm() {
                Object.assign(trace, {
                    snapshot: null,
                    reads: [],
                    printCalls: [],
                    held: false,
                    pending: 0,
                    fullReads: 0,
                    workerStarted: 0,
                    workerTerminated: 0,
                    urlBytes: 0,
                    createdUrls: [],
                });
                workers = new WeakSet<Worker>();
                gate = new Int32Array(new SharedArrayBuffer(4));
                hold = true;
                armed = true;
                snapshot = undefined;
            },
            resume() {
                Atomics.store(gate, 0, 0);
                Atomics.notify(gate, 0);
            },
            trace,
            async directories() {
                const dir = await documentDirectories();
                const names: string[] = [];
                for await (const name of dir.keys()) {
                    names.push(name);
                }
                return names.sort();
            },
            async checkSnapshot() {
                if (!snapshot || !trace.snapshot) {
                    return false;
                }
                const [, id, revision] = trace.snapshot.path.split('/');
                try {
                    const dir = await nativeGetDirectory.call(await documentDirectories(), id!);
                    const manifest = JSON.parse(
                        await (await nativeGetFile.call(await nativeGetHandle.call(dir, 'manifest.json'))).text(),
                    ) as {
                        current: { file: string; length: number };
                    };
                    if (manifest.current.file !== revision || manifest.current.length !== snapshot.size) {
                        return false;
                    }
                    const physical = await nativeGetFile.call(await nativeGetHandle.call(dir, revision!));
                    return physical.size === snapshot.size;
                } catch (error) {
                    if (error instanceof DOMException && error.name === 'NotFoundError') {
                        return false;
                    }
                    throw error;
                }
            },
            downloadSnapshot() {
                const url = URL.createObjectURL(snapshot!);
                const anchor = document.createElement('a');
                anchor.href = url;
                anchor.download = 'transient-print.pdf';
                anchor.click();
                setTimeout(() => URL.revokeObjectURL(url), 0);
            },
        };
        Reflect.set(window, key, probe);
    });
}
