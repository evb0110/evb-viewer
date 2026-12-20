import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { createTestTemporaryDirectory } from '@tests/helpers/removeTemporaryDirectory';
import {
    checkPilotReplay,
    checkPilotWheel,
    nativeAppUnderTest,
    readPilotEvent,
    visiblePilotPage,
} from '@scripts/diagnostics/desktopBaselineNativeApp';

const frame = () => {
    const parsed = readPilotEvent(
        JSON.stringify({
            event: 'paint',
            at: 100,
            input: 0,
            shell: true,
            first: true,
            failed: false,
            displayServer: 'x11',
            backend: 'vulkan',
            adapter: 'test',
            software: false,
            size: [1000, 800],
            viewport: [0, 50, 1000, 750],
            scale: 2,
            pageCount: 2,
            currentPage: 1,
            zoom: 1.5,
            fit: false,
            scroll: { top: 0, left: 0 },
            pages: [{ page: 1, rect: [-100, 0, 2000, 1000], state: 'ready' }],
        }),
    );
    if (parsed.event !== 'paint') {
        throw new Error('Expected paint');
    }
    return parsed;
};

describe('native pilot observations', () => {
    it('clips to the client viewport in device pixels and rejects stale, wrong and tiny pages', () => {
        const paint = frame();
        expect(visiblePilotPage(paint, 1)).toEqual({
            left: 0,
            top: 50,
            width: 1000,
            height: 750,
            pageFraction: { left: 0.05, top: 0.05, right: 0.55, bottom: 0.8 },
        });
        expect(visiblePilotPage(paint, 2)).toBeNull();
        paint.pages[0]!.state = 'stale';
        expect(visiblePilotPage(paint, 1)).toBeNull();
        paint.pages[0]!.state = 'ready';
        paint.pages[0]!.rect[1] = 600;
        expect(visiblePilotPage(paint, 1)).toBeNull();
    });

    it('rejects unverifiable graphics, bad bounds, oversized messages and invalid acknowledgements', () => {
        for (const field of [{ backend: null }, { displayServer: 'android' }, { adapter: '' }, { viewport: [0, 0, 0, 800] }]) {
            expect(() => readPilotEvent(JSON.stringify({ ...frame(), ...field }))).toThrow();
        }
        expect(() => readPilotEvent(' '.repeat(65537))).toThrow('Oversized');
        expect(() => readPilotEvent('{"event":"ack","at":5,"id":-1,"wheel":null}')).toThrow();
    });

    it('requires delivered wheel anchor, modifier, direction, zoom response and reverse travel', () => {
        const requested = { dx: 0, dy: -100, zoom: true, x: 0.35, y: 0.3 };
        checkPilotWheel(requested, { ...requested, x: Math.fround(0.35) });
        for (const observed of [null, { ...requested, x: 0.5 }, { ...requested, zoom: false }, { ...requested, dy: 100 }]) {
            expect(() => checkPilotWheel(requested, observed)).toThrow('anchor');
        }
        const events = [
            { id: 1, input: { cmd: 'wheel', ...requested } },
            { id: 2, input: { cmd: 'wheel', ...requested, zoom: false, dy: 0, dx: 40 } },
            { id: 3, input: { cmd: 'wheel', ...requested, zoom: false, dy: 0, dx: -40 } },
        ] as const;
        const zoom = { ...frame(), input: 1, zoom: 1.5 * Math.exp(0.16) };
        const forward = { ...zoom, input: 2, scroll: { top: 0, left: 40 } };
        const reverse = { ...zoom, input: 3 };
        checkPilotReplay(events, [frame(), zoom, forward, reverse], 1);
        // Cmd on macOS zooms 2.5 times as far for the same notch.
        checkPilotReplay(events, [frame(), { ...zoom, zoom: 1.5 * Math.exp(0.4) }, forward, reverse], 2.5);
        expect(() => checkPilotReplay(events, [frame(), zoom, forward], 1)).toThrow('reverse');
        expect(() => checkPilotReplay(events, [frame(), { ...zoom, zoom: 1.5 }, forward, reverse], 1)).toThrow('zoom');
        expect(() => checkPilotReplay([{ id: 2, input: { cmd: 'fitWidth' } }], [frame(), forward])).toThrow('fit');
    });

    it.skipIf(process.platform !== 'linux' || process.arch !== 'x64')(
        'retains pre-handshake startup and refuses an out-of-order child',
        async () => {
            const dir = await createTestTemporaryDirectory('evb-pilot-protocol-');
            const binary = join(dir, 'probe.cjs');
            const engine = join(dir, 'evb-engine');
            await writeFile(engine, '');
            // A console-only protocol fixture. No renderer, desktop or capture.
            await writeFile(
                binary,
                `#!/usr/bin/env node
const send = event => console.log(JSON.stringify({ ...event, at: performance.timeOrigin + performance.now() }));
setTimeout(() => {
    send(${JSON.stringify(frame())});
    require('node:readline').createInterface({input: process.stdin}).on('line', line => {
        const {id, input} = JSON.parse(line);
        if (input.cmd === 'close') process.exit(0);
        send({event:'ack',id:process.argv[3] ? id + 1 : id,wheel:null});
    });
}, 80);
`,
                { mode: 0o700 },
            );
            vi.stubEnv('DISPLAY', 'console-control');
            vi.stubEnv('WAYLAND_DISPLAY', undefined);
            vi.stubEnv('EVB_ENGINE_PATH', engine);
            try {
                const driver = nativeAppUnderTest(binary, { platform: 'linux', display: 'x11', renderer: 'default' });
                const session = await driver.launch(null);
                try {
                    const shell = await session.waitForShellSignal(1000);
                    expect(shell - session.clockOffsetMs - session.processStartEpochMs).toBeGreaterThan(50);
                    expect(await session.waitForFirstPageSignal(1000)).toBe(shell);
                } finally {
                    await session.stop();
                }
                await expect(driver.launch(join(dir, 'out-of-order'))).rejects.toThrow('Out-of-order');
            } finally {
                vi.unstubAllEnvs();
            }
        },
    );
});
