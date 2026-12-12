import type { TDesktopPageOpsRequest } from '@contracts/desktopPdfPageOps';
import { runDesktopPageOpsWasm } from '@electron/native-tools/pdfPageOpsWorkerClient';
import type { IJobBrokerRunContext } from '@electron/resources/jobBroker';
import { resolveNativePageOpsPath } from '@electron/features/page-ops/main/resolveNativePageOpsPath';
import { QPDF_TIMEOUT_MS } from '@electron/pdf/pdfPageCount';

export interface IPageStructureOptions {
    signal?: AbortSignal;
    cancelGroup?: string;
    brokerRun?: IJobBrokerRunContext;
}

/** A page-structure edit; selections are 1-based page numbers in output order. */
export type TPageStructureRequest = TDesktopPageOpsRequest<'deletePages' | 'extractPages' | 'reorderPages' | 'insertPages' | 'mergePages'>;

function requirePageOpsBinary() {
    const binary = resolveNativePageOpsPath();
    if (!binary) {
        throw new Error('Native page operations are unavailable');
    }
    return binary;
}

/**
 * Runs one page-structure edit in the native engine. It writes a fresh PDF
 * and publishes it at `outputPath` atomically, so `outputPath` may be the
 * input: a failure leaves it untouched.
 */
export async function runPageStructureCommand(request: TPageStructureRequest, options: IPageStructureOptions = {}) {
    await runDesktopPageOpsWasm(requirePageOpsBinary(), request, {
        timeoutMs: QPDF_TIMEOUT_MS,
        commandLabel: `pdf-page-ops(${request.kind})`,
        ...(options.signal ? { signal: options.signal } : {}),
        ...(options.cancelGroup ? { cancelGroup: options.cancelGroup } : {}),
        ...(options.brokerRun ? { brokerRun: options.brokerRun } : {}),
    });
}
