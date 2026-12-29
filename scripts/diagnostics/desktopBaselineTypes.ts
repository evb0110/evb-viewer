import type { IPageCapture } from '@scripts/diagnostics/pageCaptureMatch';

/** One visual sample of the document viewport: pages that intersect it and are not showing final content. */
export interface IVisualSample {
    atEpochMs: number;
    /** Viewport scroll offset, the evidence that the input script moved the view. */
    scroll: { top: number; left: number };
    visible: number[];
    blank: number[];
    stale: number[];
}

/**
 * What the M01 harness needs from an application under test. M07 adds a
 * second implementation for the native binary; the cases and metrics stay.
 */
export interface IAppSession {
    rootPid: number;
    processStartEpochMs: number;
    /** Renderer clock minus harness clock, measured once; both are wall-clock epochs on one host. */
    clockOffsetMs: number;
    /** The app's own "shell is interactive" signal, epoch ms. */
    waitForShellSignal: (timeoutMs: number) => Promise<number>;
    /** The app's own "first correct page" signal, epoch ms, or null when the app emits none for this document kind. */
    waitForFirstPageSignal: (timeoutMs: number) => Promise<number | null>;
    /** First frame (epoch ms) in which `page` is the dominant visible page and shows final content. */
    waitForPageReady: (page: number, timeoutMs: number) => Promise<number>;
    /** First frame (epoch ms) in which every visible page shows final content, or null on timeout. */
    waitForViewSettled: (timeoutMs: number) => Promise<number | null>;
    capturePage: (page: number) => Promise<IPageCapture>;
    pageCount: () => Promise<number>;
    startVisualTrace: () => Promise<void>;
    stopVisualTrace: () => Promise<IVisualSample[]>;
    /** Suspends and resumes sampling without discarding samples; both return the renderer's epoch ms at that moment. */
    pauseVisualTrace: () => Promise<number>;
    resumeVisualTrace: () => Promise<number>;
    /** One wheel notch over the document viewport; `atFraction` positions the pointer within it (default centre). */
    wheel: (input: { deltaX?: number; deltaY?: number; zoomModifier?: boolean; atFraction?: { x: number; y: number } }) => Promise<void>;
    setZoom: (factor: number) => Promise<void>;
    fitWidth: () => Promise<void>;
    goToPage: (page: number) => Promise<void>;
    describe: () => Promise<Record<string, unknown>>;
    stop: () => Promise<void>;
}

export interface IAppUnderTest {
    name: string;
    launch: (documentPath: string | null) => Promise<IAppSession>;
}
