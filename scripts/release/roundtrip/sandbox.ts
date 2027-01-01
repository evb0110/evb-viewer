import { lstat, mkdir, realpath } from 'node:fs/promises';
import { homedir } from 'node:os';
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';

export const REPO_ROOT = resolve(import.meta.dirname, '../../..');
export const NAMESPACE = 'roundtrip';
export const STORE = `profile/state/evb-viewer-${NAMESPACE}/document-store`;

export function isInside(parent: string, path: string) {
    const name = relative(parent, path);
    return isAbsolute(path) && name !== '' && name !== '..' && !name.startsWith(`..${sep}`) && !isAbsolute(name);
}

/** Only a new leaf below an actual scratch directory. Do not mkdir through a pre-existing symlink. */
export async function createWorkDir(path: string) {
    const root = resolve(path);
    // Fleet worktrees can themselves live under ~/.devkit. Inside a checkout, require its own scratch directory.
    const base = isInside(REPO_ROOT, root) ? REPO_ROOT : homedir();
    if (!isInside(join(base, '.devkit'), root) || (await realpath(base)) !== base) {
        throw new Error('Choose a fresh directory below the repository or home .devkit');
    }
    let current = base;
    for (const part of relative(base, dirname(root)).split(sep)) {
        current = join(current, part);
        try {
            await mkdir(current, { mode: 0o700 });
        } catch (error) {
            if (!(error instanceof Error && 'code' in error && error.code === 'EEXIST' && (await lstat(current)).isDirectory())) {
                throw error;
            }
        }
    }
    await mkdir(root, { mode: 0o700 });
    return root;
}

export function sandboxAt(root: string) {
    return {
        root,
        userData: join(root, 'profile', 'userData'),
        appData: join(root, 'profile', 'appData'),
        appState: join(root, 'profile', 'state'),
        storeRoot: join(root, STORE),
        external: join(root, 'external'),
        home: join(root, 'home'),
        tmp: join(root, 'tmp'),
    };
}
export type TSandbox = ReturnType<typeof sandboxAt>;

export async function createSandbox(root: string) {
    await mkdir(root, { mode: 0o700 });
    const sandbox = sandboxAt(root);
    // Windows looks for the roaming folder under USERPROFILE, not at APPDATA, and every real account has one.
    const roaming = join(sandbox.home, 'AppData', 'Roaming');
    for (const dir of [sandbox.userData, sandbox.appData, sandbox.appState, sandbox.external, roaming, sandbox.tmp]) {
        await mkdir(dir, { recursive: true });
    }
    return sandbox;
}

export function childSandbox() {
    const root = process.env.RT_ROOT;
    if (!root || !isAbsolute(root) || process.env.RT_USER_DATA !== sandboxAt(root).userData) {
        throw new Error('Run the child through the round-trip harness');
    }
    return sandboxAt(root);
}

/** No ambient profile, credentials, feed overrides, or Electron automation variables. */
export function childEnvironment(sandbox: TSandbox) {
    return {
        PATH: process.env.PATH ?? '/usr/bin:/bin',
        HOME: sandbox.home,
        TMPDIR: sandbox.tmp,
        TEMP: sandbox.tmp,
        TMP: sandbox.tmp,
        USERPROFILE: sandbox.home,
        LOCALAPPDATA: join(sandbox.home, 'AppData', 'Local'),
        APPDATA: sandbox.appData,
        LANG: 'C.UTF-8',
        EVB_APP_STATE_DIR: sandbox.appState,
        EVB_APP_TEMP_NAMESPACE: NAMESPACE,
        EVB_USAGE_PING_DISABLED: '1',
        RT_ROOT: sandbox.root,
        RT_USER_DATA: sandbox.userData,
        RT_APP_DATA: sandbox.appData,
        RT_EXTERNAL: sandbox.external,
    };
}
