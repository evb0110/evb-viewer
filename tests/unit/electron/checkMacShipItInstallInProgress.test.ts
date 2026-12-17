import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
    checkMacShipItInstallInProgressSync,
    MAC_SHIPIT_INSTALL_GRACE_MS,
    parseMacShipItInstallRunning,
} from '@electron/updates/checkMacShipItInstallInProgress';

const tempDirs: string[] = [];

function makeTempUserDataDir() {
    const dir = mkdtempSync(join(tmpdir(), 'evb-shipit-check-'));
    tempDirs.push(dir);
    return dir;
}

afterEach(() => {
    while (tempDirs.length > 0) {
        const dir = tempDirs.pop();
        if (dir) {
            rmSync(dir, { recursive: true, force: true });
        }
    }
});

describe('parseMacShipItInstallRunning', () => {
    it('matches Squirrel ShipIt install commands from Squirrel.framework or ShipIt cache', () => {
        const frameworkPs = [
            '/sbin/launchd',
            '/Applications/EVB Viewer.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt com.evb.viewer.ShipIt /Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipItState.plist',
        ].join('\n');
        expect(parseMacShipItInstallRunning(frameworkPs)).toBe(true);

        const versionedFrameworkPs =
            '/Applications/EVB Viewer.app/Contents/Frameworks/Squirrel.framework/Versions/A/Resources/ShipIt com.evb.viewer.ShipIt /Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipItState.plist';
        expect(parseMacShipItInstallRunning(versionedFrameworkPs)).toBe(true);

        const cacheCopyPs =
            '/Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipIt com.evb.viewer.ShipIt /Users/example/Library/Caches/com.evb.viewer.ShipIt/ShipItState.plist';
        expect(parseMacShipItInstallRunning(cacheCopyPs)).toBe(true);
    });

    it('ignores launch-only ShipIt invocations, other apps, and shell commands', () => {
        const nonMatchingPs = [
            '/Applications/EVB Viewer.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt file:///Applications/EVB%20Viewer.app/',
            '/Applications/Other.app/Contents/Frameworks/Squirrel.framework/Resources/ShipIt com.other.app.ShipIt /Users/example/Library/Caches/com.other.app.ShipIt/ShipItState.plist',
            '/bin/zsh -c grep /ShipIt com.evb.viewer.ShipIt',
            'ShipIt com.evb.viewer.ShipIt',
        ].join('\n');
        expect(parseMacShipItInstallRunning(nonMatchingPs)).toBe(false);
    });
});

describe('checkMacShipItInstallInProgressSync', () => {
    it('yields startup when an older packaged macOS build starts while ShipIt is installing', () => {
        const userDataDir = makeTempUserDataDir();
        const markerPath = join(userDataDir, 'update-health.json');
        const originalMarker = JSON.stringify({
            version: 1,
            pendingVersion: '0.1.620-nightly.20261217.1',
            installRequestedAt: 1_000_000,
            startupAttempts: 0,
        });
        writeFileSync(markerPath, originalMarker, 'utf-8');

        const isShipItInstallRunning = vi.fn(() => true);
        const result = checkMacShipItInstallInProgressSync({
            userDataDir,
            currentVersion: '0.1.619',
            isPackaged: true,
            isAutomation: false,
            platform: 'darwin',
            nowMs: 1_044_000,
            isShipItInstallRunning,
        });

        expect(result).toEqual({
            pendingVersion: '0.1.620-nightly.20261217.1',
            currentVersion: '0.1.619',
            installRequestedAt: 1_000_000,
            elapsedMs: 44_000,
        });
        expect(isShipItInstallRunning).toHaveBeenCalledWith('com.evb.viewer');
        // Must not increment startupAttempts or modify update-health.json.
        expect(readFileSync(markerPath, 'utf-8')).toBe(originalMarker);
    });

    it('returns null without probing processes when already upgraded, expired, or non-macOS', () => {
        const userDataDir = makeTempUserDataDir();
        writeFileSync(
            join(userDataDir, 'update-health.json'),
            JSON.stringify({
                version: 1,
                pendingVersion: '0.1.620-nightly.20261217.1',
                installRequestedAt: 1_000_000,
                startupAttempts: 0,
            }),
            'utf-8',
        );
        const isShipItInstallRunning = vi.fn(() => true);

        // Already upgraded (the newly launched Nightly bundle)
        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: 'v0.1.620-nightly.20261217.1',
                isPackaged: true,
                isAutomation: false,
                platform: 'darwin',
                nowMs: 1_010_000,
                isShipItInstallRunning,
            }),
        ).toBeNull();

        // Expired past grace window
        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: true,
                isAutomation: false,
                platform: 'darwin',
                nowMs: 1_000_000 + MAC_SHIPIT_INSTALL_GRACE_MS,
                isShipItInstallRunning,
            }),
        ).toBeNull();

        // Clock skew (negative elapsed)
        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: true,
                isAutomation: false,
                platform: 'darwin',
                nowMs: 999_000,
                isShipItInstallRunning,
            }),
        ).toBeNull();

        // Non-macOS, unpackaged, or automation
        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: true,
                isAutomation: false,
                platform: 'win32',
                nowMs: 1_010_000,
                isShipItInstallRunning,
            }),
        ).toBeNull();
        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: false,
                isAutomation: false,
                platform: 'darwin',
                nowMs: 1_010_000,
                isShipItInstallRunning,
            }),
        ).toBeNull();
        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: true,
                isAutomation: true,
                platform: 'darwin',
                nowMs: 1_010_000,
                isShipItInstallRunning,
            }),
        ).toBeNull();

        expect(isShipItInstallRunning).not.toHaveBeenCalled();
    });

    it('returns null when ShipIt is no longer running so genuine failures are reported', () => {
        const userDataDir = makeTempUserDataDir();
        writeFileSync(
            join(userDataDir, 'update-health.json'),
            JSON.stringify({
                version: 1,
                pendingVersion: '0.1.620-nightly.20261217.1',
                installRequestedAt: 1_000_000,
                startupAttempts: 0,
            }),
            'utf-8',
        );

        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: true,
                isAutomation: false,
                platform: 'darwin',
                nowMs: 1_030_000,
                isShipItInstallRunning: () => false,
            }),
        ).toBeNull();
    });

    it('returns null when update-health.json is absent or malformed', () => {
        const userDataDir = makeTempUserDataDir();
        const isShipItInstallRunning = vi.fn(() => true);

        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: true,
                isAutomation: false,
                platform: 'darwin',
                nowMs: 1_010_000,
                isShipItInstallRunning,
            }),
        ).toBeNull();

        writeFileSync(join(userDataDir, 'update-health.json'), '{bad json', 'utf-8');
        expect(
            checkMacShipItInstallInProgressSync({
                userDataDir,
                currentVersion: '0.1.619',
                isPackaged: true,
                isAutomation: false,
                platform: 'darwin',
                nowMs: 1_010_000,
                isShipItInstallRunning,
            }),
        ).toBeNull();

        expect(isShipItInstallRunning).not.toHaveBeenCalled();
    });
});
