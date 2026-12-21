#!/usr/bin/env node
// Build only the host's payload. Keep signing separate from compilation.
// Usage: node desktop/scripts/build-payload.mjs --bin NEW_DIR [--fast] [--identity rehearsal --version V]
// With --fast (or EVB_FAST_PAYLOAD=1) builds with LTO=off, CGU=16, opt-level=2
// for fast local/BGK real-input probes while leaving default release builds untouched.
import { execFileSync } from 'node:child_process';
import { copyFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { hostPackagePlan, reserveOutput } from './package-plan.mjs';

const desktop = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const root = path.dirname(desktop);
const { values } = parseArgs({
    options: {
        bin: { type: 'string' },
        fast: { type: 'boolean', default: false },
        identity: { type: 'string' },
        version: { type: 'string' },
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
reserveOutput(bin);
const win = plan.platform === 'win32';
const env = { ...process.env };
if (fastProfile) {
    process.stderr.write(
        'WARNING: build-payload.mjs --fast uses LTO=off, CGU=16, opt-level=2, incremental=true; valid for behaviour checks only, NOT for performance measurements (G08/G09/M25).\n',
    );
    env.CARGO_PROFILE_RELEASE_LTO = 'off';
    env.CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16';
    env.CARGO_PROFILE_RELEASE_OPT_LEVEL = '2';
}
// The channel, version and signer pins belong to the selected target. Do
// not inherit other lanes' build pins, even on a reused local builder.
delete env.EVB_APP_VERSION;
delete env.EVB_APP_DISTRIBUTION;
delete env.EVB_MACOS_DEVELOPER_TEAM_ID;
delete env.EVB_WINDOWS_UPDATER_PUBLISHER;
const run = (cmd, args, cwd) => execFileSync(cmd, args, { cwd, env, stdio: 'inherit', windowsHide: true });
const copy = (from, name) => copyFileSync(path.join(from, name), path.join(bin, name));
const tool = (family, name) => copy(path.join(root, '.tmp', family, plan.platform + '-' + plan.arch, 'bin'), name);
run(process.execPath, ['scripts/build-native-tool.mjs', 'evb-engine', ...(win ? ['windows-job-launcher'] : [])], root);
tool('evb-engine', 'evb-engine' + plan.extension);
if (win) {
    tool('windows-job-launcher', 'evb-windows-job-launcher.exe');
    copy(path.join(process.env.SystemRoot, 'System32'), 'vcruntime140.dll');
}
if (plan.platform === 'darwin') {
    run('bash', ['scripts/build-macos-pdf-print-dialog.sh'], root);
    tool('pdf-print-dialog', 'pdf-print-dialog');
}
if (distribution !== 'next') {
    env.EVB_APP_VERSION = plan.version;
    env.EVB_APP_DISTRIBUTION = distribution;
}
if (macTeam) {
    env.EVB_MACOS_DEVELOPER_TEAM_ID = macTeam;
}
if (windowsPublisher) {
    env.EVB_WINDOWS_UPDATER_PUBLISHER = windowsPublisher;
}
const target = path.resolve(desktop, env.CARGO_TARGET_DIR || 'target');
if (fastProfile) {
    // Scope incremental codegen to the evb-desktop build so evb-engine keeps
    // reusing its cached release artifact without invalidating its build-id.
    env.CARGO_PROFILE_RELEASE_INCREMENTAL = 'true';
}
try {
    run('cargo', ['fetch', '--locked', '--offline'], desktop);
} catch {
    run('cargo', ['fetch', '--locked'], desktop);
}
run(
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
        ...(plan.helper ? ['--package', 'evb-updater', '--bin', plan.helper] : []),
        ...(rehearsal ? ['--features', 'evb-desktop/rehearsal-feed'] : []),
    ],
    desktop,
);
for (const name of ['evb-viewer-next', plan.helper].filter(Boolean)) {
    copy(path.join(target, 'release'), name + plan.extension);
}
