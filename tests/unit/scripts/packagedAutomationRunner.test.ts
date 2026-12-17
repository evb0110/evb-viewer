import { spawn } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import { mkdtemp, mkdir, readFile, readdir, realpath, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path, { join, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { killProcessTree } from '@scripts/electron-run/electronRunProcessTree';
import { isOutsideRoot, resolvePackagedSourceRoot } from '@scripts/release/runPackagedAutomation';

describe('packaged automation source root', () => {
    // The platform argument selects the payload layout; paths stay host-native.
    it('is the payload each installer actually ships', () => {
        expect(resolvePackagedSourceRoot('/Applications/EVB Viewer.app/Contents/MacOS/EVB Viewer', 'darwin')).toBe(
            resolve('/Applications/EVB Viewer.app'),
        );
        expect(resolvePackagedSourceRoot('/opt/EVB Viewer/evb-viewer', 'linux')).toBe(resolve('/opt/EVB Viewer'));
        expect(resolvePackagedSourceRoot('/install/EVB Viewer/EVB Viewer.exe', 'win32')).toBe(resolve('/install/EVB Viewer'));
    });
});

describe('packaged automation work root containment', () => {
    it('accepts a work root on another Windows drive and rejects source descendants', () => {
        const source = 'C:\\Program Files\\EVB Viewer';
        expect(isOutsideRoot(source, 'D:\\work\\run', path.win32)).toBe(true);
        expect(isOutsideRoot(source, 'C:\\work\\run', path.win32)).toBe(true);
        expect(isOutsideRoot(source, 'C:\\Program Files\\EVB Viewer\\run', path.win32)).toBe(false);
        expect(isOutsideRoot(source, source, path.win32)).toBe(false);
        expect(isOutsideRoot('/opt/EVB Viewer', '/opt/EVB Viewer/run', path.posix)).toBe(false);
        expect(isOutsideRoot('/opt/EVB Viewer', '/opt/EVB Viewer-work', path.posix)).toBe(true);
    });
});

// The fixture is a shell script, so Windows lifecycle is not exercised here.
describe.skipIf(process.platform === 'win32')('packaged automation runner lifecycle', () => {
    const roots: string[] = [];
    const pids: number[] = [];
    afterEach(async () => {
        // Read ownership records even if the test failed before reaching its PID assertions.
        for (const root of roots) {
            const env = await readFile(join(root, 'run', 'user-data.env'), 'utf8').catch(() => '');
            const helper = await readFile(join(root, 'run', 'user-data.helper'), 'utf8').catch(() => '');
            for (const value of [env.split('\n')[3], helper]) {
                const pid = Number(value);
                if (Number.isSafeInteger(pid) && pid > 0) {
                    pids.push(pid);
                }
            }
        }
        for (const pid of pids.splice(0)) {
            await killProcessTree(pid, 300);
        }
        for (const root of roots.splice(0)) {
            await rm(root, {
                recursive: true,
                force: true,
            });
        }
    });

    async function launch(
        body: string,
        environment: NodeJS.ProcessEnv = {},
        workDirectoryOverride?: string,
        options: {
            script?: string | ((root: string) => string);
            scriptArguments?: (root: string) => string[];
        } = {},
    ) {
        const root = await mkdtemp(join(tmpdir(), 'evb-runner-test-'));
        roots.push(root);
        // macOS launches a bundle; Linux launches the installed directory's
        // executable by its own name, as the .deb ships it.
        const app = join(root, 'Fixture.app');
        const executable =
            process.platform === 'darwin' ? join(app, 'Contents', 'MacOS', 'Fixture') : join(root, 'opt', 'EVB Viewer', 'evb-viewer');
        await mkdir(join(executable, '..'), { recursive: true });
        await writeFile(
            executable,
            '#!/bin/sh\n' +
                'printf "%s\\n" "$EVB_AUTOMATION_HIDE_WINDOW" "$EVB_AUTOMATION_NO_FOCUS" "${ELECTRON_RUN_AS_NODE-unset}" "$$" "$EVB_FILE_LOG_DIR" > "$EVB_AUTOMATION_USER_DATA_DIR.env"\n' +
                body,
            { mode: 0o755 },
        );
        if (process.platform === 'darwin') {
            await writeFile(
                join(app, 'Contents', 'Info.plist'),
                '<?xml version="1.0"?>' +
                    '<plist version="1.0"><dict><key>CFBundleExecutable</key><string>Fixture</string>' +
                    '<key>CFBundleIdentifier</key><string>com.example.fixture</string></dict></plist>',
            );
        }
        const workDirectory = workDirectoryOverride ?? join(root, 'run');
        const child = spawn(
            process.execPath,
            [
                '--import',
                'tsx',
                resolve(
                    typeof options.script === 'function'
                        ? options.script(root)
                        : (options.script ?? 'scripts/release/runPackagedAutomation.ts'),
                ),
                '--executable',
                executable,
                ...(options.scriptArguments?.(root) ?? ['--work-directory', workDirectory]),
            ],
            {
                env: {
                    ...process.env,
                    ELECTRON_RUN_AS_NODE: '1',
                    EVB_AUTOMATION_HIDE_WINDOW: '0',
                    // The owner's record cleanup reads the home directory, so keep it in this test's root.
                    HOME: root,
                    ...environment,
                },
                stdio: 'pipe',
            },
        );
        if (child.pid) {
            pids.push(child.pid);
        }
        let output = '';
        child.stdout.on('data', (data) => {
            output += String(data);
        });
        child.stderr.on('data', (data) => {
            output += String(data);
        });
        const exited = new Promise<number | null>((resolveExit, reject) => {
            child.once('error', reject);
            child.once('close', resolveExit);
        });
        return {
            child,
            exited,
            workDirectory,
            output: () => output,
        };
    }

    it('preserves a child failure code and removes its copy without starting a GUI', async () => {
        const run = await launch('exit 7\n');
        expect(await run.exited).toBe(7);
        expect(run.output()).toContain('code=7 signal=null');
        expect((await readFile(join(run.workDirectory, 'user-data.env'), 'utf8')).split('\n').slice(0, 3)).toEqual(['1', '1', 'unset']);
        expect((await readdir(run.workDirectory)).filter((name) => name.startsWith('hidden-packaged-app-'))).toEqual([]);
    });

    it('starts the payload in an empty task-owned directory, never the checkout that runs it', async () => {
        const run = await launch(
            'pwd -P > "$EVB_AUTOMATION_USER_DATA_DIR.cwd"\nls -A > "$EVB_AUTOMATION_USER_DATA_DIR.cwd-entries"\nexit 0\n',
        );
        expect(await run.exited).toBe(0);
        const launchCwd = join(await realpath(run.workDirectory), 'launch-cwd');
        expect((await readFile(join(run.workDirectory, 'user-data.cwd'), 'utf8')).trim()).toBe(launchCwd);
        expect((await readFile(join(run.workDirectory, 'user-data.cwd-entries'), 'utf8')).trim()).toBe('');
        expect(launchCwd).not.toBe(await realpath(process.cwd()));
    });

    it('starts the payload in / as Finder and desktop launchers do', async () => {
        const run = await launch('pwd -P > "$EVB_AUTOMATION_USER_DATA_DIR.cwd"\nexit 0\n', {}, undefined, {
            scriptArguments: (root) => ['--work-directory', join(root, 'run'), '--cwd', '/'],
        });
        expect(await run.exited).toBe(0);
        expect((await readFile(join(run.workDirectory, 'user-data.cwd'), 'utf8')).trim()).toBe('/');
    });

    it('rejects a relative payload cwd before claiming the task root', async () => {
        const run = await launch('exit 0\n', {}, undefined, {
            scriptArguments: (root) => ['--work-directory', join(root, 'run'), '--cwd', 'relative-dir'],
        });
        expect(await run.exited).toBe(1);
        expect(run.output()).toContain('cwd must be absolute');
        await expect(readdir(run.workDirectory)).rejects.toMatchObject({ code: 'ENOENT' });
    });

    it('ignores an inherited log directory outside the owned work directory', async () => {
        const sharedRoot = await mkdtemp(join(tmpdir(), 'evb-runner-shared-root-'));
        roots.push(sharedRoot);
        const sharedLogDirectory = join(sharedRoot, 'electron-logs');
        const sharedUserDataDirectory = join(sharedRoot, 'user-data');
        await mkdir(sharedLogDirectory);
        await mkdir(sharedUserDataDirectory);
        await writeFile(join(sharedLogDirectory, 'sentinel'), 'keep-log');
        await writeFile(join(sharedUserDataDirectory, 'sentinel'), 'keep-profile');
        const run = await launch('exit 0\n', {
            EVB_FILE_LOG_DIR: sharedLogDirectory,
            EVB_AUTOMATION_USER_DATA_DIR: sharedUserDataDirectory,
        });
        expect(await run.exited).toBe(0);
        const values = (await readFile(join(run.workDirectory, 'user-data.env'), 'utf8')).trim().split('\n');
        expect(values[4]).toBe(join(await realpath(run.workDirectory), 'electron-logs'));
        expect(values[4]).not.toBe(sharedLogDirectory);
        expect(await readFile(join(sharedLogDirectory, 'sentinel'), 'utf8')).toBe('keep-log');
        expect(await readFile(join(sharedUserDataDirectory, 'sentinel'), 'utf8')).toBe('keep-profile');
    });

    it('rejects a second runner claiming an existing task root', async () => {
        const first = await launch('exit 0\n');
        expect(await first.exited).toBe(0);
        const second = await launch('exit 0\n', {}, first.workDirectory);
        expect(await second.exited).toBe(1);
        expect(second.output()).toContain('empty and unused');
    });

    it("refuses a scan-cleanup rerun without touching the earlier run's evidence", async () => {
        const evidence = {
            'packaged-cleanup-source.pdf': 'earlier-source',
            'packaged-pane-geometry-source.pdf': 'earlier-geometry',
            'packaged-cleanup-output.pdf': 'earlier-output',
            'native-metadata/page-1.json': 'earlier-metadata',
            'electron-logs/app.log': 'earlier-log',
            '.packaged-automation-owner': 'earlier-owner',
            'packaged-run/.packaged-automation-owner': 'earlier-owner',
        };
        let artifactDirectory = '';
        const run = await launch('exit 0\n', {}, undefined, {
            script: 'scripts/release/verifyPackagedScanCleanup.ts',
            scriptArguments: (root) => {
                artifactDirectory = join(root, 'artifacts');
                writeFileSync(join(root, 'new-source.pdf'), 'new-source');
                for (const [name, contents] of Object.entries(evidence)) {
                    mkdirSync(join(artifactDirectory, name, '..'), { recursive: true });
                    writeFileSync(join(artifactDirectory, name), contents);
                }
                return [
                    '--source',
                    join(root, 'new-source.pdf'),
                    '--artifact-dir',
                    artifactDirectory,
                    '--expected-pages',
                    '4',
                    '--scale-only',
                ];
            },
        });
        expect(await run.exited).not.toBe(0);
        expect(run.output()).toMatch(/empty and unused|already claimed/u);
        for (const [name, contents] of Object.entries(evidence)) {
            expect(await readFile(join(artifactDirectory, name), 'utf8')).toBe(contents);
        }
    });
});
