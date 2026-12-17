import { execFileSync } from 'node:child_process';
import { readPendingUpdateMarkerSync, type TUpdateHealthMarker } from '@electron/updateHealthMarker';
import { normalizeVersion } from '@electron/updates/versionCompare';

export const MAC_BUNDLE_IDENTIFIER = 'com.evb.viewer';
export const MAC_SHIPIT_INSTALL_GRACE_MS = 5 * 60 * 1000;
const PS_TIMEOUT_MS = 1_500;

export interface IMacShipItInstallInProgress {
    pendingVersion: string;
    currentVersion: string;
    installRequestedAt: number;
    elapsedMs: number;
}

export interface ICheckMacShipItInstallOptions {
    userDataDir: string;
    currentVersion: string;
    isPackaged: boolean;
    isAutomation: boolean;
    platform?: NodeJS.Platform;
    bundleId?: string;
    nowMs?: number;
    graceMs?: number;
    readMarkerSync?: (userDataDir: string) => TUpdateHealthMarker | null;
    isShipItInstallRunning?: (bundleId: string) => boolean;
}

/**
 * Matches an active Squirrel.Mac ShipIt install process (`<ShipIt> <bundleId>.ShipIt <ShipItState.plist>`),
 * ignoring relaunch-only ShipIt invocations (`<ShipIt> file:///...`), other apps' ShipIt jobs,
 * and arbitrary shell commands that mention `ShipIt`.
 */
export function parseMacShipItInstallRunning(psOutput: string, bundleId = MAC_BUNDLE_IDENTIFIER): boolean {
    const jobLabel = `${bundleId}.ShipIt`;
    for (const rawLine of psOutput.split(/\r?\n/u)) {
        const line = rawLine.trim();
        if (!line.startsWith('/')) {
            continue;
        }
        const match = /^(\/[^\r\n]*)\/ShipIt\s+(.+)$/u.exec(line);
        if (!match) {
            continue;
        }
        const executableDir = match[1] ?? '';
        const args = match[2] ?? '';
        const isSquirrelBinary =
            executableDir.includes('/Squirrel.framework/') ||
            executableDir.endsWith(`/${jobLabel}`) ||
            executableDir.includes(`/${jobLabel}/`);
        if (!isSquirrelBinary) {
            continue;
        }
        if (args.startsWith(`${jobLabel} `) || args === jobLabel) {
            return true;
        }
    }
    return false;
}

export function readMacShipItInstallRunningSync(bundleId = MAC_BUNDLE_IDENTIFIER): boolean {
    try {
        const output = execFileSync('/bin/ps', ['-axo', 'command='], {
            encoding: 'utf-8',
            timeout: PS_TIMEOUT_MS,
            stdio: ['ignore', 'pipe', 'ignore'],
        });
        return parseMacShipItInstallRunning(output, bundleId);
    } catch {
        return false;
    }
}

/**
 * Returns pending install details when an un-upgraded macOS app bundle is launched
 * while Squirrel.Mac `ShipIt` is still actively swapping the bundle in the background.
 * Exiting immediately prevents `ShipIt` from aborting with `SQRLInstallerErrorDomain Code=-9`
 * ("App Still Running Error") and avoids recording a false startup failure.
 */
export function checkMacShipItInstallInProgressSync(options: ICheckMacShipItInstallOptions): IMacShipItInstallInProgress | null {
    const platform = options.platform ?? process.platform;
    if (platform !== 'darwin' || !options.isPackaged || options.isAutomation) {
        return null;
    }

    const readMarker = options.readMarkerSync ?? readPendingUpdateMarkerSync;
    const marker = readMarker(options.userDataDir);
    if (!marker) {
        return null;
    }

    const currentNormalized = normalizeVersion(options.currentVersion);
    const pendingNormalized = normalizeVersion(marker.pendingVersion);
    if (!pendingNormalized || pendingNormalized === currentNormalized) {
        return null;
    }

    const nowMs = options.nowMs ?? Date.now();
    const graceMs = options.graceMs ?? MAC_SHIPIT_INSTALL_GRACE_MS;
    const elapsedMs = nowMs - marker.installRequestedAt;
    if (!Number.isFinite(elapsedMs) || elapsedMs < 0 || elapsedMs >= graceMs) {
        return null;
    }

    const bundleId = options.bundleId ?? MAC_BUNDLE_IDENTIFIER;
    const isRunning = options.isShipItInstallRunning ?? readMacShipItInstallRunningSync;
    if (!isRunning(bundleId)) {
        return null;
    }

    return {
        pendingVersion: marker.pendingVersion,
        currentVersion: options.currentVersion,
        installRequestedAt: marker.installRequestedAt,
        elapsedMs,
    };
}
