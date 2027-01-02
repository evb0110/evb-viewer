#!/usr/bin/env node
// Turns the frame log of a scroll into numbers. macOS writes it with `--log FILE`, as FILE.frames:
//   evb-viewer-next --log /tmp/scroll.log FILE.pdf
//   node desktop/scripts/scroll-report.mjs /tmp/scroll.log.frames
//
// Step error: the page moves by some distance from one picture to the next. The wheel events, read
// as one smooth line over the times the system stamped them, say how far it should have moved. The
// difference is what an eye sees as jerks. The line is taken a fixed delay earlier, and the report
// names the delay that fits best, because a constant one is invisible.
//
// Late pictures: one that came more than half a refresh after its turn. Its parts are compared with
// their usual time in the same log, and the part that grew most is named as the cause. A refresh that
// had an event to show and drew nothing was held back by a limit on frames: Low Power Mode, a hot
// machine or a window in the background.
import { readFileSync } from 'node:fs';
import process from 'node:process';
import { pathToFileURL } from 'node:url';

/** A pause this long, in seconds, ends one scroll and starts the next. */
const PAUSE = 0.1;
const LONGEST_DELAY = 0.05;
const DELAY_STEP = 0.0005;

export function parse(text) {
    const log = { wheels: [], frames: [], loads: [], dropped: 0 };
    const shown = new Map();
    for (const text_ of text.split('\n')) {
        let line;
        try {
            line = JSON.parse(text_);
        } catch {
            continue; // An app that quits can leave the last line half written.
        }
        if (line?.event === 'wheel') {
            log.wheels.push(line);
        } else if (line?.event === 'frame') {
            log.frames.push(line);
        } else if (line?.event === 'shown') {
            shown.set(line.id, line.at);
        } else if (line?.event === 'load') {
            log.loads.push(line);
            log.dropped += line.dropped;
        }
    }
    let scroll = null;
    for (const frame of log.frames) {
        scroll = frame.scroll ?? scroll;
        frame.scroll = scroll;
        frame.tick ??= frame.started;
        // Missing: the log has no answer. Null: the display dropped it.
        frame.shown = shown.get(frame.id);
    }
    return log;
}

const ms = (value) => value * 1000;

function spread(values) {
    if (values.length === 0) {
        return null;
    }
    const sorted = values.toSorted((a, b) => a - b);
    const at = (share) => sorted[Math.min(sorted.length - 1, Math.ceil(share * sorted.length) - 1)];
    return { n: sorted.length, p50: at(0.5), p95: at(0.95), max: sorted.at(-1) };
}

/** The events of each scroll, without the pauses between them. */
function bursts(wheels) {
    const found = [];
    for (const wheel of wheels) {
        const last = found.at(-1);
        if (last && wheel.arrived - last.at(-1).arrived < PAUSE) {
            last.push(wheel);
        } else {
            found.push([wheel]);
        }
    }
    return found.filter((burst) => burst.length > 2);
}

/** Travel until `time`, on straight lines between the events. */
function travel(line, time) {
    let low = 0;
    let high = line.length - 1;
    if (time <= line[0].at) {
        return line[0].sum;
    }
    if (time >= line[high].at) {
        return line[high].sum;
    }
    while (high - low > 1) {
        const middle = (low + high) >> 1;
        if (line[middle].at <= time) {
            low = middle;
        } else {
            high = middle;
        }
    }
    const part = (time - line[low].at) / (line[high].at - line[low].at);
    return line[low].sum + part * (line[high].sum - line[low].sum);
}

/** Every pair of neighbouring pictures, with the time of each and the way between them. */
function steps(scrolls, axis, time) {
    return scrolls.flatMap(({ line, frames }) => {
        const timed = frames.filter((frame) => typeof frame[time] === 'number' && frame.scroll);
        return timed.slice(1).map((frame, index) => ({
            line,
            from: timed[index][time],
            to: frame[time],
            moved: frame.scroll[axis] - timed[index].scroll[axis],
        }));
    });
}

function errors(pairs, delay) {
    return pairs.map(({ line, from, to, moved }) => Math.abs(moved - (travel(line, to - delay) - travel(line, from - delay))));
}

function stepError(pairs) {
    if (pairs.length === 0) {
        return null;
    }
    let best = null;
    for (let delay = 0; delay <= LONGEST_DELAY; delay += DELAY_STEP) {
        const found = errors(pairs, delay);
        const sum = found.reduce((a, b) => a + b, 0);
        if (!best || sum < best.sum) {
            best = { sum, delay, found };
        }
    }
    return { ...spread(best.found), delay: best.delay, usual: spread(pairs.map((pair) => Math.abs(pair.moved))).p50 };
}

/** Where the time of a frame went, in seconds and in order. Parts the log does not know are 0. */
function parts(frame) {
    const sending = frame.sending ?? frame.ended;
    const painting = Math.min(frame.painting ?? sending, sending);
    const waited = frame.waited ?? 0;
    const onTime = Math.max(frame.ended, frame.target ?? frame.ended);
    return {
        'other work before the frame': frame.started - frame.tick,
        layout: painting - frame.started,
        drawing: sending - painting,
        'sending to the renderer': frame.ended - sending - waited,
        'waiting for a drawable': waited,
        'waiting for the screen': typeof frame.shown === 'number' ? Math.max(0, frame.shown - onTime) : 0,
    };
}

const NO_CALLBACK = 'no call for a refresh';
const HELD_BACK = 'a limit on frames';

/** Counts the late pictures by cause. */
function causes(scrolls, interval) {
    const usual = {};
    const all = scrolls.flatMap(({ frames }) => frames.filter((frame) => frame.waited !== null).map(parts));
    for (const name of Object.keys(all[0] ?? {})) {
        usual[name] = spread(all.map((part) => part[name]));
    }
    const late = {};
    for (const { frames, wheels } of scrolls) {
        const drawn = frames.filter((frame) => frame.waited !== null && typeof frame.shown === 'number');
        drawn.slice(1).forEach((frame, index) => {
            if (frame.shown - drawn[index].shown <= interval * 1.5) {
                return;
            }
            const grown = Object.entries(parts(frame)).map(([name, time]) => [name, time - usual[name].p50]);
            const [name, by] = grown.reduce((most, next) => (next[1] > most[1] ? next : most));
            const before = drawn[index];
            const held = frames.some(
                (skipped) =>
                    skipped.waited === null &&
                    skipped.started > before.started &&
                    skipped.started < frame.started &&
                    wheels.some((wheel) => wheel.arrived > before.started && wheel.arrived <= skipped.started),
            );
            const cause = held ? HELD_BACK : by > interval / 4 ? name : NO_CALLBACK;
            late[cause] ??= { frames: 0, longest: 0, uploads: 0, missing: 0 };
            late[cause].frames += 1;
            late[cause].longest = Math.max(late[cause].longest, by);
            late[cause].uploads += frame.uploads > 0 ? 1 : 0;
            late[cause].missing += frame.missing > 0 ? 1 : 0;
        });
    }
    return { usual, causes: late };
}

export function report(log) {
    const way = (axis) => log.wheels.reduce((sum, wheel) => sum + Math.abs(wheel.applied[axis]), 0);
    const axis = way(0) > way(1) ? 0 : 1;
    const scrolls = bursts(log.wheels).map((wheels) => {
        let sum = 0;
        const line = [];
        for (const wheel of wheels) {
            sum += wheel.applied[axis];
            if (line.length > 0 && wheel.stamped <= line.at(-1).at) {
                line.at(-1).sum = sum;
            } else {
                line.push({ at: wheel.stamped, sum });
            }
        }
        const [first, last] = [wheels[0].arrived, wheels.at(-1).arrived];
        // Only refreshes between two events count: the ends of a scroll are empty by nature.
        const frames = log.frames.filter((frame) => frame.started >= first && frame.started <= last);
        return { wheels, line, frames };
    });
    const frames = scrolls.flatMap((scroll) => scroll.frames);
    const gaps = scrolls.flatMap(({ frames }) => frames.slice(1).map((frame, index) => frame.tick - frames[index].tick));
    const interval = spread(gaps)?.p50 ?? null;
    const refreshes = { total: 0, none: 0, one: 0, more: 0, skipped: 0 };
    const waiting = { frame: [], shown: [] };
    for (const { wheels, frames } of scrolls) {
        let next = 0;
        frames.forEach((frame, index) => {
            const events = [];
            while (next < wheels.length && wheels[next].arrived <= frame.started) {
                events.push(wheels[next++]);
            }
            waiting.frame.push(...events.map((wheel) => frame.started - wheel.stamped));
            if (typeof frame.shown === 'number') {
                waiting.shown.push(...events.map((wheel) => frame.shown - wheel.stamped));
            }
            if (index === 0) {
                return;
            }
            refreshes.total += 1;
            refreshes[['none', 'one'][events.length] ?? 'more'] += 1;
            refreshes.skipped += Math.max(0, Math.round((frame.tick - frames[index - 1].tick) / interval) - 1);
        });
    }
    const drawn = frames.filter((frame) => frame.waited !== null);
    const answered = drawn.filter((frame) => typeof frame.shown === 'number');
    const work = frames.map((frame) => frame.ended - frame.started - (frame.waited ?? 0));
    const shownGaps = scrolls.flatMap(({ frames }) => {
        const seen = frames.filter((frame) => typeof frame.shown === 'number');
        return seen.slice(1).map((frame, index) => frame.shown - seen[index].shown);
    });
    return {
        scrolls: scrolls.length,
        events: scrolls.reduce((sum, scroll) => sum + scroll.wheels.length, 0),
        rate: interval && 1 / interval,
        refreshes,
        arrival: spread(scrolls.flatMap((scroll) => scroll.wheels.map((wheel) => wheel.arrived - wheel.stamped))),
        ageAtFrame: spread(waiting.frame),
        ageShown: spread(waiting.shown),
        work: spread(work),
        waited: spread(drawn.map((frame) => frame.waited)),
        late: {
            work: work.filter((time) => time > interval).length,
            withWait: frames.filter((frame) => frame.ended - frame.started > interval).length,
            shown: shownGaps.filter((gap) => gap > interval * 1.5).length,
            dropped: drawn.filter((frame) => frame.shown === null).length,
            of: frames.length,
            shownOf: answered.length,
        },
        ...causes(scrolls, interval),
        placing: spread(frames.map((frame) => frame.placing).filter((time) => typeof time === 'number')),
        layoutPlan: spread(frames.map((frame) => frame.layout_plan).filter((time) => typeof time === 'number')),
        missing: {
            frames: frames.filter((frame) => frame.missing > 0).length,
            most: frames.reduce((most, frame) => Math.max(most, frame.missing ?? 0), 0),
        },
        rows: {
            ready: frames.reduce((sum, frame) => sum + (frame.ready_rows ?? 0), 0),
            painted: frames.reduce((sum, frame) => sum + (frame.painted_rows ?? 0), 0),
            suppressed: frames.reduce((sum, frame) => sum + Math.max(0, (frame.ready_rows ?? 0) - (frame.painted_rows ?? 0)), 0),
            suppressedFrames: frames.filter((frame) => (frame.ready_rows ?? 0) > (frame.painted_rows ?? 0)).length,
        },
        stepByTick: stepError(steps(scrolls, axis, 'tick')),
        stepShown: stepError(steps(scrolls, axis, 'shown')),
        stepped: scrolls.reduce((sum, { wheels }) => sum + wheels.filter((wheel) => wheel.stepped).length, 0),
        limits: {
            lowPower: drawn.filter((frame) => frame.low_power).length,
            hot: drawn.filter((frame) => frame.hot).length,
            background: drawn.filter((frame) => frame.active === false).length,
            of: drawn.length,
            scales: [...new Set(drawn.map((frame) => frame.scale).filter((scale) => typeof scale === 'number'))],
        },
        load: spread(log.loads.map((load) => load.minute).filter((minute) => minute !== null)),
        cores: log.loads[0]?.cores ?? null,
        lost: log.dropped,
    };
}

export function text(result) {
    const line = (name, found, scale, unit) =>
        found
            ? `${name}: p50 ${scale(found.p50).toFixed(2)}, p95 ${scale(found.p95).toFixed(2)}, max ${scale(found.max).toFixed(2)} ${unit} (${found.n})`
            : `${name}: not in the log`;
    const step = (name, found) =>
        line(name, found, (value) => value, 'pt') +
        (found ? `; usual step ${found.usual.toFixed(2)} pt, delay ${ms(found.delay).toFixed(1)} ms` : '');
    const { refreshes, late, limits } = result;
    const share = (count) => `${count} (${((100 * count) / Math.max(1, refreshes.total)).toFixed(1)} %)`;
    return [
        `${result.scrolls} scrolls, ${result.events} wheel events, ${late.of} frames`,
        `link rate: ${result.rate ? `${result.rate.toFixed(1)} Hz` : 'not in the log'}, refreshes without a callback: ${refreshes.skipped}`,
        `wheel events in steps: ${result.stepped} of ${result.events}`,
        `display scale: ${limits.scales.join(', ') || 'not in the log'}; pictures in Low Power Mode: ${limits.lowPower}, on a hot machine: ${limits.hot}, in the background: ${limits.background} of ${limits.of}`,
        `refreshes with 0 events: ${share(refreshes.none)}, 1: ${share(refreshes.one)}, 2 or more: ${share(refreshes.more)}`,
        step('step error by tick', result.stepByTick),
        step('step error as shown', result.stepShown),
        line('event age on arrival', result.arrival, ms, 'ms'),
        line('event age at its frame', result.ageAtFrame, ms, 'ms'),
        line('event age when shown', result.ageShown, ms, 'ms'),
        line('main-thread work', result.work, ms, 'ms'),
        `late frames: ${late.work} of ${late.of} by work, ${late.withWait} with the wait; ${late.shown} of ${late.shownOf} shown late, ${late.dropped} not shown`,
        ...Object.entries(result.causes)
            .toSorted((a, b) => b[1].frames - a[1].frames)
            .map(
                ([cause, found]) =>
                    `  late by ${cause}: ${found.frames}, at most ${ms(found.longest).toFixed(1)} ms over the usual; ${found.uploads} with new page pictures, ${found.missing} with a missing tile`,
            ),
        `frames with a missing tile: ${result.missing.frames} of ${late.of}, at most ${result.missing.most} tiles`,
        `exact rows ready: ${result.rows.ready}, painted: ${result.rows.painted}, suppressed: ${result.rows.suppressed} (across ${result.rows.suppressedFrames} frames)`,
        ...Object.entries(result.usual).map(([name, found]) => line(`part ${name}`, found, ms, 'ms')),
        line('  of the layout, placing the pages', result.placing, ms, 'ms'),
        line('  of the layout, geometry and tile plan', result.layoutPlan, ms, 'ms'),
        result.load
            ? `load of the last minute: ${result.load.p50.toFixed(1)} (max ${result.load.max.toFixed(1)}) on ${result.cores} cores`
            : 'load: not in the log',
        ...(result.lost ? [`${result.lost} records did not fit and are missing`] : []),
    ].join('\n');
}

export function parseInteractions(text) {
    const log = { motions: [], memory: [], frameIssues: {}, dropped: 0 };
    for (const raw of text.split('\n')) {
        if (!raw) {
            continue;
        }
        let line;
        try {
            line = JSON.parse(raw);
        } catch {
            continue;
        }
        if (line?.event === 'motion') {
            log.motions.push(line);
        } else if (line?.event === 'rest-memory') {
            log.memory.push(line);
        } else if (line?.event === 'frame' && ['refused', 'damaged', 'paint-error'].includes(line.picture)) {
            log.frameIssues[line.picture] = (log.frameIssues[line.picture] ?? 0) + 1;
        } else if (line?.event === 'dropped') {
            log.dropped += line.count ?? 0;
        }
    }
    return log;
}

function summarizeGroup(rows) {
    let totalMs = 0;
    let sharpWeighted = 0;
    let worstSharp = 100;
    let longestUnsharpMs = 0;
    let frames = 0;
    let late = 0;
    let dropped = 0;
    let worstFrameMs = 0;
    let worstWorkMs = 0;
    const clocks = new Set();
    for (const m of rows) {
        const weight = Math.max(1, m.duration_ms ?? 0);
        totalMs += weight;
        sharpWeighted += weight * (m.sharp_pct ?? 100);
        worstSharp = Math.min(worstSharp, m.sharp_pct ?? 100);
        longestUnsharpMs = Math.max(longestUnsharpMs, m.longest_unsharp_ms ?? 0);
        frames += m.frames ?? 0;
        late += m.late ?? 0;
        dropped += m.dropped ?? 0;
        if ((m.worst_frame_ms ?? 0) >= worstFrameMs) {
            worstFrameMs = m.worst_frame_ms ?? 0;
            worstWorkMs = m.worst_work_ms ?? 0;
        }
        if (m.clock) {
            clocks.add(m.clock);
        }
    }
    return {
        motions: rows.length,
        frames,
        sharpPct: totalMs > 0 ? sharpWeighted / totalMs : 100,
        worstSharpPct: rows.length > 0 ? worstSharp : 100,
        longestUnsharpMs,
        late,
        dropped,
        worstFrameMs,
        worstWorkMs,
        clocks: [...clocks].toSorted(),
    };
}

export function reportInteractions(log) {
    const byCause = {};
    for (const m of log.motions) {
        (byCause[m.cause ?? 'unknown'] ??= []).push(m);
    }
    const causes = Object.fromEntries(
        Object.entries(byCause)
            .toSorted((a, b) => b[1].length - a[1].length)
            .map(([cause, rows]) => [cause, summarizeGroup(rows)]),
    );
    const appMib = spread(log.memory.map((m) => (m.app_kib ?? 0) / 1024));
    const readersMib = spread(log.memory.map((m) => (m.readers_kib ?? 0) / 1024));
    const maxReaders = log.memory.reduce((n, m) => Math.max(n, m.readers ?? 0), 0);
    const metrics = [...new Set(log.memory.map((m) => m.metric).filter(Boolean))];
    const tiers = [...new Set(log.memory.map((m) => m.tier).filter(Boolean))];
    return {
        overall: summarizeGroup(log.motions),
        causes,
        memory: { n: log.memory.length, appMib, readersMib, maxReaders, metrics, tiers },
        frameIssues: log.frameIssues,
        lost: log.dropped,
    };
}

export function textInteractions(result) {
    const { overall, causes, memory, frameIssues, lost } = result;
    const fmt = (name, g) =>
        `${name}: ${g.motions} motions, ${g.frames} frames, sharp ${g.sharpPct.toFixed(1)}% (min ${g.worstSharpPct.toFixed(1)}%), longest unsharp ${g.longestUnsharpMs} ms, late ${g.late}, dropped ${g.dropped}, worst ${g.worstFrameMs.toFixed(1)} ms (work ${g.worstWorkMs.toFixed(1)} ms), clock ${g.clocks.join('+') || 'none'}`;
    const lines = [
        overall.motions > 0 ? fmt('all', overall) : 'no motions in the log',
        ...Object.entries(causes).map(([cause, g]) => `  ${fmt(cause, g)}`),
        memory.n > 0
            ? `rest memory (${memory.n}, ${memory.metrics.join('+') || 'unknown'}, tiers ${memory.tiers.join(',') || 'none'}): app p50 ${memory.appMib.p50.toFixed(1)} max ${memory.appMib.max.toFixed(1)} MiB; readers (up to ${memory.maxReaders}) p50 ${memory.readersMib.p50.toFixed(1)} max ${memory.readersMib.max.toFixed(1)} MiB`
            : 'rest memory: not in the log',
    ];
    for (const [kind, count] of Object.entries(frameIssues)) {
        lines.push(`frame ${kind}: ${count}`);
    }
    if (lost) {
        lines.push(`${lost} interaction records dropped`);
    }
    return lines.join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const path = process.argv[2];
    if (!path) {
        console.error('Usage: scroll-report.mjs EVENTS.ndjson');
        process.exit(2);
    }
    const raw = readFileSync(path, 'utf8');
    const interactions = parseInteractions(raw);
    if (interactions.motions.length > 0 || interactions.memory.length > 0 || path.endsWith('.ndjson')) {
        console.log(textInteractions(reportInteractions(interactions)));
    } else {
        console.log(text(report(parse(raw))));
    }
}
