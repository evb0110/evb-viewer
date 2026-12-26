import { EventEmitter } from 'node:events';
import { describe, expect, it } from 'vitest';
import { runRelease } from '@scripts/release/release.mjs';
import {
    buildTargetEnv,
    parsePublishWebAndExtensionArgs,
    runPublishWebAndExtension,
    vercelMutatesProjectRoot,
} from '../../../scripts/release/publish-web-and-extension.mjs';

interface IStubTarget {
    id: 'vercel' | 'yandex' | 'extension';
    label: string;
}

describe('publish-web-and-extension', () => {
    it('overlaps Vercel and Yandex immediately and starts Chrome extension once Yandex succeeds on standard deploys', async () => {
        const events: string[] = [];
        const gates = {
            extension: Promise.withResolvers<void>(),
            vercel: Promise.withResolvers<void>(),
            yandex: Promise.withResolvers<void>(),
        };
        const logs: string[] = [];

        const run = runPublishWebAndExtension({
            argv: [],
            env: {},
            runTarget: async (target: IStubTarget) => {
                events.push(`start:${target.id}`);
                await gates[target.id].promise;
                events.push(`done:${target.id}`);
                return {
                    durationMs: 100,
                    error: null,
                    exitCode: 0,
                    id: target.id,
                    label: target.label,
                };
            },
            stdout: { write: (chunk: string) => logs.push(chunk) },
        });

        await new Promise((resolve) => setImmediate(resolve));
        expect(events).toEqual(['start:vercel', 'start:yandex']);

        gates.yandex.resolve();
        await new Promise((resolve) => setImmediate(resolve));
        expect(events).toEqual(['start:vercel', 'start:yandex', 'done:yandex', 'start:extension']);

        gates.extension.resolve();
        gates.vercel.resolve();
        const outcomes = await run;
        expect(outcomes.map((o) => o.id)).toEqual(['vercel', 'yandex', 'extension']);
        expect(logs.join('')).toContain('Vercel web deploy: OK');
        expect(logs.join('')).toContain('Yandex mirror deploy: OK');
        expect(logs.join('')).toContain('Chrome extension: OK');
    });

    it('serializes Chrome extension after both deploys and strips Sentry env vars when SENTRY_BROWSER_DSN is set', async () => {
        const sentryEnv = {
            PATH: '/usr/bin',
            SENTRY_AUTH_TOKEN: 'sntrys_secret',
            SENTRY_BROWSER_DSN: 'https://key@sentry.invalid/1',
            SENTRY_ORG: 'evb',
            SENTRY_PROJECT: 'evb-viewer',
        };
        expect(vercelMutatesProjectRoot({})).toBe(false);
        expect(vercelMutatesProjectRoot(sentryEnv)).toBe(true);
        expect(buildTargetEnv('vercel', sentryEnv)).toMatchObject({ SENTRY_AUTH_TOKEN: 'sntrys_secret' });
        expect(buildTargetEnv('extension', sentryEnv)).toEqual({ PATH: '/usr/bin' });

        const events: string[] = [];
        const receivedEnvs: Record<string, NodeJS.ProcessEnv> = {};
        const gates = {
            extension: Promise.withResolvers<void>(),
            vercel: Promise.withResolvers<void>(),
            yandex: Promise.withResolvers<void>(),
        };

        const run = runPublishWebAndExtension({
            argv: [],
            env: sentryEnv,
            runTarget: async (target: IStubTarget, options: { env: NodeJS.ProcessEnv }) => {
                events.push(`start:${target.id}`);
                receivedEnvs[target.id] = options.env;
                await gates[target.id].promise;
                events.push(`done:${target.id}`);
                return {
                    durationMs: 50,
                    error: null,
                    exitCode: 0,
                    id: target.id,
                    label: target.label,
                };
            },
            stdout: { write: () => {} },
        });

        await new Promise((resolve) => setImmediate(resolve));
        expect(events).toEqual(['start:vercel', 'start:yandex']);

        gates.yandex.resolve();
        await new Promise((resolve) => setImmediate(resolve));
        // Extension must NOT start yet because Vercel is building in projectRoot.
        expect(events).toEqual(['start:vercel', 'start:yandex', 'done:yandex']);

        gates.vercel.resolve();
        await new Promise((resolve) => setImmediate(resolve));
        expect(events).toEqual(['start:vercel', 'start:yandex', 'done:yandex', 'done:vercel', 'start:extension']);

        gates.extension.resolve();
        await run;
        expect(receivedEnvs.vercel?.SENTRY_AUTH_TOKEN).toBe('sntrys_secret');
        expect(receivedEnvs.extension?.SENTRY_AUTH_TOKEN).toBeUndefined();
        expect(receivedEnvs.extension?.SENTRY_BROWSER_DSN).toBeUndefined();
    });

    it('waits for Vercel before starting Chrome extension if Yandex fails early, and reports all failures', async () => {
        const events: string[] = [];
        const vercelGate = Promise.withResolvers<void>();
        const errors: string[] = [];

        const run = runPublishWebAndExtension({
            argv: [],
            env: { EVB_RELEASE_TAG: 'v0.2.0' },
            stderr: { write: (chunk: string) => errors.push(chunk) },
            runTarget: async (target: IStubTarget) => {
                events.push(`start:${target.id}`);
                if (target.id === 'yandex') {
                    return {
                        durationMs: 10,
                        error: new Error('Yandex auth failed'),
                        exitCode: 1,
                        id: target.id,
                        label: target.label,
                    };
                }
                if (target.id === 'vercel') {
                    await vercelGate.promise;
                }
                events.push(`done:${target.id}`);
                return {
                    durationMs: 10,
                    error: null,
                    exitCode: 0,
                    id: target.id,
                    label: target.label,
                };
            },
            stdout: { write: () => {} },
        });

        await new Promise((resolve) => setImmediate(resolve));
        expect(events).toEqual(['start:vercel', 'start:yandex']);

        vercelGate.resolve();
        await expect(run).rejects.toThrow('Yandex mirror deploy: Yandex auth failed');
        expect(events).toEqual(['start:vercel', 'start:yandex', 'done:vercel', 'start:extension', 'done:extension']);

        // The command it prints publishes only the failed target, for the same tag.
        const [command = ''] = errors.join('').match(/pnpm release -- .+/u) ?? [];
        const written: string[] = [];
        const resumed = await runRelease([...command.split(' ').slice(2), '--dry-run'], {
            runCommand: (_command, args) => (args[0] === 'rev-parse' ? 'c'.repeat(40) : ''),
            resolvePrimaryCheckoutFn: () => '/repo/primary',
            dispatchReleaseWorkflowFn: () => Promise.reject(new Error('a resume must not start a release')),
            runStreamed: () => {
                throw new Error('a dry run must not publish');
            },
            stdout: { write: (chunk) => written.push(chunk) },
        });
        expect(resumed.dryRun).toBe(true);
        expect(JSON.parse(written.join(''))).toMatchObject({ tag: 'v0.2.0', commit: 'c'.repeat(40), targets: ['yandex'] });
    });

    it('propagates SIGTERM cancellation, skips unstarted downstream targets, and detaches signal listeners', async () => {
        const fakeProcess = new EventEmitter();
        const events: string[] = [];
        const aborted: string[] = [];
        const errors: string[] = [];

        const run = runPublishWebAndExtension({
            argv: [],
            env: {},
            runTarget: async (target: IStubTarget, options: { signal: AbortSignal }) => {
                events.push(`start:${target.id}`);
                await new Promise<void>((resolve) => {
                    if (options.signal.aborted) {
                        resolve();
                        return;
                    }
                    options.signal.addEventListener('abort', () => {
                        aborted.push(target.id);
                        resolve();
                    });
                });
                return {
                    durationMs: 10,
                    error: new Error(`${target.label} exited with signal SIGTERM`),
                    exitCode: 1,
                    id: target.id,
                    label: target.label,
                };
            },
            signalTarget: fakeProcess,
            stderr: { write: (chunk: string) => errors.push(chunk) },
            stdout: { write: () => {} },
        });

        await new Promise((resolve) => setImmediate(resolve));
        expect(events).toEqual(['start:vercel', 'start:yandex']);
        expect(fakeProcess.listenerCount('SIGTERM')).toBe(1);

        fakeProcess.emit('SIGTERM');
        await expect(run).rejects.toThrow('Post-release publish cancelled by SIGTERM');
        expect(aborted.sort()).toEqual(['vercel', 'yandex']);
        expect(events).toEqual(['start:vercel', 'start:yandex']);
        expect(errors.join('')).toContain('  node scripts/release/publish-web-and-extension.mjs\n');
        expect(fakeProcess.listenerCount('SIGTERM')).toBe(0);
        expect(fakeProcess.listenerCount('SIGINT')).toBe(0);
    });

    it('rejects unknown CLI flags', () => {
        expect(() => parsePublishWebAndExtensionArgs(['--unknown'])).toThrow('Unknown argument: --unknown');
        expect(parsePublishWebAndExtensionArgs(['--skip-yandex'])).toEqual({
            runExtension: true,
            runVercel: true,
            runYandex: false,
        });
    });
});
