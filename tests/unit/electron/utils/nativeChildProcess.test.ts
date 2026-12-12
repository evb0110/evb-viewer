import { once } from 'node:events';
import { createInterface } from 'node:readline';
import { ChildProcess, spawn } from 'node:child_process';
import { PassThrough } from 'node:stream';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
    getNativeChildProcessMemoryLimitExceededBytes,
    getNativeChildProcessPid,
    getNativeChildProcessTerminationProof,
    spawnNativeChildProcess,
    terminateDetachedChildProcess,
    type ISpawnNativeChildProcessOptions,
} from '@electron/utils/nativeChildProcess';
import { resolveNativeProcessSupervisorPath } from '@electron/native-tools/resolveNativeToolsBase';

interface ITerminateProcessTreeOptions {
    graceMs: number;
    isTargetAlive: () => boolean;
    platform: NodeJS.Platform;
    preferProcessGroup: boolean;
}

const processTreeMocks = vi.hoisted(() => ({
    terminateProcessTree: vi.fn(async (_pid: number, _options: ITerminateProcessTreeOptions) => true),
}));

vi.mock('@electron/utils/processTree', () => ({ terminateProcessTree: processTreeMocks.terminateProcessTree }));
vi.mock('node:child_process', { spy: true });
vi.mock('@electron/native-tools/resolveNativeToolsBase', { spy: true });

describe('POSIX supervisor control protocol', () => {
    const launcher = '/tools/evb-process-supervisor';
    const stdio = ['ignore', 'pipe', 'pipe'] as const;
    const originalPlatform = Object.getOwnPropertyDescriptor(process, 'platform')!;

    beforeEach(() => {
        Object.defineProperty(process, 'platform', { ...originalPlatform, value: 'linux' });
        vi.mocked(resolveNativeProcessSupervisorPath).mockReturnValue(launcher);
    });

    afterEach(() => {
        Object.defineProperty(process, 'platform', originalPlatform);
        vi.restoreAllMocks();
        vi.mocked(spawn).mockReset();
        vi.mocked(resolveNativeProcessSupervisorPath).mockReset();
        processTreeMocks.terminateProcessTree.mockClear();
    });

    function childWithPipes() {
        const eventPipe = new PassThrough();
        const commandPipe = new PassThrough();
        const stdout = new PassThrough();
        const stderr = new PassThrough();
        const child = Object.assign(new ChildProcess(), {
            pid: 42,
            stdout,
            stderr,
            stdio: [null, stdout, stderr, eventPipe, commandPipe],
        });
        vi.mocked(spawn).mockReturnValueOnce(child);
        return { child, eventPipe, commandPipe };
    }

    function start(options?: Partial<ISpawnNativeChildProcessOptions>) {
        const pipes = childWithPipes();
        const proc = spawnNativeChildProcess('/tools/renderer', ['--page', 'path with spaces.pdf'], { stdio: [...stdio], ...options });
        return { ...pipes, proc };
    }

    it('launches the supervisor with separate event and command pipes and preserves tool arguments', () => {
        const { proc, child } = start({ cwd: '/work', detached: true, memoryLimitBytes: Number.MAX_SAFE_INTEGER });

        expect(proc).toBe(child);
        expect(spawn).toHaveBeenCalledWith(
            launcher,
            [
                '--posix-fd',
                '3',
                '--posix-command-fd',
                '4',
                '--memory-limit-bytes',
                '9007199254740991',
                '--',
                '/tools/renderer',
                '--page',
                'path with spaces.pdf',
            ],
            { cwd: '/work', detached: false, stdio: ['ignore', 'pipe', 'pipe', 'pipe', 'pipe'] },
        );
    });

    it.each([undefined, 0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1])('omits an invalid memory cap (%s)', (memoryLimitBytes) => {
        start({ memoryLimitBytes });

        expect(spawn).toHaveBeenCalledWith(
            launcher,
            ['--posix-fd', '3', '--posix-command-fd', '4', '--', '/tools/renderer', '--page', 'path with spaces.pdf'],
            expect.objectContaining({ stdio: ['ignore', 'pipe', 'pipe', 'pipe', 'pipe'] }),
        );
    });

    it('uses a detached tool with its own PID when the development supervisor is absent', async () => {
        vi.mocked(resolveNativeProcessSupervisorPath).mockReturnValueOnce(null);
        const { proc } = start();

        expect(spawn).toHaveBeenCalledWith('/tools/renderer', ['--page', 'path with spaces.pdf'], {
            detached: true,
            stdio: ['ignore', 'pipe', 'pipe'],
        });
        await expect(getNativeChildProcessPid(proc)).resolves.toBe(42);
        expect(getNativeChildProcessTerminationProof(proc)).toBeUndefined();
        expect(getNativeChildProcessMemoryLimitExceededBytes(proc)).toBeNull();
    });

    it('reads fragmented PID and memory reports and accepts empty as termination proof', async () => {
        const onMemoryLimitExceeded = vi.fn();
        const { proc, child, eventPipe, commandPipe } = start({ memoryLimitBytes: 4096, onMemoryLimitExceeded });
        expect(getNativeChildProcessMemoryLimitExceededBytes(proc)).toBeNull();

        eventPipe.write('pi');
        child.stdout.write('tool output');
        eventPipe.write('d=731\nmemory_limit=40');
        child.stderr.write('tool diagnostic');
        eventPipe.write('96\nempty\n');

        expect(proc.stdout.read()).toEqual(Buffer.from('tool output'));
        expect(proc.stderr.read()).toEqual(Buffer.from('tool diagnostic'));
        await expect(getNativeChildProcessPid(proc)).resolves.toBe(731);
        expect(getNativeChildProcessMemoryLimitExceededBytes(proc)).toBe(4096);
        expect(onMemoryLimitExceeded).toHaveBeenCalledExactlyOnceWith(4096);
        await expect(getNativeChildProcessTerminationProof(proc)).resolves.toBe(true);
        expect(commandPipe.destroyed).toBe(true);
    });

    it.each(['0', '9007199254740992'])('ignores an inadmissible memory report (%s)', async (bytes) => {
        const onMemoryLimitExceeded = vi.fn();
        const { proc, eventPipe } = start({ onMemoryLimitExceeded });

        eventPipe.write(`memory_limit=${bytes}\nempty\n`);

        expect(getNativeChildProcessMemoryLimitExceededBytes(proc)).toBeNull();
        expect(onMemoryLimitExceeded).not.toHaveBeenCalled();
        await expect(getNativeChildProcessTerminationProof(proc)).resolves.toBe(true);
    });

    it.each([
        ['trailing PID text', 'pid=731x\n'],
        ['empty record', '\n'],
    ])('rejects an invalid control message with %s', async (_kind, message) => {
        const { proc, eventPipe } = start();

        eventPipe.write(message);

        expect(eventPipe.destroyed).toBe(true);
        await expect(getNativeChildProcessTerminationProof(proc)).resolves.toBe(false);
        await expect(getNativeChildProcessPid(proc)).resolves.toBeNull();
    });

    it('allows exactly 512 bytes of an incomplete control message before disconnecting', async () => {
        const { proc, eventPipe } = start();

        eventPipe.write('x'.repeat(512));
        expect(eventPipe.destroyed).toBe(false);
        eventPipe.write('x');

        expect(eventPipe.destroyed).toBe(true);
        await expect(getNativeChildProcessTerminationProof(proc)).resolves.toBe(false);
    });

    it('reports a tool spawn error with its errno after receiving proof', async () => {
        const { proc, eventPipe } = start();
        const onError = vi.fn();
        proc.on('error', onError);

        eventPipe.write('spawn_error=ENOENT: tool missing\n');
        expect(onError).not.toHaveBeenCalled();
        eventPipe.write('empty\n');

        expect(onError).toHaveBeenCalledExactlyOnceWith(
            expect.objectContaining({ code: 'ENOENT', message: 'spawn /tools/renderer ENOENT: tool missing' }),
        );
        await expect(getNativeChildProcessTerminationProof(proc)).resolves.toBe(true);
        await expect(getNativeChildProcessPid(proc)).resolves.toBeNull();
    });

    it.each([
        [10.6, '11'],
        [Infinity, '0'],
        [-1, '0'],
    ])('sends the requested termination grace (%s ms)', async (grace, sent) => {
        const { proc, eventPipe, commandPipe } = start();
        const commands: string[] = [];
        commandPipe.on('data', (chunk: Buffer) => commands.push(chunk.toString()));

        const termination = terminateDetachedChildProcess(proc, grace);
        expect(commands).toEqual([`terminate ${sent}\n`]);
        // EPIPE from that write provides no evidence about whether the tree exited.
        commandPipe.emit('error', Object.assign(new Error('broken pipe'), { code: 'EPIPE' }));
        eventPipe.write('empty\n');

        await expect(termination).resolves.toBe(true);
    });

    it('closes the command pipe on exit but still accepts proof buffered on the event pipe', async () => {
        const { proc, eventPipe, commandPipe } = start();

        proc.emit('exit', 7, null);
        expect(commandPipe.destroyed).toBe(true);
        eventPipe.write('empty\n');

        await expect(terminateDetachedChildProcess(proc, 100)).resolves.toBe(true);
    });

    it('reports termination as unproven when the child closes without an empty message', async () => {
        const { proc, commandPipe } = start();

        proc.emit('close', 0, null);

        expect(commandPipe.destroyed).toBe(true);
        await expect(terminateDetachedChildProcess(proc, 100)).resolves.toBe(false);
        await expect(getNativeChildProcessPid(proc)).resolves.toBeNull();
    });

    it('kills a malformed supervisor spawn with a missing command pipe', () => {
        const { child } = childWithPipes();
        child.stdio.pop();
        const kill = vi.spyOn(child, 'kill').mockReturnValue(true);

        expect(() => spawnNativeChildProcess('/tools/renderer', [], { stdio: [...stdio] })).toThrow('control channels');
        expect(kill).toHaveBeenCalledExactlyOnceWith('SIGKILL');
    });

    it('checks both exit status and signal when terminating an unsupervised process group', async () => {
        const child = Object.assign(new ChildProcess(), { pid: 42 });
        await expect(terminateDetachedChildProcess(child, 30)).resolves.toBe(true);
        const [pid, options] = processTreeMocks.terminateProcessTree.mock.calls[0]!;
        expect(pid).toBe(42);
        expect(options).toMatchObject({ graceMs: 30, preferProcessGroup: true });
        expect(options.isTargetAlive()).toBe(true);
        Object.assign(child, { signalCode: 'SIGTERM' });
        expect(options.isTargetAlive()).toBe(false);
        Object.assign(child, { signalCode: null, exitCode: 7 });
        expect(options.isTargetAlive()).toBe(false);
    });
});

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
        const lines = createInterface({ input: proc.stdout });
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
        const { proc, tree } = await startTree();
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
        const lines = createInterface({ input: proc.stdout });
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
        const { proc, tree } = await startTree();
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
        const lines = createInterface({ input: intermediateParent.stdout });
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
                { timeout: 3_000 },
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
