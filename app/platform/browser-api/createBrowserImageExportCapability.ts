import { createDjvuWorkerFromPath } from '@app/platform/browser-api/createDjvuWorkerFromPath';
import { isIndirectDjvuHeader } from '@app/platform/browser-api/browserDjvuSource';
import { openBrowserPdfRevision } from '@app/platform/browser-api/browserPdfRevision';
import { runBrowserEngine } from '@app/platform/browser-api/runBrowserEngine';
import { clamp } from 'es-toolkit/math';
import { isAbortError } from '@contracts/isAbortError';
import {
    assertCaptureImageBudget,
    CAPTURE_MAX_BYTES,
    type IMAGE_EXPORT_PLATFORM_FEATURE,
    type IImageExportCapability,
    type IImageExportLocal,
    type IImageExportProgress,
    type TImageExportProgressFormat,
} from '@contracts/imageExportPlatformFeature';
import type { TFeatureBrowserBindings } from '@contracts/platformFeature';
import { browserDocumentStore, getBrowserDocumentFileName } from '@app/platform/browserDocumentStore';
import { runBrowserLock } from '@app/platform/browser/runBrowserLock';
import {
    BrowserFileWriteOutcomeError,
    downloadBrowserBytes,
    pickSaveTarget,
    writeBytesToHandle,
} from '@app/platform/browser-api/browserFilePickerAdapter';
import { buildImageExportPickerTypes, buildTiffSaveTypes } from '@app/platform/browser-api/browserFileAccepts';
import { isNativeLegacyDocumentRef, type TDocumentRef } from '@contracts/documentRef';
import { parseRequestId, type TRequestId } from '@contracts/shared';
import { PdfCombineCapabilityError } from '@contracts/pdfCombineErrors';

import {
    IMAGE_EXPORT_FORMATS,
    buildOutputFileNameWithSuffix,
    normalizeImageExportFileName,
    resolveImageExportFormat,
} from '@pdf-core/imageExportFileName';
type TBrowserImageExportProgressPayload = Omit<IImageExportProgress, 'format' | 'requestId'>;

const imageExportProgressListeners = new Set<(progress: IImageExportProgress) => void>();

function assertBrowserImageExportSource(path: TDocumentRef) {
    if (!isNativeLegacyDocumentRef(path)) {
        return;
    }

    throw new PdfCombineCapabilityError('native-unavailable', `Browser image export cannot process a native document path: ${path}`, {
        operation: 'image-export',
    });
}

function normalizeBrowserExportRequestId(requestId: unknown): TRequestId | null {
    return parseRequestId(requestId);
}

function emitBrowserImageExportProgress(
    requestId: TRequestId | undefined,
    format: TImageExportProgressFormat,
    progress: TBrowserImageExportProgressPayload,
) {
    const normalizedRequestId = normalizeBrowserExportRequestId(requestId);
    if (normalizedRequestId === null) {
        return;
    }

    const total = Math.max(1, Math.trunc(progress.total));
    const processed = clamp(Math.trunc(progress.processed), 0, total);
    const event = {
        requestId: normalizedRequestId,
        format,
        phase: progress.phase,
        processed,
        total,
        percent: clamp(progress.percent, 0, 100),
    } satisfies IImageExportProgress;

    imageExportProgressListeners.forEach((listener) => listener(event));
}

function releaseCanvas(canvas: HTMLCanvasElement) {
    canvas.width = 0;
    canvas.height = 0;
}

function padImageExportNumber(value: number) {
    return String(value).padStart(3, '0');
}

// Desktop's names: one page saves under the chosen name, suggested as below;
// several pages save beside each other under the template's stem.
function buildSinglePageImageExportName(pageNumber: number) {
    return `document-page-${padImageExportNumber(pageNumber)}.jpg`;
}

const MULTI_PAGE_IMAGE_EXPORT_TEMPLATE = 'document-pages.jpg';

async function canvasToBlob(canvas: HTMLCanvasElement, mimeType: string, quality?: number) {
    return new Promise<Blob>((resolve, reject) => {
        canvas.toBlob(
            (blob) => {
                if (!blob) {
                    reject(new Error('Failed to export rendered page'));
                    return;
                }

                resolve(blob);
            },
            mimeType,
            quality,
        );
    });
}

type TBrowserOutputDirectoryPicker = (options?: { mode?: 'read' | 'readwrite'; id?: string }) => Promise<FileSystemDirectoryHandle>;

/** The chosen output folder, null when the person cancels, undefined when this browser has no folder picker. */
async function pickImageExportDirectory() {
    const showDirectoryPicker =
        typeof window === 'undefined'
            ? undefined
            : (window as Window & { showDirectoryPicker?: TBrowserOutputDirectoryPicker }).showDirectoryPicker;
    if (typeof showDirectoryPicker !== 'function') {
        return undefined;
    }
    try {
        return await showDirectoryPicker.call(window, {
            mode: 'readwrite',
            id: 'evb-image-export',
        });
    } catch (error) {
        if (isAbortError(error)) {
            return null;
        }
        throw error;
    }
}

async function hasDirectoryEntry(directory: FileSystemDirectoryHandle, name: string) {
    try {
        await directory.getFileHandle(name);
        return true;
    } catch (error) {
        if (!(error instanceof DOMException)) {
            throw error;
        }
        if (error.name === 'NotFoundError') {
            return false;
        }
        // A folder of that name occupies the name; lost access ends the export.
        if (error.name === 'TypeMismatchError') {
            return true;
        }
        throw error;
    }
}

// As desktop does, an existing file keeps its name: the output takes "-1", "-2" and on.
async function claimDirectoryFileName(directory: FileSystemDirectoryHandle, name: string, claimed: Set<string>) {
    const extension = name.slice(name.lastIndexOf('.'));
    const stem = name.slice(0, -extension.length);
    let candidate = name;
    for (let conflict = 1; claimed.has(candidate) || (await hasDirectoryEntry(directory, candidate)); conflict += 1) {
        candidate = `${stem}-${conflict}${extension}`;
    }
    claimed.add(candidate);
    return candidate;
}

// A failed writer may leave the new directory entry it opened. Remove only
// the same, unchanged empty entry, after a known discard. Complete files stay.
async function removeFailedDirectoryExport(
    directory: FileSystemDirectoryHandle,
    handle: FileSystemFileHandle,
    initial: File,
    error: unknown,
) {
    if (initial.size !== 0 || error instanceof BrowserFileWriteOutcomeError) {
        return;
    }
    try {
        const current = await directory.getFileHandle(handle.name);
        if (!(await handle.isSameEntry(current))) {
            return;
        }
        const file = await current.getFile();
        if (file.size === 0 && file.lastModified === initial.lastModified) {
            await directory.removeEntry(handle.name);
        }
    } catch {
        // Lost access, a removed entry, or an uncertain identity is not ownership.
    }
}

type TImageExportDestination =
    | {
          kind: 'file';
          saveTarget: Awaited<ReturnType<typeof pickSaveTarget>>;
      }
    | {
          kind: 'directory';
          directory: FileSystemDirectoryHandle;
      }
    | { kind: 'download' };

// Keep directory claims, publication and cleanup under their own origin-wide
// owner. Document saves use a separate lock and remain available.
function withDirectoryPublication<T>(destination: TImageExportDestination, publish: () => Promise<T>) {
    return destination.kind === 'directory' ? runBrowserLock('evb-viewer:browser-directory-export', publish) : publish();
}

// One page goes to the file the person names, in the format its name selects.
// Several pages go, as on desktop, into one chosen folder under deterministic
// names, or into one ZIP download where the browser cannot choose a folder.
// The picker opens before slow work where it can, while the click that asked
// for the export still allows it.
async function chooseImageExportDestination(
    pageCount: number,
    firstPage: number,
    singleFile = {
        suggestedName: buildSinglePageImageExportName(firstPage),
        pickerTypes: buildImageExportPickerTypes(),
    },
): Promise<TImageExportDestination | null> {
    if (pageCount === 1) {
        const saveTarget = await pickSaveTarget(singleFile);
        return saveTarget.canceled
            ? null
            : {
                  kind: 'file',
                  saveTarget,
              };
    }
    const directory = await pickImageExportDirectory();
    if (directory === null) {
        return null;
    }
    return directory
        ? {
              kind: 'directory',
              directory,
          }
        : { kind: 'download' };
}

const CANCELED_IMAGE_EXPORT = {
    success: false as const,
    canceled: true as const,
};

async function exportImages(
    path: TDocumentRef,
    multi: boolean,
    pageNumbers?: number[],
    requestId?: TRequestId,
    source: 'pdf' | 'djvu' = 'pdf',
    local?: IImageExportLocal,
) {
    assertBrowserImageExportSource(path);
    const signal = local?.signal;
    signal?.throwIfAborted();
    const count = pageNumbers?.length || local?.totalPages || 2;
    const suggestedName = multi
        ? source === 'djvu'
            ? 'document.tiff'
            : normalizeImageExportFileName(getBrowserDocumentFileName(path).replace(/\.pdf$/iu, ''), 'tiff')
        : MULTI_PAGE_IMAGE_EXPORT_TEMPLATE;
    // The picker needs the originating click. Pinning and rendering can wait.
    const destination = await chooseImageExportDestination(
        count,
        pageNumbers?.[0] ?? 1,
        multi ? { suggestedName, pickerTypes: buildTiffSaveTypes() } : undefined,
    );
    if (!destination) {
        return CANCELED_IMAGE_EXPORT;
    }
    signal?.throwIfAborted();
    const ref = local?.pinSource ? await local.pinSource() : path;
    signal?.throwIfAborted();
    const revision = await openBrowserPdfRevision(ref);
    const format = multi
        ? 'multipage-tiff'
        : destination.kind === 'download'
          ? 'zip'
          : destination.kind === 'file'
            ? resolveImageExportFormat(destination.saveTarget.fileName, 'jpeg')
            : 'jpeg';
    const input = revision.getBlob();
    let components: Array<{ id: string; file: File }> = [];
    if (source === 'djvu' && isIndirectDjvuHeader(new Uint8Array(await input.slice(0, 25).arrayBuffer()))) {
        const viewer = await createDjvuWorkerFromPath(ref, {
            ...(signal ? { signal } : {}),
            priority: 'batch',
            onIndirectComponents: (files) => {
                components = files;
            },
        });
        await viewer.terminate();
    }
    const { output, report } = await runBrowserEngine<'image-export'>(
        {
            kind: 'image-export',
            options: {
                source,
                format,
                desktop: false,
                ...(components.length ? { components: components.map(({ id }) => id) } : {}),
                ...(pageNumbers ? { pageNumbers } : {}),
            },
        },
        [input, ...components.map(({ file }) => file)],
        {
            signal,
            onProgress(done, count) {
                const total = multi ? count / 2 : count;
                const combining = done > total;
                emitBrowserImageExportProgress(requestId, multi ? 'multipage-tiff' : 'images', {
                    phase: combining ? 'combining' : 'rendering',
                    processed: combining ? done - total : done,
                    total,
                    percent: (100 * done) / count,
                });
            },
        },
    );
    if (!output) {
        throw new Error('Image export did not produce output');
    }
    if (format === 'zip') {
        await revision.assertCurrent();
        signal?.throwIfAborted();
        local?.onCommitStarted?.();
        await downloadBrowserBytes(output, 'document-pages.zip', 'application/zip', signal);
        return { success: true as const, outputPaths: [] };
    }
    if (!report.files.length || (destination.kind === 'file' && report.files.length !== 1)) {
        throw new Error('Image export does not match the chosen destination');
    }
    const mimeType = IMAGE_EXPORT_FORMATS[format === 'multipage-tiff' ? 'tiff' : format].mimeType;
    return withDirectoryPublication(destination, async () => {
        const outputPaths: TDocumentRef[] = [];
        const claimed = new Set<string>();
        try {
            for (const [index, file] of report.files.entries()) {
                await revision.assertCurrent();
                signal?.throwIfAborted();
                const blob = output.slice(file.offset, file.offset + file.length, mimeType);
                let fileName = buildOutputFileNameWithSuffix(suggestedName, file.suffix);
                let handle: FileSystemFileHandle | null = null;
                let initial: File | undefined;
                if (destination.kind === 'file') {
                    ({ fileName, handle } = destination.saveTarget);
                } else if (destination.kind === 'directory') {
                    fileName = await claimDirectoryFileName(destination.directory, fileName, claimed);
                    signal?.throwIfAborted();
                    handle = await destination.directory.getFileHandle(fileName, { create: true });
                    initial = await handle.getFile();
                }
                const onCommitStarted = index === report.files.length - 1 ? local?.onCommitStarted : undefined;
                if (handle) {
                    try {
                        await writeBytesToHandle(handle, blob, signal, onCommitStarted ? { onCommitStarted } : undefined);
                    } catch (error) {
                        if (destination.kind === 'directory' && initial) {
                            await removeFailedDirectoryExport(destination.directory, handle, initial, error);
                        }
                        throw error;
                    }
                } else {
                    signal?.throwIfAborted();
                    onCommitStarted?.();
                    await downloadBrowserBytes(blob, fileName, mimeType, signal);
                }
                const outputRef = await browserDocumentStore.createStoredDocument(fileName, handle ? new Uint8Array() : blob, {
                    mimeType,
                    saveKind: 'generic',
                    kind: 'output',
                    retention: 'transient',
                    saveHandle: handle,
                    ...(handle ? { storageMode: 'handle' as const } : {}),
                });
                outputPaths.push(outputRef);
                if (handle) {
                    await browserDocumentStore.replaceWithHandleBackedDocument(outputRef, {
                        fileSize: blob.size,
                        saveHandle: handle,
                        saveName: fileName,
                    });
                }
                await browserDocumentStore.touchRecentFile(outputRef);
            }
            return { success: true as const, outputPaths, ...(multi ? { outputPath: outputPaths[0]! } : {}) };
        } catch (error) {
            // Only disposable store entries belong to us. Keep completed files at the destination.
            await Promise.allSettled(outputPaths.map((outputRef) => browserDocumentStore.remove(outputRef)));
            throw error;
        }
    });
}

interface ICaptureHandleTrack extends MediaStreamTrack {
    getCaptureHandle(): {
        handle?: string;
        origin?: string;
    } | null;
    cropTo(target: object): Promise<void>;
}
interface ICaptureHandleDevices extends MediaDevices {
    setCaptureHandleConfig(config: { handle: string; exposeOrigin: boolean; permittedOrigins: string[] }): void;
}
interface IRegionCaptureGlobal {
    CropTarget?: { fromElement(element: Element): Promise<object> };
}

export function createBrowserImageExportCapability(): IImageExportCapability {
    const devices = typeof navigator === 'undefined' ? undefined : (navigator.mediaDevices as ICaptureHandleDevices | undefined);
    const cropFactory = (globalThis as IRegionCaptureGlobal).CropTarget;
    let handle: string | null = null;
    try {
        if (typeof devices?.setCaptureHandleConfig === 'function') {
            handle = crypto.randomUUID();
            devices.setCaptureHandleConfig({
                handle,
                exposeOrigin: true,
                permittedOrigins: [location.origin],
            });
        }
    } catch {
        handle = null;
    }
    return {
        async captureCurrentView(region, local) {
            const constraints = devices?.getSupportedConstraints() as
                (MediaTrackSupportedConstraints & { resizeMode?: boolean }) | undefined;
            if (
                !local ||
                !handle ||
                !cropFactory ||
                typeof ImageCapture !== 'function' ||
                !devices?.getDisplayMedia ||
                !constraints?.resizeMode
            ) {
                throw new DOMException('Current-tab region capture is unavailable', 'NotSupportedError');
            }
            local.assertCurrent();
            // No await precedes the public chooser: the confirmation supplies activation.
            let stream: MediaStream;
            try {
                const options: DisplayMediaStreamOptions & Record<string, unknown> = {
                    audio: false,
                    video: { displaySurface: 'browser' },
                    preferCurrentTab: true,
                    selfBrowserSurface: 'include',
                    surfaceSwitching: 'exclude',
                    monitorTypeSurfaces: 'exclude',
                };
                stream = await devices.getDisplayMedia(options);
            } catch (error) {
                if (isAbortError(error) || (error instanceof DOMException && error.name === 'NotAllowedError')) {
                    return null;
                }
                throw error;
            }
            const stop = () => stream.getTracks().forEach((track) => track.stop());
            const track = stream.getVideoTracks()[0] as ICaptureHandleTrack | undefined;
            let bitmap: ImageBitmap | undefined;
            let canvas: HTMLCanvasElement | undefined;
            const assertSource = () => {
                local.assertCurrent();
                const captured = track?.getCaptureHandle?.();
                if (
                    stream.getAudioTracks().length ||
                    stream.getVideoTracks().length !== 1 ||
                    !track ||
                    track.readyState !== 'live' ||
                    track.muted ||
                    typeof track.cropTo !== 'function' ||
                    track.getSettings().displaySurface !== 'browser' ||
                    captured?.handle !== handle ||
                    captured.origin !== location.origin
                ) {
                    throw new DOMException('The selected source is not this document tab', 'SecurityError');
                }
            };
            const invalidate = () => {
                local.cancel();
                stop();
            };
            const events = ['capturehandlechange', 'ended', 'mute'];
            try {
                local.signal.throwIfAborted();
                assertSource();
                local.signal.addEventListener('abort', stop, { once: true });
                events.forEach((name) => track!.addEventListener(name, invalidate));
                await local.prepareFrame();
                assertSource();
                await track!.applyConstraints({ resizeMode: 'none' } as MediaTrackConstraints);
                assertSource();
                if (!local.target.isConnected) {
                    throw new DOMException('The capture target retired', 'AbortError');
                }
                const target = await cropFactory.fromElement(local.target);
                assertSource();
                await track!.cropTo(target);
                assertSource();
                const frameSize = track!.getSettings();
                assertCaptureImageBudget(frameSize.width ?? 0, frameSize.height ?? 0);
                bitmap = await new ImageCapture(track!).grabFrame();
                assertSource();
                // The immutable frame owns the pixels now; sharing ends before encoding.
                stop();
                events.forEach((name) => track!.removeEventListener(name, invalidate));
                assertCaptureImageBudget(bitmap.width, bitmap.height);
                if (
                    Math.abs(bitmap.width - region.width * region.pixelRatio) > 1 ||
                    Math.abs(bitmap.height - region.height * region.pixelRatio) > 1
                ) {
                    throw new RangeError('Capture density changed or the source was downsampled');
                }
                local.assertCurrent();
                canvas = document.createElement('canvas');
                canvas.width = bitmap.width;
                canvas.height = bitmap.height;
                const context = canvas.getContext('2d');
                if (!context) {
                    throw new Error('Capture canvas is unavailable');
                }
                context.drawImage(bitmap, 0, 0);
                const encoded = await canvasToBlob(canvas, 'image/png');
                if (encoded.size > CAPTURE_MAX_BYTES) {
                    throw new RangeError('Capture exceeds the encoded byte limit');
                }
                const png = new Uint8Array(await encoded.arrayBuffer());
                local.assertCurrent();
                return png;
            } finally {
                stop();
                local.signal.removeEventListener('abort', stop);
                events.forEach((name) => track?.removeEventListener(name, invalidate));
                bitmap?.close();
                if (canvas) {
                    releaseCanvas(canvas);
                }
            }
        },
        exportPdfToImages: (path, pages, request, source, local) => exportImages(path, false, pages, request, source, local),
        exportPdfToMultiPageTiff: (path, pages, request, source, local) => exportImages(path, true, pages, request, source, local),
        onProgress: (callback) => {
            imageExportProgressListeners.add(callback);
            return () => {
                imageExportProgressListeners.delete(callback);
            };
        },
    } satisfies TFeatureBrowserBindings<typeof IMAGE_EXPORT_PLATFORM_FEATURE>;
}
