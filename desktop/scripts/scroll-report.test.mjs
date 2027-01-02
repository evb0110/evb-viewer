import assert from 'node:assert/strict';
import test from 'node:test';
import { parse, parseInteractions, report, reportInteractions, text, textInteractions } from './scroll-report.mjs';

const TICK = 1 / 120;

/** One second at 120 Hz and 6 pt a refresh; `phase(i)` places event `i` inside its refresh. */
function log(phase, { stall = () => 0, work = 0.002, change = () => ({}) } = {}) {
    const lines = [];
    let sent = 0;
    for (let i = 0; i < 120; i += 1) {
        const started = 100 + i * TICK;
        const { layout = 0, drawing = 0, screen = 0, ...rest } = change(i);
        const ended = started + work + layout + drawing + stall(i);
        while (100 + (sent - 1 + phase(sent)) * TICK <= started) {
            const stamped = 100 + (sent - 1) * TICK;
            lines.push({ event: 'wheel', stamped, arrived: stamped + phase(sent) * TICK, applied: [0, 6] });
            sent += 1;
        }
        lines.push(
            {
                event: 'frame',
                id: i,
                tick: started,
                target: started + TICK,
                started,
                painting: started + work / 2 + layout,
                sending: started + work + layout + drawing,
                ended,
                waited: stall(i),
                scroll: [0, sent * 6],
                placing: work / 4,
                layout_plan: work / 8,
                missing: 0,
                ready_rows: 2,
                painted_rows: 2,
                uploads: 0,
                ...rest,
            },
            { event: 'shown', id: i, at: started + 2 * TICK + stall(i) + layout + drawing + screen },
        );
    }
    lines.push({ event: 'load', at: 101, minute: 3.5, cores: 12, dropped: 0 });
    return `${lines.map((line) => JSON.stringify(line)).join('\n')}\n{"event":"fra`;
}

test('events in mid-refresh give one step each and no error', () => {
    const result = report(parse(log(() => 0.5)));
    assert.ok(Math.abs(result.rate - 120) < 0.01);
    assert.deepEqual([result.refreshes.none, result.refreshes.more, result.refreshes.skipped], [0, 0, 0]);
    assert.ok(result.stepByTick.max < 0.01, JSON.stringify(result.stepByTick));
    assert.ok(result.stepShown.max < 0.01);
    assert.equal(result.stepByTick.usual, 6);
    assert.ok(Math.abs(result.arrival.p50 - TICK / 2) < 1e-6);
    assert.deepEqual([result.late.work, result.late.withWait, result.late.shown], [0, 0, 0]);
    assert.match(text(result), /load of the last minute: 3\.5 \(max 3\.5\) on 12 cores/u);
});

test('events that straddle the edge of a refresh give empty and double ones and a whole step of error', () => {
    const result = report(parse(log((i) => (i % 4 === 1 ? 1.02 : 0.98))));
    assert.ok(result.refreshes.none >= 25, JSON.stringify(result.refreshes));
    assert.ok(result.refreshes.more >= 25);
    assert.ok(result.stepByTick.p95 > 5.9, JSON.stringify(result.stepByTick));
});

test('a stall in the present shows although the work and the ticks are on time', () => {
    const result = report(parse(log(() => 0.5, { stall: (i) => (i === 60 ? 0.02 : 0) })));
    assert.deepEqual([result.late.work, result.late.withWait, result.late.shown], [0, 1, 1]);
    assert.ok(result.stepByTick.max < 0.01);
    assert.ok(result.stepShown.max > 5);
});

test('a late picture names the part of its frame that grew', () => {
    const slow = {
        20: { layout: 0.02 },
        40: { drawing: 0.02, uploads: 4 },
        60: { screen: 0.02 },
        80: { missing: 3, ready_rows: 2, painted_rows: 1 },
    };
    const result = report(parse(log(() => 0.5, { change: (i) => slow[i] ?? {} })));
    const found = Object.fromEntries(Object.entries(result.causes).map(([cause, late]) => [cause, late.frames]));
    assert.deepEqual(found, { layout: 1, drawing: 1, 'waiting for the screen': 1 });
    assert.equal(result.causes.drawing.uploads, 1);
    assert.ok(Math.abs(result.causes.layout.longest - 0.02) < 1e-6);
    // A tile that is not there costs no time: it is counted for itself.
    assert.deepEqual(result.missing, { frames: 1, most: 3 });
    assert.equal(result.rows.suppressed, 1);
    assert.equal(result.rows.suppressedFrames, 1);
    assert.ok(result.layoutPlan && result.layoutPlan.p50 > 0);
    const said = text(result);
    assert.match(said, /late by drawing: 1, at most 20\.0 ms over the usual; 1 with new page pictures/u);
    assert.match(said, /frames with a missing tile: 1 of \d+, at most 3 tiles/u);
    assert.match(said, /exact rows ready: \d+, painted: \d+, suppressed: 1 \(across 1 frames\)/u);
});

test('a stall in the drawable is a wait and not work', () => {
    const result = report(parse(log(() => 0.5, { stall: (i) => (i === 60 ? 0.02 : 0) })));
    assert.deepEqual(Object.keys(result.causes), ['waiting for a drawable']);
});

test('Low Power Mode that draws every fourth refresh is a limit on frames', () => {
    const change = (i) => (i % 4 === 0 ? { low_power: true, scale: 2 } : { waited: null, scroll: null });
    const result = report(parse(log(() => 0.5, { change })));
    assert.deepEqual(Object.keys(result.causes), ['a limit on frames']);
    assert.ok(result.causes['a limit on frames'].frames >= 28, JSON.stringify(result.causes));
    assert.equal(result.limits.lowPower, result.limits.of);
    assert.match(text(result), /display scale: 2; pictures in Low Power Mode: (\d+), .* of \1\n/u);
});

test('an empty log says so', () => {
    assert.match(text(report(parse(''))), /link rate: not in the log/u);
});

test('interaction events summarize motions by cause and rest memory', () => {
    const ndjson = [
        JSON.stringify({ event: 'start', version: '0.1.0', os: 'macos' }),
        JSON.stringify({
            event: 'motion',
            view: 1,
            doc: 2,
            cause: 'wheel',
            sharp_pct: 90.0,
            longest_unsharp_ms: 80,
            duration_ms: 200,
            frames: 12,
            late: 1,
            dropped: 0,
            worst_frame_ms: 33.4,
            worst_work_ms: 4.1,
            clock: 'presented',
            period_ms: 16.7,
            zoom_pct: 400,
            continuous: true,
        }),
        JSON.stringify({
            event: 'motion',
            view: 1,
            doc: 2,
            cause: 'zoom',
            sharp_pct: 50.0,
            longest_unsharp_ms: 100,
            duration_ms: 200,
            frames: 3,
            late: 0,
            dropped: 1,
            worst_frame_ms: 18.0,
            worst_work_ms: 2.0,
            clock: 'presented',
            period_ms: 16.7,
            zoom_pct: 450,
            continuous: true,
        }),
        JSON.stringify({
            event: 'rest-memory',
            app_kib: 204_800,
            readers_kib: 102_400,
            readers: 2,
            metric: 'footprint',
            tier: 'medium',
        }),
        JSON.stringify({ event: 'frame', picture: 'paint-error' }),
        '{"event":"mot',
    ].join('\n');
    const summary = reportInteractions(parseInteractions(ndjson));
    assert.equal(summary.overall.motions, 2);
    assert.equal(summary.overall.frames, 15);
    assert.ok(Math.abs(summary.overall.sharpPct - 70.0) < 0.01);
    assert.equal(summary.overall.longestUnsharpMs, 100);
    assert.equal(summary.overall.late, 1);
    assert.equal(summary.overall.dropped, 1);
    assert.equal(summary.overall.worstFrameMs, 33.4);
    assert.equal(summary.overall.worstWorkMs, 4.1);
    assert.deepEqual(summary.overall.clocks, ['presented']);
    assert.equal(summary.causes.wheel.motions, 1);
    assert.equal(summary.causes.zoom.dropped, 1);
    assert.equal(summary.memory.n, 1);
    assert.equal(summary.memory.appMib.max, 200);
    assert.equal(summary.memory.readersMib.max, 100);
    assert.equal(summary.frameIssues['paint-error'], 1);
    const out = textInteractions(summary);
    assert.match(out, /sharp 70\.0% \(min 50\.0%\), longest unsharp 100 ms/u);
    assert.match(out, /worst 33\.4 ms \(work 4\.1 ms\), clock presented/u);
    assert.match(out, /rest memory \(1, footprint, tiers medium\): app p50 200\.0/u);
    assert.match(out, /frame paint-error: 1/u);
});
