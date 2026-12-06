import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {spawn} from 'node:child_process';
import {describe, expect, it, vi} from 'vitest';
import {getNativeChildProcessPid, spawnNativeChildProcess, terminateDetachedChildProcess} from '@electron/utils/nativeChildProcess';
import {resolveNativeProcessSupervisorPath} from '@electron/native-tools/resolveNativeToolsBase';

interface ITerminateProcessTreeOptions {
    graceMs: number;
    isTargetAlive: () => boolean;
    platform: NodeJS.Platform;
    preferProcessGroup: boolean;
}

const processTreeMocks = vi.hoisted(() => ({
    terminateProcessTree: vi.fn(async (_pid: number, _options: ITerminateProcessTreeOptions) => true),
}));

vi.mock('@electron/utils/processTree', () => ({terminateProcessTree: processTreeMocks.terminateProcessTree}));

// These exercise real suspended creation, inherited pipes and whole-job proof.
// The native builder stages the same launcher used in the packaged application.
describe.runIf(process.platform === 'win32')('Windows native Job Object ownership', () => {
    const rootSource = `
        const {spawn} = require('node:child_process');
        const child = spawn(process.execPath, ['-e', "require('node:net').createServer().listen(0, '127.0.0.1', () => process.send('ready'))"], {
            stdio: ['pipe', 'ignore', 'ignore', 'ipc'], windowsHide: true,
        });
        child.once('message', () => process.stdout.write(JSON.stringify({root: process.pid, child: child.pid}) + '\\n'));
        process.stdin.once('data', () => process.exit(7));
    `;
    function alive(pid: number) {
        try {
            process.kill(pid, 0);
            return true;
        } catch {
            return false;
        }
    }
    async function startTree() {
        const proc = spawnNativeChildProcess(process.execPath, ['-e', rootSource], {
            stdio: ['pipe', 'pipe', 'pipe'],
            windowsHide: true,
        });
        const lines = createInterface({input: proc.stdout});
        const [line] = await once(lines, 'line');
        lines.close();
        const tree = JSON.parse(String(line)) as {
            root: number;
            child: number;
        };
        expect(alive(tree.root)).toBe(true);
        expect(alive(tree.child)).toBe(true);
        return {
            proc,
            tree,
        };
    }
    it('terminates the entire job before reporting proof', async () => {
        const {proc, tree} = await startTree();
        try {
            await expect(terminateDetachedChildProcess(proc, 1_000)).resolves.toBe(true);
            expect(alive(tree.root)).toBe(false);
            expect(alive(tree.child)).toBe(false);
        } finally {
            proc.kill();
        }
    });
});

const hasPosixSupervisor = process.platform !== 'win32' && resolveNativeProcessSupervisorPath(import.meta.dirname) !== null;

describe.runIf(hasPosixSupervisor)('POSIX kernel-bound process supervisor ownership', () => {
    const rootSource = `
        const {spawn} = require('node:child_process');
        const child = spawn(process.execPath, ['-e', "require('node:net').createServer().listen(0, '127.0.0.1', () => process.send('ready'))"], {
            stdio: ['pipe', 'ignore', 'ignore', 'ipc'],
        });
        child.once('message', () => process.stdout.write(JSON.stringify({root: process.pid, child: child.pid}) + '\\n'));
        process.stdin.once('data', () => process.exit(7));
    `;
    function alive(pid: number) {
        try {
            process.kill(pid, 0);
            return true;
        } catch {
            return false;
        }
    }
    async function startTree() {
        const proc = spawnNativeChildProcess(process.execPath, ['-e', rootSource], {
            stdio: ['pipe', 'pipe', 'pipe'],
        });
        const lines = createInterface({input: proc.stdout});
        const [line] = await once(lines, 'line');
        lines.close();
        const tree = JSON.parse(String(line)) as {
            root: number;
            child: number;
        };
        expect(alive(tree.root)).toBe(true);
        expect(alive(tree.child)).toBe(true);
        expect(await getNativeChildProcessPid(proc)).toBe(tree.root);
        return {
            proc,
            tree,
        };
    }

    it('terminates the entire process group before reporting proof', async () => {
        const {proc, tree} = await startTree();
        try {
            await expect(terminateDetachedChildProcess(proc, 100)).resolves.toBe(true);
            expect(alive(tree.root)).toBe(false);
            expect(alive(tree.child)).toBe(false);
        } finally {
            proc.kill('SIGKILL');
        }
    });

    it('kills the supervised child automatically when its parent process dies abruptly', async () => {
        const supervisorPath = resolveNativeProcessSupervisorPath(import.meta.dirname)!;
        const parentScript = `
            const {spawn} = require('node:child_process');
            const sup = spawn(${JSON.stringify(supervisorPath)}, [
                '--posix-fd', '3', '--',
                process.execPath, '-e', 'setInterval(() => {}, 60000);'
            ], {stdio: ['ignore', 'ignore', 'ignore', 'pipe']});
            sup.stdio[3].setEncoding('utf8');
            let buf = '';
            sup.stdio[3].on('data', chunk => {
                buf += chunk;
                const nl = buf.indexOf('\\n');
                if (nl >= 0) {
                    const line = buf.slice(0, nl);
                    if (line.startsWith('pid=')) {
                        process.stdout.write(JSON.stringify({supervisor: sup.pid, child: Number(line.slice(4))}) + '\\n');
                    }
                }
            });
            setInterval(() => {}, 60000);
        `;
        const intermediateParent = spawn(process.execPath, ['-e', parentScript], {
            stdio: ['ignore', 'pipe', 'ignore'],
        });
        const lines = createInterface({input: intermediateParent.stdout});
        const [line] = await once(lines, 'line');
        lines.close();
        const pids = JSON.parse(String(line)) as {
            supervisor: number;
            child: number;
        };
        expect(alive(pids.supervisor)).toBe(true);
        expect(alive(pids.child)).toBe(true);
        try {
            // Simulate an abrupt parent crash (SIGKILL).
            intermediateParent.kill('SIGKILL');
            await once(intermediateParent, 'exit');
            await vi.waitFor(
                () => {
                    expect(alive(pids.child)).toBe(false);
                    expect(alive(pids.supervisor)).toBe(false);
                },
                {timeout: 3_000},
            );
        } finally {
            for (const pid of [pids.child, pids.supervisor]) {
                try {
                    process.kill(pid, 'SIGKILL');
                } catch {
                    /* Already dead. */
                }
            }
        }
    });
});
