import { getHostCapability } from '@app/utils/getHostCapability';
import { buildViewerBugReport } from '@app/modules/viewer-invariants/buildViewerBugReport';

/**
 * Writes the bundle through the host capability. The main process owns the
 * timestamp and the directory and rebuilds the report from a typed
 * projection, so this side sends the report text and nothing else.
 *
 * Building the report is a pure DOM read and lives apart from this write, so
 * what a bundle may contain can be judged without the platform API.
 */
export async function captureViewerBugReport(appVersion: string) {
    const report = buildViewerBugReport(appVersion);
    return getHostCapability().writeBugReportBundle({
        reportJson: JSON.stringify(report, null, 2),
    });
}
