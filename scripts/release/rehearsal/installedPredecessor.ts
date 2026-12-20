/** Only the restored, unsigned JS bundle is modified. Keep the private
 * endpoints outside the checkout, including after an interrupted build. */
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { cp, mkdir, symlink } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { join, resolve } from 'node:path';
import { nativeInstallerNames, type INativeTarget } from '../nativeArtifacts';
import { requireSigningRunner } from './hostedRunner';
import { fingerprint } from './installedProfile';
import { rewriteDistElectron, verifyPackagedAsar } from './predecessorFeedConfig.mjs';

const builder = createRequire(import.meta.url).resolve('electron-builder/cli.js');
const platforms = {
    darwin: { os: 'macOS', flag: '--mac' },
    win32: { os: 'Windows', flag: '--win' },
    linux: { os: 'Linux', flag: '--linux' },
} as const satisfies Readonly<Record<INativeTarget['platform'], { readonly os: string; readonly flag: string }>>;

function unpackedAsar(target: INativeTarget) {
    if (target.platform === 'darwin') {
        return join('mac-arm64', 'EVB Viewer.app', 'Contents', 'Resources', 'app.asar');
    }
    const platform = target.platform === 'win32' ? 'win' : 'linux';
    const suffix = target.arch === 'x64' ? '' : '-' + target.arch;
    return join(platform + suffix + '-unpacked', 'resources', 'app.asar');
}

export async function stagePredecessor(directory: string, origin: string) {
    const project = join(directory, 'predecessor');
    await mkdir(project);
    // Use the shipping configuration, native build receipts, hooks, icons
    // and installer scripts. Only the disposable project can see this ASAR.
    for (const entry of ['package.json', 'electron-builder.yml', 'dist-electron', 'nuxt-output/public', 'resources', 'build', 'scripts']) {
        await cp(entry, join(project, entry), { recursive: true });
    }
    // afterPack verifies the staged native tools, WASM receipt, public
    // binaries and browser asset map against the producer's exact inputs.
    for (const entry of ['node_modules', 'packages', 'app', 'public', '.tmp']) {
        await symlink(resolve(entry), join(project, entry), 'junction');
    }
    const delta = rewriteDistElectron({ dist: join(project, 'dist-electron'), origin });
    return { project, delta };
}

export async function packagePredecessor(
    target: INativeTarget,
    directory: string,
    version: string,
    origin: string,
    signing: NodeJS.ProcessEnv,
) {
    const platform = platforms[target.platform];
    requireSigningRunner(process.env, platform.os, 'rehearsal');
    assert.match(version, /^0\.0\.1-nightly\.\d{8}\.1$/u);
    assert.equal(target.platform, process.platform);
    assert.equal(target.arch, process.arch);
    if (target.platform === 'darwin') {
        assert.ok(
            signing.CSC_LINK && signing.CSC_KEY_PASSWORD && signing.APPLE_API_KEY && signing.APPLE_API_KEY_ID && signing.APPLE_API_ISSUER,
        );
    }
    if (target.platform === 'win32' && process.env.EVB_WINDOWS_UPDATER_PUBLISHER) {
        assert.ok(signing.WIN_CSC_LINK && signing.WIN_CSC_KEY_PASSWORD);
    }
    const { project, delta } = await stagePredecessor(directory, origin);
    const args = [builder, '--publish', 'never', platform.flag, '--' + target.arch, '-c.extraMetadata.version=' + version];
    if (process.env.EVB_ELECTRON_CACHE_DIR) {
        args.push('-c.electronDownload.cache=' + process.env.EVB_ELECTRON_CACHE_DIR);
    }
    console.log('Packaging private Electron', version, target);
    const child = spawn(process.execPath, args, {
        cwd: project,
        env: { ...process.env, ...signing },
        // Builder diagnostics can contain certificate arguments.
        stdio: target.platform === 'linux' ? 'inherit' : 'ignore',
        windowsHide: true,
    });
    const [status, signal] = await once(child, 'close');
    assert.equal(status, 0, 'Predecessor packaging failed (' + String(status ?? signal) + ')');
    const out = join(project, 'release');
    if (target.platform === 'darwin') {
        const notary = spawn(process.execPath, ['scripts/release/notarize-macos-dmgs.mjs', out], {
            env: { ...process.env, ...signing },
            stdio: 'ignore',
        });
        const [code] = await once(notary, 'close');
        assert.equal(code, 0, 'Failed to sign and notarize the predecessor disk image');
    }
    const asar = join(out, unpackedAsar(target));
    const checked = await verifyPackagedAsar({ asar, delta });
    assert.deepEqual(checked.problems, []);
    const installer = join(out, nativeInstallerNames(target, version).primary);
    const receipt = { version, asar: await fingerprint(asar), installerSha256: await fingerprint(installer) };
    const changes = delta.files.map(({ file, before, after, replacements }) => ({
        file,
        before,
        after,
        endpoints: replacements.map(({ key }) => key),
    }));
    console.log(JSON.stringify({ predecessor: receipt, changes }));
    return { ...receipt, installer };
}
