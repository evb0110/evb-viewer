import assert from 'node:assert/strict';
import test from 'node:test';
import { parse, report, text } from './scroll-report.mjs';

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
            idle_paints: 0,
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
            idle_paints: 3,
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
    const summary = report(parse(ndjson));
    assert.equal(summary.overall.motions, 2);
    assert.equal(summary.overall.frames, 15);
    assert.ok(Math.abs(summary.overall.sharpPct - 70.0) < 0.01);
    assert.equal(summary.overall.longestUnsharpMs, 100);
    assert.equal(summary.overall.late, 1);
    assert.equal(summary.overall.dropped, 1);
    assert.equal(summary.overall.worstFrameMs, 33.4);
    assert.equal(summary.overall.worstWorkMs, 4.1);
    assert.equal(summary.overall.idlePaints, 3);
    assert.deepEqual(summary.overall.clocks, ['presented']);
    assert.equal(summary.causes.wheel.motions, 1);
    assert.equal(summary.causes.zoom.dropped, 1);
    assert.equal(summary.memory.n, 1);
    assert.equal(summary.memory.appMib.max, 200);
    assert.equal(summary.memory.readersMib.max, 100);
    assert.equal(summary.frameIssues['paint-error'], 1);
    const out = text(summary);
    assert.match(out, /sharp 70\.0% \(min 50\.0%\), longest unsharp 100 ms/u);
    assert.match(out, /worst 33\.4 ms \(work 4\.1 ms\), clock presented, idle paints 3/u);
    assert.match(out, /rest memory \(1, footprint, tiers medium\): app p50 200\.0/u);
    assert.match(out, /frame paint-error: 1/u);
});

test('an empty log says so', () => {
    const out = text(report(parse('')));
    assert.match(out, /no motions in the log/u);
    assert.match(out, /rest memory: not in the log/u);
});
