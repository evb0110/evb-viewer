import type { TQpdfCommand } from '@contracts/qpdfCommand';
import type { TScanCleanupRunQpdfOptions } from '@evb/scan-cleanup/core/types';
import { runDesktopQpdfWasm } from '@electron/native-tools/qpdfWasmWorkerClient';
import type { IJobBrokerRunContext } from '@electron/resources/jobBroker';

/** Scan Cleanup's qpdf port on Desktop: the named command runs in the qpdf WASM worker at `qpdfBinary`. */
export function runScanCleanupQpdf(
    qpdfBinary: string,
    command: TQpdfCommand,
    { log, ...options }: TScanCleanupRunQpdfOptions & { brokerRun?: IJobBrokerRunContext } = {},
) {
    return runDesktopQpdfWasm(command, { ...options, wasmPath: qpdfBinary });
}
