import type { ChildProcess, SpawnOptions } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, it, vi } from 'vitest';
import { terminateDetachedChildProcess } from '@electron/utils/nativeChildProcess';

const fixture = vi.hoisted(() => ({
    root: '',
    stalledArg: '',
    children: [] as ChildProcess[],
    ready: Promise.withResolvers<ChildProcess>(),
}));
const config = { id: 'pi', driver: 'pi', enabled: true, displayName: 'Pi' };

vi.mock('electron', () => ({
    default: { app: { getPath: () => fixture.root } },
    app: { getPath: () => fixture.root, getVersion: () => 'test' },
}));
vi.mock('@electron/settings', () => ({ loadSettings: async () => ({ assistantPanelEnabled: true }) }));
vi.mock('@electron/window/registry', () => ({
    getAllRegisteredAppWindows: () => [],
    getWindowByIdFromRegistry: () => null,
}));
vi.mock('@electron/features/agent/assistantInstances', () => ({
    assistantInstanceLabel: () => 'Pi',
    getAssistantInstanceConfigs: async () => [config],
    getAssistantInstanceFingerprints: async () => new Map([['pi', 'fixture']]),
    onAssistantInstancesChanged: () => undefined,
    resolveAssistantLaunchContext: async () => ({ binaryPath: process.execPath, env: process.env, launchArgs: [] }),
}));
vi.mock('@electron/features/agent/mcpServer', () => ({ shutdownEmbeddedMcpServer: async () => undefined }));
vi.mock('@electron/utils/nativeChildProcess', { spy: true });
vi.mock('child_process', async (importOriginal) => {
    const original = await importOriginal<typeof import('child_process')>();
    return {
        ...original,
        spawn(command: string, args: string[], options: SpawnOptions) {
            if (command !== process.execPath || !args.includes(fixture.stalledArg)) {
                return original.spawn(command, args, options);
            }
            const child = original.spawn(
                command,
                [
                    '-e',
                    `const {port1} = new MessageChannel();
                     port1.on('message', () => {});
                     console.log('ready');`,
                ],
                options,
            );
            fixture.children.push(child);
            child.stdout?.once('data', () => fixture.ready.resolve(child));
            child.once('error', fixture.ready.reject);
            return child;
        },
    };
});

it.each(['--version', '--mode'])('terminates a stalled Pi %s child during assistant shutdown', async (arg) => {
    vi.resetModules();
    vi.clearAllMocks();
    fixture.root = await mkdtemp(join(tmpdir(), 'assistant-probe-shutdown-'));
    fixture.stalledArg = arg;
    fixture.children.length = 0;
    fixture.ready = Promise.withResolvers<ChildProcess>();
    const service = await import('@electron/features/agent/assistantService');
    let shutdown: Promise<void> | undefined;
    try {
        await service.getAgentAssistantState({ probe: true });
        const child = await fixture.ready.promise;
        expect(child.exitCode ?? child.signalCode).toBeNull();

        shutdown = service.shutdownAgentAssistant();
        expect(terminateDetachedChildProcess).toHaveBeenCalledWith(child, expect.any(Number));
        await shutdown;
        expect(child.exitCode ?? child.signalCode).not.toBeNull();
    } finally {
        for (const child of fixture.children) {
            if (child.exitCode === null && child.signalCode === null) {
                child.kill('SIGKILL');
            }
        }
        await (shutdown ?? service.shutdownAgentAssistant());
        await rm(fixture.root, { recursive: true, force: true });
    }
});
