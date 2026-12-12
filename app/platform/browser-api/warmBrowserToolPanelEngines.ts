import {
    BROWSER_OCR_ENGINE_WASM_PATH,
    BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH,
    BROWSER_SCAN_CLEANUP_WASM_PATH,
    PDF_IMAGE_COMBINE_HOST_WASM_PATH,
    type TBrowserToolPanel,
} from '@app/platform/browser/browserToolWasmPaths';
import { hasPrecompiledWasmModule, resolveWasmUrl, retainSpeculativeWasmModule } from '@app/platform/browser/loadWasmWithDeadline';
import {
    BROWSER_PARKED_LANE_FLOOR_BYTES,
    browserHeavyWorkerAdmission,
    type IBrowserWeightedLaneLease,
    type TBrowserHeavyWorkerCategory,
} from '@app/platform/browser-api/browserWorkerAdmission';
import { prepareScanCleanupEngine } from '@app/platform/browser-api/scanCleanupEngineVariant';
import { scheduleIdleWork } from '@app/utils/scheduleIdleWork';
import { parsePrecompiledWasmModuleMessage } from '@contracts/precompiledWasmModule';

export const PANEL_PREWARM_WORKER_LIFETIME_MS = 4_500;
const MODULE_TTL_MS = 10_000;
const attempted = new Set<string>();

function panelForegroundCategory(panel: TBrowserToolPanel): TBrowserHeavyWorkerCategory {
    switch (panel) {
        case 'ocr':
            return 'ocr';
        case 'optimize':
            return 'pdf-image-combine';
        case 'scan-cleanup':
            return 'scan-cleanup';
    }
}

async function panelWasmPath(panel: TBrowserToolPanel) {
    switch (panel) {
        case 'ocr':
            return BROWSER_OCR_ENGINE_WASM_PATH;
        case 'optimize':
            return PDF_IMAGE_COMBINE_HOST_WASM_PATH;
        case 'scan-cleanup':
            return (await prepareScanCleanupEngine()) ? BROWSER_SCAN_CLEANUP_THREADS_WASM_PATH : BROWSER_SCAN_CLEANUP_WASM_PATH;
    }
}

/** One opportunistic attempt per revisioned URL, even when the transfer is interrupted. */
export function warmBrowserToolPanelEngines(panel: TBrowserToolPanel, signal: AbortSignal) {
    if (signal.aborted || document.hidden) {
        return;
    }

    let finished = false;
    let worker: Worker | undefined;
    let lease: IBrowserWeightedLaneLease | null = null;
    let dropModule: (() => void) | null = null;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    let cancelIdle: (() => void) | undefined;

    function terminateWorker() {
        clearTimeout(timeout);
        const running = worker;
        worker = undefined;
        running?.terminate();
    }

    function finish() {
        if (finished) {
            return;
        }
        finished = true;
        window.cancelAnimationFrame(frame);
        cancelIdle?.();
        signal.removeEventListener('abort', finish);
        document.removeEventListener('visibilitychange', visibilityChanged);
        window.removeEventListener('pagehide', finish);
        terminateWorker();
        dropModule?.();
        lease?.release();
    }

    function visibilityChanged() {
        if (document.hidden) {
            finish();
        }
    }

    async function start() {
        const path = resolveWasmUrl(await panelWasmPath(panel));
        if (
            finished ||
            attempted.has(path) ||
            hasPrecompiledWasmModule(path) ||
            browserHeavyWorkerAdmission.snapshot().activeByCategory[panelForegroundCategory(panel)] > 0
        ) {
            finish();
            return;
        }
        lease = browserHeavyWorkerAdmission.tryAcquirePanelPrewarm(finish);
        if (!lease) {
            finish();
            return;
        }

        attempted.add(path);
        const compiler = new Worker(new URL('./browserToolPanelCompile.worker.ts', import.meta.url), { type: 'module' });
        worker = compiler;
        compiler.addEventListener('error', finish);
        compiler.addEventListener('messageerror', finish);
        compiler.addEventListener('message', (event: MessageEvent<unknown>) => {
            if (worker !== compiler) {
                return;
            }
            terminateWorker();
            const result = parsePrecompiledWasmModuleMessage(event.data);
            if (result?.path !== path || !result.digest || !/^[0-9a-f]{64}$/u.test(result.digest)) {
                finish();
                return;
            }
            dropModule = retainSpeculativeWasmModule(path, result, Date.now() + MODULE_TTL_MS, finish);
            if (!dropModule) {
                finish();
                return;
            }
            timeout = setTimeout(finish, MODULE_TTL_MS);
            lease?.park(BROWSER_PARKED_LANE_FLOOR_BYTES, finish);
        });
        timeout = setTimeout(finish, PANEL_PREWARM_WORKER_LIFETIME_MS);
        compiler.postMessage(path);
    }

    // The first animation frame paints the open transition before we ask for idle time.
    let frame = window.requestAnimationFrame(() => {
        frame = window.requestAnimationFrame(() => {
            cancelIdle = scheduleIdleWork(() => start().catch(finish), { timeoutMs: 1_000 });
        });
    });
    signal.addEventListener('abort', finish, { once: true });
    document.addEventListener('visibilitychange', visibilityChanged);
    window.addEventListener('pagehide', finish, { once: true });
}
