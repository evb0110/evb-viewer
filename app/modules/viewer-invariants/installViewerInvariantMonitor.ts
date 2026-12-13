import type { IHostBugReportWriteResult } from '@contracts/hostPlatformFeature';
import { resolveRendererAppVersion } from '@app/utils/appVersion';
import { BrowserLogger } from '@app/utils/browserLogger';
import { captureViewerBugReport } from '@app/modules/viewer-invariants/captureViewerBugReport';
import { checkViewerInvariants, resetViewerInvariantMemory } from '@app/modules/viewer-invariants/checkViewerInvariants';
import { disposeViewerActionLog, installViewerActionLog, readViewerUserActions } from '@app/modules/viewer-invariants/viewerActionLog';
import { disposeViewerDiagnosticLog } from '@app/modules/viewer-invariants/viewerDiagnosticLog';
import {
    waitForViewerSettled,
    type IViewerSettleOptions,
    type IViewerSettleOutcome,
} from '@app/modules/viewer-invariants/waitForViewerSettled';
import type {
    IViewerInvariantOptions,
    IViewerInvariantReport,
    IViewerInvariantUnresolved,
    IViewerInvariantViolation,
} from '@app/modules/viewer-invariants/viewerInvariantTypes';

/** One check per settled state at most, so ordinary use stays unaffected. */
const CHECK_THROTTLE_MS = 1_000;
const MAX_RETAINED_VIOLATIONS = 40;
const SETTLE_POLL_TIMEOUT_MS = 4_000;
const BUG_REPORT_SHORTCUT_CODE = 'KeyB';

export interface IViewerInvariantCheckNowOptions extends IViewerInvariantOptions {
    /** When false, evaluates without buffering violations or updating throttle state. Default true. */
    retain?: boolean;
}

export interface IViewerInvariantMonitorHandle {
    captureBugReport: () => Promise<void>;
    checkNow: (options?: IViewerInvariantCheckNowOptions) => IViewerInvariantReport;
    dispose: () => void;
    readUnresolved: () => readonly IViewerInvariantUnresolved[];
    readViolations: () => readonly IViewerInvariantViolation[];
    resetMemory: () => void;
    waitForSettled: (options?: Omit<IViewerSettleOptions, 'signal'>) => Promise<IViewerSettleOutcome>;
}

/** Shows the confirmation for a written bundle. */
export interface IViewerInvariantMonitorOptions {
    announceBugReport?: (result: IHostBugReportWriteResult) => void;
    appVersion?: string;
}

interface IViewerInvariantWindow extends Window {
    __evbViewerInvariants?: IViewerInvariantMonitorHandle;
}

let installed: IViewerInvariantMonitorHandle | null = null;

function isBugReportShortcut(event: KeyboardEvent) {
    return (
        !event.isComposing &&
        !event.repeat &&
        event.code === BUG_REPORT_SHORTCUT_CODE &&
        event.altKey &&
        event.metaKey !== event.ctrlKey &&
        !event.shiftKey
    );
}

/**
 * Watches ordinary development use: on every settled state it runs the
 * invariant checker once, keeps a bounded tail of what the user did and of
 * what broke, and logs one structured warning per violation. Nothing intrusive
 * appears on screen.
 */
export function installViewerInvariantMonitor(options: IViewerInvariantMonitorOptions = {}): IViewerInvariantMonitorHandle {
    if (installed) {
        return installed;
    }

    const violations: IViewerInvariantViolation[] = [];
    const unresolved: IViewerInvariantUnresolved[] = [];
    let lastCheckAt = 0;
    let activeCheckAbort: AbortController | null = null;
    const lifetime = new AbortController();

    installViewerActionLog();

    function retainViolations(report: IViewerInvariantReport) {
        for (const violation of report.violations) {
            violations.push(violation);
            BrowserLogger.warn('viewer-invariants', violation.message, {
                evidence: violation.evidence,
                id: violation.id,
                recentActions: readViewerUserActions().slice(-5),
            });
        }
        if (violations.length > MAX_RETAINED_VIOLATIONS) {
            violations.splice(0, violations.length - MAX_RETAINED_VIOLATIONS);
        }

        // An undecided rule cannot fail anything, so these are recorded and
        // reported at info level. They travel in the bug bundle unchanged.
        for (const observation of report.unresolved) {
            unresolved.push(observation);
            BrowserLogger.info('viewer-invariants', observation.question, {
                evidence: observation.evidence,
                id: observation.id,
            });
        }
        if (unresolved.length > MAX_RETAINED_VIOLATIONS) {
            unresolved.splice(0, unresolved.length - MAX_RETAINED_VIOLATIONS);
        }
    }

    function checkNow(checkOptions: IViewerInvariantCheckNowOptions = {}) {
        const { retain = true, ...invariantOptions } = checkOptions;
        const report = checkViewerInvariants(invariantOptions);
        if (retain) {
            retainViolations(report);
            lastCheckAt = Date.now();
        }
        return report;
    }

    async function checkWhenSettled() {
        if (lifetime.signal.aborted || activeCheckAbort !== null || Date.now() - lastCheckAt < CHECK_THROTTLE_MS) {
            return;
        }
        const checkAbort = new AbortController();
        activeCheckAbort = checkAbort;
        try {
            const outcome = await waitForViewerSettled({
                signal: AbortSignal.any([lifetime.signal, checkAbort.signal]),
                timeoutMs: SETTLE_POLL_TIMEOUT_MS,
            });
            if (lifetime.signal.aborted || checkAbort.signal.aborted || !outcome.settled) {
                // A monitor watching ordinary use cannot tell a slow render
                // from an idle user, so an unsettled sample is dropped here
                // rather than reported. A test declares its own settle bound.
                return;
            }
            checkNow({ settleFailure: null });
        } finally {
            if (activeCheckAbort === checkAbort) {
                activeCheckAbort = null;
            }
        }
    }

    async function captureBugReport() {
        try {
            const result = await captureViewerBugReport(resolveRendererAppVersion(options.appVersion));
            options.announceBugReport?.(result);
        } catch (error) {
            BrowserLogger.warn('viewer-invariants', 'Bug report capture failed', { error });
        }
    }

    const handleSettleTrigger = () => {
        void checkWhenSettled();
    };
    const handleKeydown = (event: KeyboardEvent) => {
        if (!isBugReportShortcut(event)) {
            return;
        }
        event.preventDefault();
        void captureBugReport();
    };

    window.addEventListener('keydown', handleKeydown, { capture: true });
    for (const type of ['pointerup', 'keyup', 'wheel'] as const) {
        window.addEventListener(type, handleSettleTrigger, {
            capture: true,
            passive: true,
        });
    }
    window.addEventListener('resize', handleSettleTrigger, { passive: true });

    const handle: IViewerInvariantMonitorHandle = {
        captureBugReport,
        checkNow,
        dispose: () => {
            activeCheckAbort?.abort();
            activeCheckAbort = null;
            lifetime.abort();
            window.removeEventListener('keydown', handleKeydown, { capture: true });
            for (const type of ['pointerup', 'keyup', 'wheel'] as const) {
                window.removeEventListener(type, handleSettleTrigger, { capture: true });
            }
            window.removeEventListener('resize', handleSettleTrigger);
            disposeViewerActionLog();
            disposeViewerDiagnosticLog();
            resetViewerInvariantMemory();
            const target = window as IViewerInvariantWindow;
            if (target.__evbViewerInvariants === handle) {
                delete target.__evbViewerInvariants;
            }
            installed = null;
        },
        readUnresolved: () => unresolved,
        readViolations: () => violations,
        resetMemory: () => {
            activeCheckAbort?.abort();
            activeCheckAbort = null;
            lastCheckAt = 0;
            violations.length = 0;
            unresolved.length = 0;
            resetViewerInvariantMemory();
        },
        waitForSettled: (settleOptions) =>
            waitForViewerSettled({
                ...settleOptions,
                signal: lifetime.signal,
            }),
    };

    // Installed next to `__evbTestApi` so automation reaches the same checker
    // the monitor runs, without a parallel implementation.
    (window as IViewerInvariantWindow).__evbViewerInvariants = handle;
    installed = handle;
    return handle;
}
