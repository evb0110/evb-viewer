import { describe, expect, it } from 'vitest';
import { hasOtherAliveSessionUsingNuxt, selectStaleNuxtPortOwnerCleanupTargets } from '@scripts/electron-run/electronRunNuxtServer';

describe('sessionManager automation launch args', () => {
    it('cleans only stale session-owned Nuxt port owners', () => {
        expect(
            selectStaleNuxtPortOwnerCleanupTargets(
                [1111, 2222, 3333],
                [
                    {
                        name: 'running-session',
                        sessionPid: 9001,
                        nuxtPid: 1111,
                        nuxtPort: 3000,
                        sessionAlive: true,
                        nuxtAlive: true,
                        descendantPids: [],
                    },
                    {
                        name: 'stale-session',
                        sessionPid: 9002,
                        nuxtPid: 2222,
                        nuxtPort: 3000,
                        sessionAlive: false,
                        nuxtAlive: true,
                        descendantPids: [2223],
                    },
                    {
                        name: 'other-port-stale-session',
                        sessionPid: 9003,
                        nuxtPid: 3333,
                        nuxtPort: 3100,
                        sessionAlive: false,
                        nuxtAlive: true,
                        descendantPids: [],
                    },
                ],
                3000,
            ),
        ).toEqual([2222]);
    });

    it('preserves a Nuxt server only for live sessions sharing its process or port', () => {
        const sessions = [
            {
                name: 'current',
                sessionAlive: true,
                nuxtPid: 1111,
                nuxtPort: 3000,
            },
            {
                name: 'same-process',
                sessionAlive: true,
                nuxtPid: 1111,
                nuxtPort: 3100,
            },
            {
                name: 'same-port',
                sessionAlive: true,
                nuxtPid: 2222,
                nuxtPort: 3000,
            },
            {
                name: 'other-isolated',
                sessionAlive: true,
                nuxtPid: 3333,
                nuxtPort: 3200,
            },
            {
                name: 'stale-same-port',
                sessionAlive: false,
                nuxtPid: 4444,
                nuxtPort: 3000,
            },
        ];

        expect(hasOtherAliveSessionUsingNuxt(sessions, 'current', 1111, 3000)).toBe(true);
        expect(hasOtherAliveSessionUsingNuxt(sessions, 'current', 5555, 3000)).toBe(true);
        expect(hasOtherAliveSessionUsingNuxt(sessions, 'current', 3333, 3200)).toBe(true);
        expect(hasOtherAliveSessionUsingNuxt(sessions, 'current', 4444, 3300)).toBe(false);
        expect(hasOtherAliveSessionUsingNuxt(sessions, 'current', 5555, 3400)).toBe(false);
    });
});
