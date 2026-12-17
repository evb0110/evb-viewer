import { BrowserLogger } from '@app/utils/browserLogger';
import { PDF_RENDER_TRACE_VERSION, type IPdfRenderTraceEntry } from '@contracts/pdfDiagnostics';

const PDF_RENDER_TRACE_SECTION = 'pdf-render-trace';
export const PDF_RENDER_TRACE_BUFFER_LIMIT = 20_000;
const PDF_RENDER_TRACE_TRIM_WATERMARK = PDF_RENDER_TRACE_BUFFER_LIMIT + 1_000;

type TPdfRenderTracePayload = Record<string, unknown> | (() => Record<string, unknown>);

type TPdfRenderTraceWindow = Window & {
    __pdfRenderTrace?: boolean;
    __pdfRenderTraceConsole?: boolean;
    __pdfRenderTraceBuffer?: IPdfRenderTraceEntry[];
    __getPdfRenderTrace?: () => IPdfRenderTraceEntry[];
    __clearPdfRenderTrace?: () => void;
};

function resolvePayload(payload: TPdfRenderTracePayload | undefined) {
    if (!payload) {
        return {};
    }

    return typeof payload === 'function' ? payload() : payload;
}

export function isPdfRenderTraceEnabled() {
    if (typeof window === 'undefined') {
        return false;
    }

    return (window as TPdfRenderTraceWindow).__pdfRenderTrace === true;
}

function isPdfRenderTraceConsoleEnabled() {
    if (typeof window === 'undefined') {
        return false;
    }

    return (window as TPdfRenderTraceWindow).__pdfRenderTraceConsole === true;
}

function getTraceWindow() {
    if (typeof window === 'undefined') {
        return null;
    }

    const traceWindow = window as TPdfRenderTraceWindow;
    traceWindow.__pdfRenderTraceBuffer ??= [];
    traceWindow.__getPdfRenderTrace ??= () => {
        const buffer = traceWindow.__pdfRenderTraceBuffer ?? [];
        return buffer.length > PDF_RENDER_TRACE_BUFFER_LIMIT ? buffer.slice(buffer.length - PDF_RENDER_TRACE_BUFFER_LIMIT) : [...buffer];
    };
    traceWindow.__clearPdfRenderTrace ??= () => {
        traceWindow.__pdfRenderTraceBuffer = [];
    };
    return traceWindow;
}

function pushTraceEntry(entry: IPdfRenderTraceEntry) {
    const traceWindow = getTraceWindow();
    if (!traceWindow) {
        return;
    }

    const buffer = traceWindow.__pdfRenderTraceBuffer ?? [];
    buffer.push(entry);
    if (buffer.length > PDF_RENDER_TRACE_TRIM_WATERMARK) {
        traceWindow.__pdfRenderTraceBuffer = buffer.slice(buffer.length - PDF_RENDER_TRACE_BUFFER_LIMIT);
        return;
    }
    traceWindow.__pdfRenderTraceBuffer = buffer;
}

export function logPdfRenderTrace(event: string, payload?: TPdfRenderTracePayload) {
    if (!isPdfRenderTraceEnabled()) {
        return;
    }

    const tracePayload = {
        traceVersion: PDF_RENDER_TRACE_VERSION,
        traceAtMs: typeof performance === 'undefined' ? Date.now() : performance.now(),
        ...resolvePayload(payload),
    };

    pushTraceEntry({
        event,
        payload: tracePayload,
    });

    if (!isPdfRenderTraceConsoleEnabled()) {
        return;
    }

    BrowserLogger.warn(PDF_RENDER_TRACE_SECTION, event, tracePayload);
}
