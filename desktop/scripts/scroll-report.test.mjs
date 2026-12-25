import assert from 'node:assert/strict';
import test from 'node:test';
import { parse, report, text } from './scroll-report.mjs';

const TICK = 1 / 120;

/** One second at 120 Hz and 6 pt a refresh; `phase(i)` places event `i` inside its refresh. */
function log(phase, { stall = () => 0, work = 0.002 } = {}) {
    const lines = [];
    let sent = 0;
    for (let i = 0; i < 120; i += 1) {
        const started = 100 + i * TICK;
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
                ended: started + work + stall(i),
                waited: stall(i),
                scroll: [0, sent * 6],
            },
            { event: 'shown', id: i, at: started + 2 * TICK + stall(i) },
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

test('an empty log says so', () => {
    assert.match(text(report(parse(''))), /link rate: not in the log/u);
});
