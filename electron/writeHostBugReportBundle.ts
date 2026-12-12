import { mkdir, mkdtemp, readdir, rename, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { app, type BrowserWindow } from 'electron';
import { buildQpdfRewriteReplayReceipt, REPLAY_RECEIPT_FILE_NAME, type TReplayReceipt } from '@contracts/diagnostics/replayReceipt';
import { projectViewerBugReport, type ISafeViewerBugReport } from '@contracts/diagnostics/viewerBugReport';
import type { IHostBugReportBundle, IHostBugReportWriteResult } from '@contracts/hostPlatformFeature';
import { readDesktopQpdfEngineAdmission } from '@electron/native-tools/qpdfWasmWorkerClient';
import { isErrnoException } from '@contracts/runtimeGuards';
import { createLogger } from '@electron/utils/createLogger';
import { runtimeConfig } from '@electron/runtimeConfig';
import { readQpdfArtifactDigests } from '@node-runtime/qpdfReplayReceipt';
import { wasmJobTelemetryRing } from '@wasm-runtime/wasmJobTelemetry';

const logger = createLogger('bug-report');
const BUG_REPORT_ROOT_DIRECTORY = 'bug-reports';
const REPORT_FILE_NAME = 'report.json';
const BUG_REPORT_RETAINED_BUNDLES = 20;
/** A bundle this writer publishes: an ISO timestamp with safe colons, and a suffix when one already took that name. */
const BUNDLE_DIRECTORY_PATTERN = /^\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}\.\d{3}Z(?:-\d{1,2})?$/u;
/** Exports that land in the same millisecond each publish under their own name, up to this many. */
const MAX_PUBLISH_ATTEMPTS = 16;
const STAGE_PREFIX = '.stage-';
const GIT_SHA_PATTERN = /^[0-9a-f]{7,64}$/u;
const PRIVATE_DIRECTORY_MODE = 0o700;
const PRIVATE_FILE_MODE = 0o600;

const REFUSED: IHostBugReportWriteResult = {
    directoryName: '',
    screenshotWritten: false,
    written: false,
};

function buildBundleDirectoryName(now: Date, attempt: number) {
    const base = now.toISOString().replaceAll(':', '-');
    return attempt === 0 ? base : `${base}-${attempt + 1}`;
}

/**
 * The build the report came from. The electron build records its commit only
 * when the tree was clean, so a missing sha is itself the dirty flag.
 */
function describeBuild() {
    const gitSha = runtimeConfig.buildGitSha;
    const valid = GIT_SHA_PATTERN.test(gitSha);
    return {
        appVersion: app.getVersion(),
        dirty: !valid,
        gitSha: valid ? gitSha : null,
    };
}

/**
 * The replay receipt for the newest desktop qpdf refusal this process
 * recorded, or null. It names the registered synthetic reproducer and the
 * engine that was actually admitted, verified against the release pins; it
 * carries nothing from the job itself.
 */
async function selectReplayReceipt(): Promise<TReplayReceipt | null> {
    const refused = wasmJobTelemetryRing
        .snapshot()
        .some((record) => record.engine === 'qpdf' && record.host === 'desktop' && record.outcome === 'native-error');
    const admission = readDesktopQpdfEngineAdmission();
    if (!refused || admission === null) {
        return null;
    }
    const { wasmSha256, glueSha256 } = await readQpdfArtifactDigests(admission.wasmPath);
    return buildQpdfRewriteReplayReceipt({
        wasmSha256,
        glueSha256,
        mode: admission.mode,
        threads: admission.threads,
    });
}

/** The errno code only: an fs error message carries the profile path. */
function readErrorCode(error: unknown) {
    return isErrnoException(error) && typeof error.code === 'string' ? error.code : 'unknown';
}

function isNameTaken(error: unknown) {
    const code = readErrorCode(error);
    // A non-empty directory already has the name; Windows answers EPERM or EACCES.
    return code === 'EEXIST' || code === 'ENOTEMPTY' || code === 'EPERM' || code === 'EACCES';
}

/** Renames the stage into place under the first free bundle name on the same root. */
async function publishStage(root: string, stage: string, now: Date) {
    for (let attempt = 0; attempt < MAX_PUBLISH_ATTEMPTS; attempt += 1) {
        const directoryName = buildBundleDirectoryName(now, attempt);
        try {
            await rename(stage, join(root, directoryName));
            return directoryName;
        } catch (error) {
            if (!isNameTaken(error) || attempt === MAX_PUBLISH_ATTEMPTS - 1) {
                throw error;
            }
        }
    }
    throw new Error('Bug report bundle has no free name');
}

/**
 * Keeps the newest bundles and removes the rest. The names are ISO timestamps,
 * so sorting them lexicographically sorts them by time. Only names this writer
 * could have produced are removed, so anything a person left in the directory
 * stays where they put it.
 */
async function pruneOlderBundles(root: string) {
    const entries = await readdir(root, { withFileTypes: true });
    const bundles = entries
        .filter((entry) => entry.isDirectory() && BUNDLE_DIRECTORY_PATTERN.test(entry.name))
        .map((entry) => entry.name)
        .sort();
    for (const name of bundles.slice(0, Math.max(0, bundles.length - BUG_REPORT_RETAINED_BUNDLES))) {
        await rm(join(root, name), {
            force: true,
            recursive: true,
        });
    }
}

async function writeStage(root: string, report: ISafeViewerBugReport, receipt: TReplayReceipt | null) {
    const stage = await mkdtemp(join(root, STAGE_PREFIX));
    try {
        await writeFile(join(stage, REPORT_FILE_NAME), `${JSON.stringify(report, null, 2)}\n`, {
            encoding: 'utf-8',
            flag: 'wx',
            mode: PRIVATE_FILE_MODE,
        });
        if (receipt !== null) {
            await writeFile(join(stage, REPLAY_RECEIPT_FILE_NAME), `${JSON.stringify(receipt, null, 2)}\n`, {
                encoding: 'utf-8',
                flag: 'wx',
                mode: PRIVATE_FILE_MODE,
            });
        }
        return stage;
    } catch (error) {
        await rm(stage, { force: true, recursive: true });
        throw error;
    }
}

/**
 * Writes a development bug report next to the app profile.
 *
 * The renderer supplies only the report text. This process rebuilds it from
 * a typed projection, so no renderer string, path or content reaches the
 * disk, and refuses a malformed report before touching the filesystem. The
 * timestamp and directory are chosen here, the bundle is staged privately and
 * published by one rename, and no screenshot is taken: pixels can show
 * everything the JSON boundary removes. A packaged build refuses the call
 * outright because the feature exists for development sessions. Nothing here
 * uses the network.
 */
export async function writeHostBugReportBundle(
    window: BrowserWindow | null,
    bundle: IHostBugReportBundle,
): Promise<IHostBugReportWriteResult> {
    if (app.isPackaged) {
        return REFUSED;
    }
    if (!window || window.isDestroyed()) {
        return REFUSED;
    }
    const report = projectViewerBugReport(bundle.reportJson, describeBuild());
    if (report === null) {
        logger.warn('Bug report refused: the renderer report is not a well-formed v2 report');
        return REFUSED;
    }

    const now = new Date();
    const root = join(app.getPath('userData'), BUG_REPORT_ROOT_DIRECTORY);
    let directoryName: string;
    try {
        const receipt = await selectReplayReceipt();
        await mkdir(root, { mode: PRIVATE_DIRECTORY_MODE, recursive: true });
        const stage = await writeStage(root, report, receipt);
        try {
            directoryName = await publishStage(root, stage, now);
        } catch (error) {
            await rm(stage, { force: true, recursive: true });
            throw error;
        }
    } catch (error) {
        logger.warn('Bug report write failed', { code: readErrorCode(error) });
        return REFUSED;
    }

    try {
        await pruneOlderBundles(root);
    } catch (error) {
        // Retention is housekeeping. A bundle that is already on disk stays
        // reportable even when the old ones cannot be removed.
        logger.warn('Bug report retention failed', { code: readErrorCode(error) });
    }

    logger.info('Wrote bug report bundle', { directoryName });
    return {
        directoryName,
        screenshotWritten: false,
        written: true,
    };
}
