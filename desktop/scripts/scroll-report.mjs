#!/usr/bin/env node
// Summarizes `motion`, `rest-memory`, and error `frame` rows from local interaction logs
// (`interactions/events.ndjson` or a folder containing `events.ndjson*`).
//   node desktop/scripts/scroll-report.mjs ~/.local/state/evb-viewer/interactions/events.ndjson
import { existsSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import process from 'node:process';
import { pathToFileURL } from 'node:url';

function spread(values) {
    if (values.length === 0) {
        return null;
    }
    const sorted = values.toSorted((a, b) => a - b);
    const at = (share) => sorted[Math.min(sorted.length - 1, Math.ceil(share * sorted.length) - 1)];
    return { n: sorted.length, p50: at(0.5), p95: at(0.95), max: sorted.at(-1) };
}

export function parse(text) {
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
    let idlePaints = 0;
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
        idlePaints += m.idle_paints ?? 0;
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
        idlePaints,
        clocks: [...clocks].toSorted(),
    };
}

export function report(log) {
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

export function text(result) {
    const { overall, causes, memory, frameIssues, lost } = result;
    const fmt = (name, g) =>
        `${name}: ${g.motions} motions, ${g.frames} frames, sharp ${g.sharpPct.toFixed(1)}% (min ${g.worstSharpPct.toFixed(1)}%), longest unsharp ${g.longestUnsharpMs} ms, late ${g.late}, dropped ${g.dropped}, worst ${g.worstFrameMs.toFixed(1)} ms (work ${g.worstWorkMs.toFixed(1)} ms), clock ${g.clocks.join('+') || 'none'}`;
    const lines = [
        overall.motions > 0 ? `${fmt('all', overall)}, idle paints ${overall.idlePaints}` : 'no motions in the log',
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

function readInput(path) {
    if (statSync(path).isDirectory()) {
        return ['.3', '.2', '.1', '']
            .map((suffix) => join(path, `events.ndjson${suffix}`))
            .filter((file) => existsSync(file))
            .map((file) => readFileSync(file, 'utf8'))
            .join('\n');
    }
    return readFileSync(path, 'utf8');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    const path = process.argv[2];
    if (!path) {
        console.error('Usage: scroll-report.mjs EVENTS.ndjson | INTERACTIONS_DIR');
        process.exit(2);
    }
    console.log(text(report(parse(readInput(path)))));
}
