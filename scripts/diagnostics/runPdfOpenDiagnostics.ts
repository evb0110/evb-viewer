import { getErrorMessage } from '@contracts/getErrorMessage';
import { createOpaqueTraceSourceId, PDF_RENDER_TRACE_VERSION, type IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';
import {
    DEFAULT_LARGE_PDF_FIXTURE_BYTES,
    DEFAULT_LARGE_PDF_FIXTURE_PAGES,
    generateLargePdfE2eFixture,
} from '@scripts/generate-large-pdf-e2e-fixture.mjs';
import assert from 'node:assert/strict';
import { existsSync, readFileSync, statSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import type { ConsoleMessage, Page } from 'puppeteer-core';
import { delay } from 'es-toolkit/promise';
import * as v from 'valibot';
import { evaluateInPage } from '@tests/e2e/electron/helpers/pageRuntime';
import { callWorkspaceCommand, getWorkspaceToolbarSnapshot } from '@tests/e2e/electron/helpers/workspaceExpose';
import { sessionLogFilePath } from '@scripts/electron-run/electronRunSessionPaths';
import { toPdfNavLogEntries, toPdfRenderTraceEntries } from '@scripts/diagnostics/pdfTraceEntryGuards';
import { type IPdfDiagnosticsContext, runPdfDiagnosticScenario } from '@scripts/diagnostics/runPdfDiagnosticScenario';
import {
    installCommittedSurfaceSampler,
    stopCommittedSurfaceSampler,
    summarizeCommittedSurfaceTiming,
} from '@tests/e2e/electron/helpers/viewerCommittedSurfaceContract';
import {
    PDF_OPEN_TRACE_SUMMARY_VERSION,
    summarizePdfOpenTrace,
    type IPdfOpenTraceSummary,
} from '@scripts/diagnostics/summarizePdfOpenTrace';

export { PDF_OPEN_TRACE_SUMMARY_VERSION, summarizePdfOpenTrace } from '@scripts/diagnostics/summarizePdfOpenTrace';

const LARGE_PATH_PDF_MIN_BYTES = 512 * 1024 * 1024 + 1;
const DEFAULT_GENERATED_FIXTURE_PATH = resolve(process.cwd(), '.devkit', 'tmp', 'pdf-open-diagnostic-fixture.pdf');
const DIAGNOSTIC_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-open-diagnostics.json');
const CONSOLE_OUTPUT_PATH = resolve(process.cwd(), '.devkit', 'pdf-open-console.log');
const CONSOLE_MESSAGE_LIMIT = 2_000;
export const FIRST_OWNED_PAGE_FRAME_BUDGET_MS = 500;
export const FIRST_MEANINGFUL_PIXELS_BUDGET_MS = 1_500;
export const SETTLED_GEOMETRY_TOLERANCE_PX = 2;
export const PLACEHOLDER_TRANSITION_TOLERANCE_PX = 8;
const HIGH_ZOOM = 5.03;
const SAMPLE_OFFSETS_MS = [0, 250, 500, 1_000, 1_500, 2_000, 3_000, 4_000, 4_500, 5_000, 7_000, 10_000, 15_000, 20_000, 25_000, 30_000];

const rectSchema = v.object({
    top: v.number(),
    right: v.number(),
    bottom: v.number(),
    left: v.number(),
    width: v.number(),
    height: v.number(),
});

const visualSampleSchema = v.object({
    width: v.number(),
    height: v.number(),
    cssWidth: v.number(),
    cssHeight: v.number(),
    sampleCount: v.number(),
    nonWhitePixelCount: v.number(),
    whitePixelCount: v.number(),
    transparentPixelCount: v.number(),
    stride: v.number(),
    likelyBlankWhite: v.boolean(),
    luminanceRange: v.number(),
    error: v.nullable(v.string()),
});

const pageSnapshotSchema = v.object({
    page: v.number(),
    className: v.string(),
    rect: v.nullable(rectSchema),
    computed: v.nullable(v.record(v.string(), v.string())),
    hasRenderedClass: v.boolean(),
    skeletonRect: v.nullable(rectSchema),
    skeletonComputed: v.nullable(v.record(v.string(), v.string())),
    pageCanvasRect: v.nullable(rectSchema),
    pageCanvasComputed: v.nullable(v.record(v.string(), v.string())),
    canvasCount: v.number(),
    canvasIntersectsViewport: v.boolean(),
    textSpanCount: v.number(),
    canvas: v.nullable(visualSampleSchema),
});

const openSnapshotWithoutToolbarSchema = v.object({
    label: v.string(),
    sampledAtMs: v.number(),
    url: v.string(),
    counts: v.record(v.string(), v.number()),
    workspace: v.object({
        loadingText: v.nullable(v.string()),
        hostClassName: v.nullable(v.string()),
        hostRect: v.nullable(rectSchema),
        openingSkeletonRect: v.nullable(rectSchema),
    }),
    viewer: v.object({
        className: v.nullable(v.string()),
        rect: v.nullable(rectSchema),
        scrollTop: v.nullable(v.number()),
        scrollHeight: v.nullable(v.number()),
        clientHeight: v.nullable(v.number()),
        scrollWidth: v.nullable(v.number()),
        clientWidth: v.nullable(v.number()),
        computed: v.nullable(v.record(v.string(), v.string())),
    }),
    initialPlaceholderPageRect: v.nullable(rectSchema),
    ownedPageFrameRect: v.nullable(rectSchema),
    ownedPageFrameHasSkeleton: v.boolean(),
    pages: v.array(pageSnapshotSchema),
});

type TDomRect = v.InferOutput<typeof rectSchema>;
type TSnapshotWithoutToolbar = v.InferOutput<typeof openSnapshotWithoutToolbarSchema>;

export interface IPdfOpenSnapshot extends Omit<TSnapshotWithoutToolbar, 'workspace'> {
    toolbarSampleStartedAtMs: number;
    toolbarSampleFinishedAtMs: number;
    workspace: TSnapshotWithoutToolbar['workspace'] & {
        toolbarSnapshot: unknown;
    };
}

interface IConsoleLogEntry {
    receivedAtMs: number;
    type: string;
    text: string;
    location: {
        url?: string;
        lineNumber?: number;
        columnNumber?: number;
    };
    args: unknown[];
}

interface IConsoleCollector {
    entries: IConsoleLogEntry[];
    drain: () => Promise<void>;
    dispose: () => void;
}

interface IOpenAttempt {
    startedAtMs: number;
    finishedAtMs?: number;
    opened?: boolean;
    error?: string;
}

interface IOpenTriggerResult {
    status: 'resolved' | 'failed';
    opened: boolean;
    elapsedMs: number;
    attempts: IOpenAttempt[];
    error?: string;
}

interface IOpenProgress {
    status: 'pending' | 'retrying' | 'resolved' | 'failed';
    attempts: IOpenAttempt[];
    startedAtMs: number;
    finishedAtMs?: number;
    error?: string;
}

interface IHighZoomEvidence {
    bodyHorizontalOverflow: number;
    documentHorizontalOverflow: number;
    hostRight: number | null;
    viewerRight: number | null;
    viewerHorizontalOverflow: number;
    viewerScrollLeftAfter: number;
    viewerScrollLeftBefore: number;
}

export interface IResolvedDiagnosticFixture {
    fixturePath: string;
    sourceId: string;
    bytes: number;
    mode: 'external' | 'generated-sparse-large';
}

const recordSchema = v.record(v.string(), v.unknown());

export function isExpectedOpenDiagnosticWarning(entry: Pick<IConsoleLogEntry, 'location' | 'text'>) {
    if (entry.text.includes('[pdf-render-trace]') || entry.text.includes('[pdf-nav]') || entry.text.includes('[pdf-zoom-debug]')) {
        return true;
    }
    return Boolean(
        entry.location.url?.startsWith('pptr:evaluate') &&
        entry.text.includes('Canvas2D: Multiple readback operations using getImageData') &&
        entry.text.includes('willReadFrequently'),
    );
}

export function collectConsoleRenderTrace(consoleEntries: ReadonlyArray<Pick<IConsoleLogEntry, 'args' | 'text'>>): IPdfRenderTraceEntry[] {
    return toPdfRenderTraceEntries(
        consoleEntries.flatMap((entry) => {
            const match = entry.text.match(/\[pdf-render-trace\]\s+([^\s[]+)/u);
            const payload = entry.args.find((value, index) => index > 0 && v.safeParse(recordSchema, value).success);
            if (!match?.[1] || !payload) {
                return [];
            }
            return [
                {
                    event: match[1],
                    payload,
                },
            ];
        }),
    );
}

export function collectConsoleNavLog(consoleEntries: ReadonlyArray<Pick<IConsoleLogEntry, 'args' | 'receivedAtMs' | 'text'>>) {
    return toPdfNavLogEntries(
        consoleEntries.flatMap((entry) => {
            const marker = '[pdf-nav] ';
            const markerIndex = entry.text.indexOf(marker);
            if (markerIndex < 0) {
                return [];
            }
            const data = entry.args[1];
            return [
                {
                    message: entry.text.slice(markerIndex + marker.length).replace(/\s+\[object Object\]$/u, ''),
                    args: Array.isArray(data) ? data : data === undefined ? [] : [data],
                    loggedAtMs: entry.receivedAtMs,
                },
            ];
        }),
    );
}

export function isOwnedFrameWithinBudget(firstPageShellMs: number) {
    return firstPageShellMs <= FIRST_OWNED_PAGE_FRAME_BUDGET_MS;
}

function safeJson(value: unknown) {
    try {
        return JSON.stringify(value);
    } catch {
        return String(value);
    }
}

function readCliOption(argv: readonly string[], name: string): string | null {
    const prefix = `--${name}=`;
    const match = argv.find((argument) => argument.startsWith(prefix));
    return match ? match.slice(prefix.length) : null;
}

export async function resolveDiagnosticFixture(
    argv: readonly string[] = process.argv.slice(2),
    env: NodeJS.ProcessEnv = process.env,
): Promise<IResolvedDiagnosticFixture> {
    const useGeneratedFlag = argv.includes('--generated') || env.EVB_DIAGNOSTIC_PDF_OPEN_GENERATED === '1';
    const allowSmall = argv.includes('--allow-small');
    const explicitPath = readCliOption(argv, 'fixture') ?? env.EVB_DIAGNOSTIC_PDF_OPEN_FIXTURE?.trim() ?? '';

    if (explicitPath.length > 0 && !useGeneratedFlag) {
        const fixturePath = resolve(explicitPath);
        if (!existsSync(fixturePath)) {
            throw new Error(
                `PDF open diagnostic fixture not found: ${fixturePath}. Pass --generated or omit EVB_DIAGNOSTIC_PDF_OPEN_FIXTURE to use the deterministic 513 MiB large-path fixture.`,
            );
        }
        const size = statSync(fixturePath).size;
        if (!allowSmall && size < LARGE_PATH_PDF_MIN_BYTES) {
            throw new Error(
                `PDF open diagnostic fixture (${size} bytes) is below the >512 MiB large path-backed threshold (${LARGE_PATH_PDF_MIN_BYTES} bytes). A tiny in-memory file does not exercise the path-backed open route.`,
            );
        }
        const sourceId = createOpaqueTraceSourceId(fixturePath);
        assert.ok(sourceId, 'Opaque sourceId must be derived from fixture path');
        return {
            fixturePath,
            sourceId,
            bytes: size,
            mode: 'external',
        };
    }

    const generatedPath = DEFAULT_GENERATED_FIXTURE_PATH;
    if (!existsSync(generatedPath) || statSync(generatedPath).size !== DEFAULT_LARGE_PDF_FIXTURE_BYTES) {
        await generateLargePdfE2eFixture({
            outputPath: generatedPath,
            pageCount: DEFAULT_LARGE_PDF_FIXTURE_PAGES,
            targetBytes: DEFAULT_LARGE_PDF_FIXTURE_BYTES,
        });
    }
    const size = statSync(generatedPath).size;
    const sourceId = createOpaqueTraceSourceId(generatedPath);
    assert.ok(sourceId, 'Opaque sourceId must be derived from generated fixture path');
    return {
        fixturePath: generatedPath,
        sourceId,
        bytes: size,
        mode: 'generated-sparse-large',
    };
}

async function serializeConsoleMessage(message: ConsoleMessage, startedAtMs: number): Promise<IConsoleLogEntry> {
    const args = await Promise.all(
        message
            .args()
            .slice(0, 8)
            .map(async (handle) => {
                try {
                    return await handle.jsonValue();
                } catch (error) {
                    return { unserializable: getErrorMessage(error) };
                }
            }),
    );
    const location = message.location();
    const serializedLocation: IConsoleLogEntry['location'] = {};
    if (location.url !== undefined) {
        serializedLocation.url = location.url;
    }
    if (location.lineNumber !== undefined) {
        serializedLocation.lineNumber = location.lineNumber;
    }
    if (location.columnNumber !== undefined) {
        serializedLocation.columnNumber = location.columnNumber;
    }

    return {
        receivedAtMs: Date.now() - startedAtMs,
        type: message.type(),
        text: message.text(),
        location: serializedLocation,
        args,
    };
}

function installConsoleCollector(page: Page): IConsoleCollector {
    const startedAtMs = Date.now();
    const entries: IConsoleLogEntry[] = [];
    const pending = new Set<Promise<void>>();
    const pushEntry = (entry: IConsoleLogEntry) => {
        entries.push(entry);
        if (entries.length > CONSOLE_MESSAGE_LIMIT) {
            entries.splice(0, entries.length - CONSOLE_MESSAGE_LIMIT);
        }
    };
    const consoleHandler = (message: ConsoleMessage) => {
        const task = serializeConsoleMessage(message, startedAtMs)
            .then(pushEntry)
            .catch((error) =>
                pushEntry({
                    receivedAtMs: Date.now() - startedAtMs,
                    type: 'console-serialization-error',
                    text: getErrorMessage(error),
                    location: {},
                    args: [],
                }),
            )
            .finally(() => pending.delete(task));
        pending.add(task);
    };
    const pageErrorHandler = (event: unknown) => {
        const error = event instanceof Error ? event : new Error(String(event));
        pushEntry({
            receivedAtMs: Date.now() - startedAtMs,
            type: 'pageerror',
            text: getErrorMessage(error),
            location: {},
            args: [
                {
                    name: error.name,
                    stack: error.stack,
                },
            ],
        });
    };

    page.on('console', consoleHandler);
    page.on('pageerror', pageErrorHandler);

    return {
        entries,
        drain: async () => {
            while (pending.size > 0) {
                await Promise.all([...pending]);
            }
        },
        dispose: () => {
            page.off('console', consoleHandler);
            page.off('pageerror', pageErrorHandler);
        },
    };
}

function formatConsoleEntry(entry: IConsoleLogEntry) {
    const location = entry.location.url
        ? ` ${entry.location.url}:${entry.location.lineNumber ?? 0}:${entry.location.columnNumber ?? 0}`
        : '';
    const args = entry.args.length > 0 ? ` ${safeJson(entry.args)}` : '';
    return `[${entry.receivedAtMs}ms] ${entry.type}${location} ${entry.text}${args}`;
}

async function promoteDiagnosticConsoleWarnings(page: Page) {
    await evaluateInPage(page, () => {
        Reflect.set(window, '__diagnosticWarnAsWarn', true);
    });
}

async function waitForStableWorkspace(page: Page) {
    await page.waitForFunction(
        () => {
            const host =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host[data-workspace-active="true"]') ??
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host') ??
                document.querySelector<HTMLElement>('.workspace-host');
            const hostRect = host?.getBoundingClientRect();
            return (
                typeof Reflect.get(window, '__openFileDirect') === 'function' &&
                Boolean(hostRect && hostRect.width > 100 && hostRect.height > 100)
            );
        },
        { timeout: 30_000 },
    );
    await delay(1_000);
}

function isExecutionContextReset(error: unknown) {
    if (!(error instanceof Error)) {
        return false;
    }

    return /Execution context was destroyed|Cannot find context with specified id|Target closed|Session closed|Frame was detached/i.test(
        getErrorMessage(error),
    );
}

async function openPathDirectOnce(page: Page, pdfPath: string): Promise<boolean> {
    const opened: unknown = await page.evaluate(async (path: string) => {
        const automationGrant: unknown = Reflect.get(window, '__allowRendererFileOpenForAutomation');
        if (typeof automationGrant === 'function') {
            await Reflect.apply(automationGrant, window, [path]);
        }

        const openFileDirect: unknown = Reflect.get(window, '__openFileDirect');
        if (typeof openFileDirect !== 'function') {
            throw new Error('window.__openFileDirect is not available');
        }

        return Reflect.apply(openFileDirect, window, [path]);
    }, pdfPath);
    return Boolean(opened);
}

async function openPathDirectWithRetry(page: Page, pdfPath: string, progress: IOpenProgress): Promise<IOpenTriggerResult> {
    const timeoutMs = 45_000;
    const startedAtMs = Date.now();
    let lastError: string | undefined;

    while (Date.now() - startedAtMs < timeoutMs) {
        const attempt: IOpenAttempt = { startedAtMs: Date.now() - startedAtMs };
        progress.attempts.push(attempt);
        try {
            const opened = await openPathDirectOnce(page, pdfPath);
            attempt.finishedAtMs = Date.now() - startedAtMs;
            attempt.opened = opened;
            progress.status = 'resolved';
            progress.finishedAtMs = Date.now();
            return {
                status: 'resolved',
                opened,
                elapsedMs: Date.now() - startedAtMs,
                attempts: progress.attempts,
            };
        } catch (error) {
            lastError = getErrorMessage(error);
            attempt.finishedAtMs = Date.now() - startedAtMs;
            attempt.error = lastError;
            progress.status = 'retrying';
            progress.error = lastError;
            if (!isExecutionContextReset(error)) {
                break;
            }
            await delay(500);
        }
    }

    progress.status = 'failed';
    progress.finishedAtMs = Date.now();
    if (lastError !== undefined) {
        progress.error = lastError;
    }
    const result: IOpenTriggerResult = {
        status: 'failed',
        opened: false,
        elapsedMs: Date.now() - startedAtMs,
        attempts: progress.attempts,
    };
    if (lastError !== undefined) {
        result.error = lastError;
    }
    return result;
}

async function collectOpenSnapshot(page: Page, label: string, startedAtMs: number): Promise<IPdfOpenSnapshot> {
    // Use canonical viewer classes (matching pdfViewerDom.ts) without legacy aliases.
    const domContract = {
        pageContainerSelector: '.page_container',
        renderedPageContainerClass: 'page_container--rendered',
        renderedPageContainerSelector: '.page_container--rendered',
        pageCanvasSelector: '.page_canvas',
        pageCanvasElementSelector: '.page_canvas canvas',
        textLayerSpanSelector: '.text-layer span',
        pageSkeletonSelector: '.document-page-skeleton',
    };
    const rawSnapshot: unknown = await evaluateInPage(
        page,
        (snapshotLabel: string, nodeStartedAtMs: number, selectors: typeof domContract) => {
            const rectSnapshot = (element: Element | null) => {
                if (!element) {
                    return null;
                }
                const rect = element.getBoundingClientRect();
                return {
                    top: Math.round(rect.top),
                    right: Math.round(rect.right),
                    bottom: Math.round(rect.bottom),
                    left: Math.round(rect.left),
                    width: Math.round(rect.width),
                    height: Math.round(rect.height),
                };
            };

            const styleSnapshot = (element: Element | null) => {
                if (!element) {
                    return null;
                }
                const style = window.getComputedStyle(element);
                return {
                    display: style.display,
                    visibility: style.visibility,
                    opacity: style.opacity,
                    overflow: style.overflow,
                    overflowY: style.overflowY,
                    position: style.position,
                };
            };

            const isVisibleElement = (element: HTMLElement) => {
                const rect = element.getBoundingClientRect();
                const style = window.getComputedStyle(element);
                return (
                    rect.width > 0 &&
                    rect.height > 0 &&
                    style.display !== 'none' &&
                    style.visibility !== 'hidden' &&
                    Number(style.opacity || '1') > 0
                );
            };

            const intersectsViewport = (element: HTMLElement) => {
                if (!isVisibleElement(element)) {
                    return false;
                }
                const rect = element.getBoundingClientRect();
                return rect.bottom > 0 && rect.right > 0 && rect.top < window.innerHeight && rect.left < window.innerWidth;
            };

            const sampleVisual = (visual: HTMLCanvasElement | HTMLImageElement | null) => {
                if (!visual) {
                    return null;
                }
                const intrinsicWidth = visual instanceof HTMLCanvasElement ? visual.width : visual.naturalWidth;
                const intrinsicHeight = visual instanceof HTMLCanvasElement ? visual.height : visual.naturalHeight;
                const rect = visual.getBoundingClientRect();
                const result: {
                    width: number;
                    height: number;
                    cssWidth: number;
                    cssHeight: number;
                    sampleCount: number;
                    nonWhitePixelCount: number;
                    whitePixelCount: number;
                    transparentPixelCount: number;
                    stride: number;
                    likelyBlankWhite: boolean;
                    luminanceRange: number;
                    error: string | null;
                } = {
                    width: intrinsicWidth,
                    height: intrinsicHeight,
                    cssWidth: Math.round(rect.width),
                    cssHeight: Math.round(rect.height),
                    sampleCount: 0,
                    nonWhitePixelCount: 0,
                    whitePixelCount: 0,
                    transparentPixelCount: 0,
                    stride: 0,
                    likelyBlankWhite: false,
                    luminanceRange: 0,
                    error: null,
                };

                try {
                    if (intrinsicWidth <= 0 || intrinsicHeight <= 0) {
                        result.error = 'visual source unavailable or empty';
                        return result;
                    }

                    const sampleSize = 48;
                    const sampleCanvas = document.createElement('canvas');
                    sampleCanvas.width = sampleSize;
                    sampleCanvas.height = sampleSize;
                    const sampleContext = sampleCanvas.getContext('2d', { willReadFrequently: true });
                    if (!sampleContext) {
                        result.error = 'bounded sample canvas context unavailable';
                        return result;
                    }
                    sampleContext.drawImage(visual, 0, 0, sampleSize, sampleSize);
                    const pixels = sampleContext.getImageData(0, 0, sampleSize, sampleSize).data;
                    result.stride = Math.max(intrinsicWidth, intrinsicHeight) / sampleSize;
                    let minLuminance = 255;
                    let maxLuminance = 0;
                    for (let y = 0; y < sampleSize; y += 1) {
                        for (let x = 0; x < sampleSize; x += 1) {
                            const offset = (y * sampleSize + x) * 4;
                            const red = pixels[offset] ?? 0;
                            const green = pixels[offset + 1] ?? 0;
                            const blue = pixels[offset + 2] ?? 0;
                            const alpha = pixels[offset + 3] ?? 0;
                            const luminance = red * 0.2126 + green * 0.7152 + blue * 0.0722;
                            if (alpha > 0) {
                                minLuminance = Math.min(minLuminance, luminance);
                                maxLuminance = Math.max(maxLuminance, luminance);
                            }
                            result.sampleCount += 1;
                            if (alpha === 0) {
                                result.transparentPixelCount += 1;
                            } else if (red >= 248 && green >= 248 && blue >= 248) {
                                result.whitePixelCount += 1;
                            } else {
                                result.nonWhitePixelCount += 1;
                            }
                        }
                    }
                    result.likelyBlankWhite =
                        result.sampleCount > 0 && result.nonWhitePixelCount === 0 && result.transparentPixelCount === 0;
                    result.luminanceRange = Math.round(maxLuminance - minLuminance);
                } catch (error) {
                    result.error = error instanceof Error ? error.message : String(error);
                }

                return result;
            };

            const activeHost =
                document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host') ??
                Array.from(document.querySelectorAll<HTMLElement>('.workspace-host')).find(isVisibleElement) ??
                null;
            const visibleViewers = Array.from(document.querySelectorAll<HTMLElement>('#pdf-viewer')).filter(isVisibleElement);
            const activeViewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
            const viewer = activeViewer && isVisibleElement(activeViewer) ? activeViewer : (visibleViewers[0] ?? null);
            const pageContainers = Array.from(viewer?.querySelectorAll<HTMLElement>(selectors.pageContainerSelector) ?? []);
            const visiblePages = pageContainers.filter((container) => {
                const rect = container.getBoundingClientRect();
                return rect.bottom > 0 && rect.top < window.innerHeight;
            });
            const firstPage = pageContainers[0] ?? null;
            const pagesToSample = Array.from(new Set([firstPage, ...visiblePages].flatMap((element) => (element ? [element] : [])))).slice(
                0,
                5,
            );
            const legacyInitialPageFrame = document.querySelector<HTMLElement>(
                '[data-evb-initial-visual-placeholder="true"] .pdf-initial-surface-placeholder__page-shell',
            );
            const ownedFrameCandidates = [
                document.querySelector<HTMLElement>('.document-viewer-chassis__opening-page'),
                legacyInitialPageFrame,
                firstPage?.querySelector<HTMLElement>(`${selectors.pageCanvasSelector}.canvasWrapper`) ?? null,
            ];
            const ownedPageFrame = ownedFrameCandidates.find((candidate) => candidate !== null && isVisibleElement(candidate)) ?? null;

            return {
                label: snapshotLabel,
                sampledAtMs: Date.now() - nodeStartedAtMs,
                url: window.location.href,
                counts: {
                    workspaceHosts: document.querySelectorAll('.workspace-host').length,
                    visibleViewers: visibleViewers.length,
                    pageContainers: pageContainers.length,
                    renderedPages: viewer?.querySelectorAll(selectors.renderedPageContainerSelector).length ?? 0,
                    pageSkeletons: viewer?.querySelectorAll(selectors.pageSkeletonSelector).length ?? 0,
                    visiblePageSkeletons: Array.from(viewer?.querySelectorAll<HTMLElement>(selectors.pageSkeletonSelector) ?? []).filter(
                        intersectsViewport,
                    ).length,
                    canvases: viewer?.querySelectorAll(selectors.pageCanvasElementSelector).length ?? 0,
                    textSpans: viewer?.querySelectorAll(selectors.textLayerSpanSelector).length ?? 0,
                    loadingStates: document.querySelectorAll('.pdf-loading, .pdf-loading-overlay, [data-loading="true"]').length,
                    errorStates: document.querySelectorAll('.pdf-error, .viewer-error, [data-error="true"]').length,
                    visibleLoadingStates: Array.from(
                        document.querySelectorAll<HTMLElement>(
                            '.document-loading, .pdf-loading, .pdf-loading-overlay, [data-loading="true"]',
                        ),
                    ).filter(intersectsViewport).length,
                    visibleOpeningFallbacks: Array.from(
                        document.querySelectorAll<HTMLElement>('.workspace-host-document-open-fallback'),
                    ).filter(intersectsViewport).length,
                },
                workspace: {
                    loadingText:
                        document.querySelector<HTMLElement>('.document-loading, .pdf-loading, .pdf-loading-overlay')?.textContent.trim() ??
                        null,
                    hostClassName: activeHost?.className ?? null,
                    hostRect: rectSnapshot(activeHost),
                    openingSkeletonRect: rectSnapshot(document.querySelector('.workspace-host-document-open-fallback')),
                },
                viewer: {
                    className: viewer?.className ?? null,
                    rect: rectSnapshot(viewer),
                    scrollTop: viewer?.scrollTop ?? null,
                    scrollHeight: viewer?.scrollHeight ?? null,
                    clientHeight: viewer?.clientHeight ?? null,
                    scrollWidth: viewer?.scrollWidth ?? null,
                    clientWidth: viewer?.clientWidth ?? null,
                    computed: styleSnapshot(viewer),
                },
                initialPlaceholderPageRect: rectSnapshot(legacyInitialPageFrame),
                ownedPageFrameRect: rectSnapshot(ownedPageFrame),
                ownedPageFrameHasSkeleton: Boolean(ownedPageFrame?.querySelector(selectors.pageSkeletonSelector)),
                pages: pagesToSample.map((pageContainer) => {
                    const canvas = pageContainer.querySelector<HTMLCanvasElement>(selectors.pageCanvasElementSelector);
                    const skeleton = pageContainer.querySelector<HTMLElement>(selectors.pageSkeletonSelector);
                    const pageCanvas = pageContainer.querySelector<HTMLElement>(selectors.pageCanvasSelector);
                    return {
                        page: Number(pageContainer.dataset.page ?? pageContainer.getAttribute('data-page-number') ?? 0),
                        className: pageContainer.className,
                        rect: rectSnapshot(pageContainer),
                        computed: styleSnapshot(pageContainer),
                        hasRenderedClass: pageContainer.classList.contains(selectors.renderedPageContainerClass),
                        skeletonRect: rectSnapshot(skeleton),
                        skeletonComputed: styleSnapshot(skeleton),
                        pageCanvasRect: rectSnapshot(pageCanvas),
                        pageCanvasComputed: styleSnapshot(pageCanvas),
                        canvasCount: pageContainer.querySelectorAll(selectors.pageCanvasElementSelector).length,
                        canvasIntersectsViewport: canvas ? intersectsViewport(canvas) : false,
                        textSpanCount: pageContainer.querySelectorAll(selectors.textLayerSpanSelector).length,
                        canvas: sampleVisual(canvas),
                    };
                }),
            };
        },
        label,
        startedAtMs,
        domContract,
    );
    const snapshot = v.parse(openSnapshotWithoutToolbarSchema, rawSnapshot);
    const toolbarSampleStartedAtMs = Date.now() - startedAtMs;
    const toolbarSnapshot: unknown = await getWorkspaceToolbarSnapshot(page, { requireVisible: true });
    const toolbarSampleFinishedAtMs = Date.now() - startedAtMs;
    return {
        ...snapshot,
        toolbarSampleStartedAtMs,
        toolbarSampleFinishedAtMs,
        workspace: {
            ...snapshot.workspace,
            toolbarSnapshot,
        },
    };
}

function readSnapshotCanvasNonWhitePixels(snapshot: IPdfOpenSnapshot) {
    let total = 0;
    for (const page of snapshot.pages) {
        if (!page.canvasIntersectsViewport || !page.canvas) {
            continue;
        }
        total += page.canvas.nonWhitePixelCount;
    }
    return total;
}

function readSnapshotCanvasLuminanceRange(snapshot: IPdfOpenSnapshot) {
    let maximum = 0;
    for (const page of snapshot.pages) {
        if (!page.canvasIntersectsViewport || !page.canvas) {
            continue;
        }
        maximum = Math.max(maximum, page.canvas.luminanceRange);
    }
    return maximum;
}

function hasMeaningfulPagePixels(snapshot: IPdfOpenSnapshot) {
    return readSnapshotCanvasNonWhitePixels(snapshot) > 0 && readSnapshotCanvasLuminanceRange(snapshot) > 8;
}

function readSnapshotPageRect(snapshot: IPdfOpenSnapshot): TDomRect | null {
    const page = snapshot.pages.find((value) => value.canvasIntersectsViewport);
    return page?.rect ?? null;
}

function readSnapshotCanvasRect(snapshot: IPdfOpenSnapshot): TDomRect | null {
    const page = snapshot.pages.find((value) => value.canvasIntersectsViewport);
    return page?.pageCanvasRect ?? null;
}

export function assertPdfOpenAcceptance(input: {
    triggerResult: IOpenTriggerResult;
    snapshots: readonly IPdfOpenSnapshot[];
    beforeScroll: IPdfOpenSnapshot;
    afterScroll: IPdfOpenSnapshot;
    openTraceSummary: IPdfOpenTraceSummary;
    consoleEntries: readonly IConsoleLogEntry[];
    recentOpenWarnings: readonly IConsoleLogEntry[];
    highZoom: IHighZoomEvidence;
    mainProcessLog: string;
    scrollResult: Awaited<ReturnType<typeof scrollActiveViewer>>;
    surfaceTrace: Awaited<ReturnType<typeof stopCommittedSurfaceSampler>>;
    expectPathBacked: boolean;
}) {
    const allSnapshots = [...input.snapshots, input.beforeScroll, input.afterScroll];
    const evidence = () =>
        safeJson({
            triggerResult: input.triggerResult,
            openTraceSummary: input.openTraceSummary,
            snapshots: allSnapshots.map((snapshot) => ({
                label: snapshot.label,
                sampledAtMs: snapshot.sampledAtMs,
                counts: snapshot.counts,
                hostRect: snapshot.workspace.hostRect,
                viewer: snapshot.viewer,
                ownedPageFrameRect: snapshot.ownedPageFrameRect,
                ownedPageFrameHasSkeleton: snapshot.ownedPageFrameHasSkeleton,
                nonWhitePixels: readSnapshotCanvasNonWhitePixels(snapshot),
                luminanceRange: readSnapshotCanvasLuminanceRange(snapshot),
            })),
        });

    assert.equal(input.triggerResult.status, 'resolved', evidence());
    assert.equal(input.triggerResult.opened, true, evidence());
    assert.equal(input.triggerResult.attempts.length, 1, evidence());

    const firstMeaningfulPixels = input.snapshots.find(hasMeaningfulPagePixels);
    assert.ok(firstMeaningfulPixels, evidence());
    assert.ok(firstMeaningfulPixels.sampledAtMs <= FIRST_MEANINGFUL_PIXELS_BUDGET_MS, evidence());

    const firstNonblank = input.snapshots.find(
        (snapshot) =>
            (snapshot.counts.visibleViewers ?? 0) === 1 &&
            (snapshot.counts.canvases ?? 0) > 0 &&
            readSnapshotCanvasNonWhitePixels(snapshot) > 0 &&
            readSnapshotCanvasLuminanceRange(snapshot) > 8,
    );
    assert.ok(firstNonblank, evidence());

    const visuallySettled = allSnapshots.filter((snapshot) => snapshot.sampledAtMs >= firstNonblank.sampledAtMs);
    assert.ok(visuallySettled.length > 0, evidence());
    for (const snapshot of visuallySettled) {
        assert.equal(snapshot.counts.workspaceHosts, 1, evidence());
        assert.equal(snapshot.counts.visibleViewers, 1, evidence());
        assert.equal(snapshot.counts.visiblePageSkeletons, 0, evidence());
        assert.equal(snapshot.counts.visibleOpeningFallbacks, 0, evidence());
        assert.equal(snapshot.counts.visibleLoadingStates, 0, evidence());
        assert.equal(snapshot.counts.errorStates, 0, evidence());
        if (snapshot.viewer.scrollWidth !== null && snapshot.viewer.clientWidth !== null) {
            assert.ok(snapshot.viewer.scrollWidth <= snapshot.viewer.clientWidth + 1, evidence());
        }
    }

    const stableHostRects = visuallySettled.map((snapshot) => snapshot.workspace.hostRect).filter((value) => value !== null);
    const stablePageRects = input.snapshots
        .filter((snapshot) => snapshot.sampledAtMs >= firstNonblank.sampledAtMs)
        .map(readSnapshotPageRect)
        .filter((value) => value !== null);
    const stableCanvasRects = input.snapshots
        .filter((snapshot) => snapshot.sampledAtMs >= firstNonblank.sampledAtMs)
        .map(readSnapshotCanvasRect)
        .filter((value) => value !== null);
    const stableViewerRects = visuallySettled.map((snapshot) => snapshot.viewer.rect).filter((value) => value !== null);

    for (const rects of [stableViewerRects, stableHostRects, stablePageRects, stableCanvasRects]) {
        assert.ok(rects.length > 0, evidence());
        const baseline = rects[0];
        assert.ok(baseline, evidence());
        for (const rect of rects) {
            assert.ok(Math.abs(rect.top - baseline.top) <= SETTLED_GEOMETRY_TOLERANCE_PX, evidence());
            assert.ok(Math.abs(rect.width - baseline.width) <= SETTLED_GEOMETRY_TOLERANCE_PX, evidence());
            assert.ok(Math.abs(rect.height - baseline.height) <= SETTLED_GEOMETRY_TOLERANCE_PX, evidence());
        }
    }

    const ownedFrameSnapshots = input.snapshots.filter(
        (snapshot) => snapshot.sampledAtMs <= firstNonblank.sampledAtMs && snapshot.ownedPageFrameRect !== null,
    );
    const firstOwnedFrameSnapshot = ownedFrameSnapshots[0];
    const firstOwnedFrameRect = firstOwnedFrameSnapshot?.ownedPageFrameRect ?? null;
    const firstPageRect = readSnapshotPageRect(firstNonblank);
    assert.ok(firstOwnedFrameSnapshot && firstOwnedFrameRect && firstPageRect, evidence());
    const surfaceTiming = summarizeCommittedSurfaceTiming(input.surfaceTrace);
    assert.ok(surfaceTiming.firstPageShellMs !== null && isOwnedFrameWithinBudget(surfaceTiming.firstPageShellMs), evidence());
    assert.deepEqual(input.surfaceTrace.errors ?? [], [], evidence());
    assert.ok(Math.abs(firstOwnedFrameRect.top - firstPageRect.top) <= PLACEHOLDER_TRANSITION_TOLERANCE_PX, evidence());
    assert.ok(Math.abs(firstOwnedFrameRect.width - firstPageRect.width) <= PLACEHOLDER_TRANSITION_TOLERANCE_PX, evidence());
    assert.ok(Math.abs(firstOwnedFrameRect.height - firstPageRect.height) <= PLACEHOLDER_TRANSITION_TOLERANCE_PX, evidence());
    for (const snapshot of ownedFrameSnapshots) {
        const rect = snapshot.ownedPageFrameRect;
        assert.ok(rect, evidence());
        assert.ok(Math.abs(rect.top - firstOwnedFrameRect.top) <= SETTLED_GEOMETRY_TOLERANCE_PX, evidence());
        assert.ok(Math.abs(rect.width - firstOwnedFrameRect.width) <= SETTLED_GEOMETRY_TOLERANCE_PX, evidence());
        assert.ok(Math.abs(rect.height - firstOwnedFrameRect.height) <= SETTLED_GEOMETRY_TOLERANCE_PX, evidence());
    }

    // Versioned open-lifecycle trace contract assertions (no dead events, no forced validation/commit ordering).
    const { openTraceSummary } = input;
    assert.equal(openTraceSummary.summaryVersion, PDF_OPEN_TRACE_SUMMARY_VERSION, evidence());
    assert.ok(openTraceSummary.traceVersionsObserved.includes(PDF_RENDER_TRACE_VERSION), evidence());
    assert.equal(openTraceSummary.attempt?.outcome, 'accepted', evidence());
    assert.equal(openTraceSummary.milestones.openClaim.availability, 'observed', evidence());
    assert.equal(openTraceSummary.milestones.engineSubmit.availability, 'observed', evidence());
    assert.equal(openTraceSummary.milestones.engineOpen.availability, 'observed', evidence());
    assert.equal(openTraceSummary.milestones.geometryReady.availability, 'observed', evidence());
    assert.equal(openTraceSummary.milestones.firstCommittedRaster.availability, 'observed', evidence());
    assert.equal(openTraceSummary.milestones.firstSampledMeaningfulPixels.availability, 'observed', evidence());
    assert.equal(openTraceSummary.bytes.declaredFileSize.availability, 'observed', evidence());
    assert.equal(openTraceSummary.bytes.vfsRequestedRange.availability, 'unavailable', evidence());
    if (input.expectPathBacked) {
        assert.equal(openTraceSummary.attempt?.sourceKind, 'path', evidence());
        assert.equal(openTraceSummary.bytes.eagerJsRead.availability, 'observed', evidence());
        assert.equal(openTraceSummary.bytes.eagerJsRead.value, 0, evidence());
    }
    assert.equal(openTraceSummary.sourceBoundaryVerification.status, 'verified', evidence());
    assert.ok(openTraceSummary.sourceBoundaryVerification.boundariesObserved.length >= 2, evidence());
    assert.equal(openTraceSummary.supersededRenderVerification.supersededThatWonCount, 0, evidence());
    assert.equal(openTraceSummary.traceIntegrity.outOfOrderCount, 0, evidence());
    assert.equal(openTraceSummary.traceIntegrity.overlappingOpenCount, 0, evidence());
    assert.deepEqual(openTraceSummary.traceIntegrity.anomalies, [], evidence());

    assert.equal(input.recentOpenWarnings.length, 0, evidence());
    const unexpectedConsoleFailures = input.consoleEntries.filter(
        (entry) =>
            entry.type === 'pageerror' || entry.type === 'error' || (entry.type === 'warn' && !isExpectedOpenDiagnosticWarning(entry)),
    );
    assert.deepEqual(unexpectedConsoleFailures, [], evidence());
    assert.doesNotMatch(
        input.mainProcessLog,
        /(?:uncaught|unhandled promise|fatal|renderer process (?:crashed|gone)|error:)/iu,
        evidence(),
    );
    assert.equal(input.scrollResult.scrolled, true, evidence());
    assert.equal(input.scrollResult.target, 'pdf-viewer', evidence());
    assert.ok((input.scrollResult.afterScrollTop ?? 0) > (input.scrollResult.beforeScrollTop ?? 0), evidence());
    assert.ok(input.highZoom.viewerHorizontalOverflow > 0, evidence());
    assert.ok(input.highZoom.viewerScrollLeftAfter > input.highZoom.viewerScrollLeftBefore, evidence());
    assert.ok(input.highZoom.documentHorizontalOverflow <= 1, evidence());
    assert.ok(input.highZoom.bodyHorizontalOverflow <= 1, evidence());
    assert.ok(
        input.highZoom.hostRight !== null &&
            input.highZoom.viewerRight !== null &&
            Math.abs(input.highZoom.hostRight - input.highZoom.viewerRight) <= 2,
        evidence(),
    );
}

interface IScrollActiveViewerResult {
    scrolled: boolean;
    reason?: string;
    target: 'document' | 'pdf-viewer' | null;
    beforeScrollTop: number | null;
    afterScrollTop: number | null;
}

async function scrollActiveViewer(page: Page): Promise<IScrollActiveViewerResult> {
    return evaluateInPage(page, (): IScrollActiveViewerResult => {
        const activeViewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
        const visibleViewer = Array.from(document.querySelectorAll<HTMLElement>('#pdf-viewer')).find((candidate) => {
            const rect = candidate.getBoundingClientRect();
            const style = window.getComputedStyle(candidate);
            return rect.width > 0 && rect.height > 0 && style.display !== 'none' && style.visibility !== 'hidden';
        });
        const scroller = activeViewer ?? visibleViewer ?? document.scrollingElement;
        if (!scroller) {
            return {
                scrolled: false,
                reason: 'no scroll target',
                target: null,
                beforeScrollTop: null,
                afterScrollTop: null,
            };
        }

        const beforeScrollTop = scroller.scrollTop;
        scroller.scrollTop = beforeScrollTop + 96;
        scroller.dispatchEvent(new Event('scroll', { bubbles: true }));
        window.dispatchEvent(new Event('scroll'));
        return {
            scrolled: true,
            target: scroller === document.scrollingElement ? 'document' : 'pdf-viewer',
            beforeScrollTop,
            afterScrollTop: scroller.scrollTop,
        };
    });
}

async function collectHighZoomEvidence(page: Page): Promise<IHighZoomEvidence> {
    const zoomResult = await callWorkspaceCommand(page, 'setCustomZoomFromDisplay', [HIGH_ZOOM]);
    assert.equal(zoomResult.called, true);
    await page.waitForFunction(
        () => {
            const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
            return Boolean(viewer && viewer.scrollWidth > viewer.clientWidth + 20);
        },
        { timeout: 10_000 },
    );
    return evaluateInPage(page, () => {
        const viewer = document.querySelector<HTMLElement>('.editor-pane.is-active #pdf-viewer');
        const host = document.querySelector<HTMLElement>('.editor-pane.is-active .workspace-host');
        if (!viewer) {
            throw new Error('Active PDF viewer unavailable for high-zoom evidence');
        }
        const viewerRect = viewer.getBoundingClientRect();
        const hostRect = host?.getBoundingClientRect() ?? null;
        const viewerScrollLeftBefore = viewer.scrollLeft;
        viewer.scrollLeft = Math.min(viewer.scrollWidth - viewer.clientWidth, viewerScrollLeftBefore + 96);
        viewer.dispatchEvent(new Event('scroll', { bubbles: true }));
        return {
            bodyHorizontalOverflow: Math.max(0, document.body.scrollWidth - document.body.clientWidth),
            documentHorizontalOverflow: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
            hostRight: hostRect?.right ?? null,
            viewerRight: viewerRect.right,
            viewerHorizontalOverflow: viewer.scrollWidth - viewer.clientWidth,
            viewerScrollLeftAfter: viewer.scrollLeft,
            viewerScrollLeftBefore,
        };
    });
}

function readMainProcessLog(sessionName: string) {
    try {
        return readFileSync(sessionLogFilePath(sessionName), 'utf8');
    } catch {
        return '';
    }
}

export function createPdfOpenDiagnosticScenario(fixture: IResolvedDiagnosticFixture) {
    return {
        name: 'diagnostic-pdf-open',
        pdfPath: fixture.fixturePath,
        fixtureError: `PDF open diagnostic fixture not found: ${fixture.fixturePath}`,
        diagnostics: {
            console: true,
            navigation: true,
            render: true,
        },
        skipDefaultOpen: true,
        prepare: (context: IPdfDiagnosticsContext) => installConsoleCollector(context.page),
        afterDiagnosticsEnabled: async (context: IPdfDiagnosticsContext) => promoteDiagnosticConsoleWarnings(context.page),
        run: async (context: IPdfDiagnosticsContext, consoleCollector: IConsoleCollector) => {
            const { page, session } = context;
            await waitForStableWorkspace(page);
            await installCommittedSurfaceSampler(page);
            const diagnosticStartedAtMs = Date.now();
            const openProgress: IOpenProgress = {
                status: 'pending',
                attempts: [],
                startedAtMs: diagnosticStartedAtMs,
            };
            const openPromise = openPathDirectWithRetry(page, fixture.fixturePath, openProgress);
            const snapshots = await context.sampling.atOffsets(diagnosticStartedAtMs, SAMPLE_OFFSETS_MS, (offsetMs) =>
                collectOpenSnapshot(page, `open+${offsetMs}ms`, diagnosticStartedAtMs),
            );
            const triggerResult = await openPromise;
            const beforeScroll = await collectOpenSnapshot(page, 'before-scroll', diagnosticStartedAtMs);
            const scrollResult = await scrollActiveViewer(page);
            await delay(1_000);
            const afterScroll = await collectOpenSnapshot(page, 'after-scroll+1000ms', diagnosticStartedAtMs);
            const highZoom = await collectHighZoomEvidence(page);
            const surfaceTrace = await stopCommittedSurfaceSampler(page);
            const surfaceTiming = summarizeCommittedSurfaceTiming(surfaceTrace);
            const bufferedNavLog = toPdfNavLogEntries(await context.trace.collectNavigation());
            const bufferedRenderTrace = toPdfRenderTraceEntries(await context.trace.collectRender());
            await consoleCollector.drain();
            const consoleEntries = [...consoleCollector.entries];
            const navLog = bufferedNavLog.length > 0 ? bufferedNavLog : collectConsoleNavLog(consoleEntries);
            const renderTrace = bufferedRenderTrace.length > 0 ? bufferedRenderTrace : collectConsoleRenderTrace(consoleEntries);
            const mainProcessLog = readMainProcessLog(session.name);
            const firstMeaningfulPixels = snapshots.find(hasMeaningfulPagePixels);
            const openTraceSummary = summarizePdfOpenTrace(renderTrace, {
                ownedPageShellMs: surfaceTiming.firstPageShellMs,
                sampledMeaningfulPixelsMs: firstMeaningfulPixels?.sampledAtMs ?? null,
            });
            const recentOpenWarnings = consoleEntries.filter((entry) => entry.text.includes('Document open visual settle timed out'));

            const diagnostic = {
                fixture: {
                    sourceId: fixture.sourceId,
                    bytes: fixture.bytes,
                    mode: fixture.mode,
                },
                capturedAt: new Date().toISOString(),
                triggerResult,
                openProgress,
                snapshots,
                beforeScroll,
                scrollResult,
                afterScroll,
                highZoom,
                surfaceTiming,
                surfaceTraceErrors: surfaceTrace.errors ?? [],
                navLog,
                renderTrace,
                openTraceSummary,
                consoleEntries,
                mainProcessLog,
                recentOpenWarnings,
                renderTracePageOne: renderTrace.filter((entry) => {
                    const pageNumber = entry.payload.pageNumber ?? entry.payload.page;
                    return pageNumber === 1;
                }),
            };
            context.artifacts.writeJson(DIAGNOSTIC_OUTPUT_PATH, diagnostic);
            context.artifacts.writeText(CONSOLE_OUTPUT_PATH, `${consoleEntries.map(formatConsoleEntry).join('\n')}\n`);

            assertPdfOpenAcceptance({
                triggerResult,
                snapshots,
                beforeScroll,
                afterScroll,
                openTraceSummary,
                consoleEntries,
                recentOpenWarnings,
                highZoom,
                mainProcessLog,
                scrollResult,
                surfaceTrace,
                expectPathBacked: fixture.bytes >= LARGE_PATH_PDF_MIN_BYTES,
            });
            assert.equal(existsSync(DIAGNOSTIC_OUTPUT_PATH), true);
            assert.equal(existsSync(CONSOLE_OUTPUT_PATH), true);
        },
        cleanup: async (context: IPdfDiagnosticsContext, consoleCollector: IConsoleCollector) => {
            await evaluateInPage(context.page, () => {
                Reflect.deleteProperty(window, '__diagnosticWarnAsWarn');
            }).catch(() => {});
            await stopCommittedSurfaceSampler(context.page).catch(() => ({
                errors: [],
                frames: [],
            }));
            consoleCollector.dispose();
        },
    };
}

export async function runPdfOpenDiagnostics(argv: readonly string[] = process.argv.slice(2), env: NodeJS.ProcessEnv = process.env) {
    const fixture = await resolveDiagnosticFixture(argv, env);
    await runPdfDiagnosticScenario(createPdfOpenDiagnosticScenario(fixture));
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
    await runPdfOpenDiagnostics().catch((error: unknown) => {
        console.error(getErrorMessage(error));
        process.exitCode = 1;
    });
}
