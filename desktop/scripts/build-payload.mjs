#!/usr/bin/env node
// Build only the host's payload. Keep signing separate from compilation.
// Usage: node desktop/scripts/build-payload.mjs --bin NEW_DIR [--fast] [--identity rehearsal --version V]
// --drill builds EVB Viewer against the private feed (docs/release-channels.md).
// With --fast (or EVB_FAST_PAYLOAD=1) builds with LTO=off, CGU=16, opt-level=2
// for fast local/BGK real-input probes while leaving default release builds untouched.
import { spawn } from 'node:child_process';
import { copyFileSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { hostPackagePlan, reserveOutput } from './package-plan.mjs';

const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const root = path.dirname(desktop);
const { values } = parseArgs({
    options: {
        bin: { type: 'string' },
        part: { type: 'string' },
        fast: { type: 'boolean', default: false },
        identity: { type: 'string' },
        version: { type: 'string' },
        unsigned: { type: 'boolean', default: false },
        drill: { type: 'boolean', default: false },
    },
});
if (!values.bin) {
    throw new Error('Expected --bin NEW_DIR');
}
const fastProfile = values.fast || process.env.EVB_FAST_PAYLOAD === '1';
const bin = path.resolve(values.bin);
const plan = hostPackagePlan(values);
const { distribution, rehearsal, windowsPublisher, macTeam } = plan.expected;
if (rehearsal && (!process.env.EVB_REHEARSAL_ORIGIN || !process.env.EVB_REHEARSAL_CA_DER)) {
    throw new Error('Start the private update feed before building its clients');
}
if (values.part !== undefined && (plan.platform !== 'darwin' || plan.identity !== 'stable' || !['app', 'engine'].includes(values.part))) {
    throw new Error('Only Mac Stable builds have separate payload parts');
}
reserveOutput(bin);
const win = plan.platform === 'win32';
const baseEnv = { ...process.env };
if (fastProfile) {
    process.stderr.write(
        'WARNING: build-payload.mjs --fast uses LTO=off, CGU=16, opt-level=2, incremental=true; valid for behaviour checks only, NOT for performance measurements (G08/G09/M25).\n',
    );
    baseEnv.CARGO_PROFILE_RELEASE_LTO = 'off';
    baseEnv.CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16';
    baseEnv.CARGO_PROFILE_RELEASE_OPT_LEVEL = '2';
}
// The channel, version and signer pins belong to the selected target. Do
// not inherit other lanes' build pins, even on a reused local builder.
delete baseEnv.EVB_APP_VERSION;
delete baseEnv.EVB_APP_DISTRIBUTION;
delete baseEnv.EVB_MACOS_DEVELOPER_TEAM_ID;
delete baseEnv.EVB_WINDOWS_UPDATER_PUBLISHER;
// A rehearsal is no release: its crashes must not reach the project.
if (rehearsal) {
    delete baseEnv.SENTRY_DESKTOP_DSN;
}

// Overlap native/ (evb-engine) and desktop/ (evb-viewer-next) compilation so
// their long single-threaded CGU=1 thin-LTO and link phases run concurrently
// on separate cores while keeping total Cargo job parallelism bounded.
const splitJobs =
    !values.part && !fastProfile && !baseEnv.CARGO_BUILD_JOBS ? String(Math.max(2, Math.ceil(availableParallelism() / 2))) : undefined;
const nativeEnv = { ...baseEnv, ...(splitJobs ? { CARGO_BUILD_JOBS: splitJobs } : {}) };
const desktopEnv = { ...baseEnv, ...(splitJobs ? { CARGO_BUILD_JOBS: splitJobs } : {}) };
if (distribution !== 'next') {
    desktopEnv.EVB_APP_VERSION = plan.version;
    desktopEnv.EVB_APP_DISTRIBUTION = distribution;
}
if (macTeam) {
    desktopEnv.EVB_MACOS_DEVELOPER_TEAM_ID = macTeam;
}
if (windowsPublisher) {
    desktopEnv.EVB_WINDOWS_UPDATER_PUBLISHER = windowsPublisher;
}
const target = path.resolve(desktop, desktopEnv.CARGO_TARGET_DIR || 'target');
if (fastProfile) {
    // Scope incremental codegen to the evb-desktop build so evb-engine keeps
    // reusing its cached release artifact without invalidating its build-id.
    desktopEnv.CARGO_PROFILE_RELEASE_INCREMENTAL = 'true';
}

/** @type {Set<import('node:child_process').ChildProcess>} */
const activeChildren = new Set();

/** @param {string} cmd @param {string[]} args @param {string} cwd @param {NodeJS.ProcessEnv} env */
function runAsync(cmd, args, cwd, env) {
    return new Promise((resolve, reject) => {
        const child = spawn(cmd, args, { cwd, env, stdio: 'inherit', windowsHide: true });
        activeChildren.add(child);
        child.once('error', (error) => {
            activeChildren.delete(child);
            reject(error);
        });
        child.once('close', (code, signal) => {
            activeChildren.delete(child);
            if (code === 0) {
                resolve(undefined);
                return;
            }
            reject(new Error(`${cmd} ${args.join(' ')} exited with ${code ?? signal ?? 'unknown'}`));
        });
    });
}

const copy = (from, name) => copyFileSync(path.join(from, name), path.join(bin, name));
const tool = (family, name) => copy(path.join(root, '.tmp', family, plan.platform + '-' + plan.arch, 'bin'), name);

async function buildNativeTools() {
    await runAsync(
        process.execPath,
        ['scripts/build-native-tool.mjs', 'evb-engine', ...(win ? ['windows-job-launcher'] : [])],
        root,
        nativeEnv,
    );
    tool('evb-engine', 'evb-engine' + plan.extension);
    if (win) {
        tool('windows-job-launcher', 'evb-windows-job-launcher.exe');
        copy(path.join(process.env.SystemRoot, 'System32'), 'vcruntime140.dll');
    }
    if (plan.platform === 'darwin') {
        await runAsync('bash', ['scripts/build-macos-pdf-print-dialog.sh'], root, nativeEnv);
        tool('pdf-print-dialog', 'pdf-print-dialog');
    }
}

async function buildDesktopBinaries() {
    const updaterBinaries = [plan.helper, plan.legacyLauncher].filter(Boolean);
    try {
        await runAsync('cargo', ['fetch', '--locked', '--offline'], desktop, desktopEnv);
    } catch {
        await runAsync('cargo', ['fetch', '--locked'], desktop, desktopEnv);
    }
    await runAsync(
        'cargo',
        [
            'build',
            '--locked',
            '--offline',
            '--release',
            '--target-dir',
            target,
            '--package',
            'evb-desktop',
            '--bin',
            'evb-viewer-next',
            ...(updaterBinaries.length ? ['--package', 'evb-updater'] : []),
            ...updaterBinaries.flatMap((name) => ['--bin', name]),
            ...(rehearsal ? ['--features', 'evb-desktop/rehearsal-feed'] : []),
        ],
        desktop,
        desktopEnv,
    );
    for (const name of ['evb-viewer-next', ...updaterBinaries]) {
        copy(path.join(target, 'release'), name + plan.extension);
    }
}

try {
    await Promise.all([values.part !== 'app' && buildNativeTools(), values.part !== 'engine' && buildDesktopBinaries()]);
} catch (error) {
    for (const child of activeChildren) {
        child.kill('SIGTERM');
    }
    throw error;
}
