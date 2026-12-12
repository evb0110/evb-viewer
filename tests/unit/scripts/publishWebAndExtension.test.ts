import {describe, expect, it} from 'vitest';
import {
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
            stdout: {write: (chunk: string) => logs.push(chunk)},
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

    it('serializes Chrome extension after both deploys when SENTRY_BROWSER_DSN forces a local Vercel build', async () => {
        expect(vercelMutatesProjectRoot({})).toBe(false);
        expect(vercelMutatesProjectRoot({SENTRY_BROWSER_DSN: 'https://key@sentry.invalid/1'})).toBe(true);

        const events: string[] = [];
        const gates = {
            extension: Promise.withResolvers<void>(),
            vercel: Promise.withResolvers<void>(),
            yandex: Promise.withResolvers<void>(),
        };

        const run = runPublishWebAndExtension({
            argv: [],
            env: {SENTRY_BROWSER_DSN: 'https://key@sentry.invalid/1'},
            runTarget: async (target: IStubTarget) => {
                events.push(`start:${target.id}`);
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
            stdout: {write: () => {}},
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
    });

    it('waits for Vercel before starting Chrome extension if Yandex fails early, and reports all failures', async () => {
        const events: string[] = [];
        const vercelGate = Promise.withResolvers<void>();

        const run = runPublishWebAndExtension({
            argv: [],
            env: {},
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
            stdout: {write: () => {}},
        });

        await new Promise((resolve) => setImmediate(resolve));
        expect(events).toEqual(['start:vercel', 'start:yandex']);

        vercelGate.resolve();
        await expect(run).rejects.toThrow('Yandex mirror deploy: Yandex auth failed');
        expect(events).toEqual(['start:vercel', 'start:yandex', 'done:vercel', 'start:extension', 'done:extension']);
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
