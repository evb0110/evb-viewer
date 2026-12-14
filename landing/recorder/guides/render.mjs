// Run at repository root after a real-app capture. Only the selected route's
// film, thumbnail and geometry are shipped; PNGs and the executable stay local.
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { pipeline } from 'node:stream/promises';
import { isDeepStrictEqual } from 'node:util';
import * as v from 'valibot';

const fps = 24;
const coordinate = v.pipe(v.number(), v.finite(), v.minValue(0));
const size = v.pipe(v.number(), v.finite(), v.minValue(1), v.maxValue(8192));
const id = v.pipe(v.string(), v.regex(/^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$/));
const point = v.strictTuple([coordinate, coordinate]);
const box = v.strictTuple([coordinate, coordinate, size, size]);
const shot = v.strictObject({
    file: v.pipe(v.string(), v.regex(/^[^\r\n\t]+\.png$/i)),
    seconds: v.pipe(v.number(), v.finite(), v.minValue(0.001), v.maxValue(120)),
    focus: v.optional(box),
    detail: v.optional(box),
    pointer: v.optional(point),
    from: v.optional(point),
    click: v.optional(v.boolean()),
    drag: v.optional(v.boolean()),
});
const step = v.strictObject({
    id,
    shots: v.pipe(v.array(shot), v.nonEmpty()),
});
const storySchema = v.strictObject({
    slug: id,
    view: v.picklist(['computer', 'phone', 'mac']),
    lang: v.picklist(['en', 'ru']),
    width: v.pipe(size, v.integer()),
    height: v.pipe(size, v.integer()),
    steps: v.pipe(v.array(step), v.nonEmpty()),
});

function time(frame) {
    return Number((frame / fps).toFixed(5));
}

function compile(work) {
    const source = join(import.meta.dirname, 'focus.cpp');
    const key = createHash('sha256').update(readFileSync(source)).digest('hex').slice(0, 16);
    const executable = resolve('.devkit/guide-render', 'focus-' + key);
    if (!existsSync(executable)) {
        const flags = execFileSync('pkg-config', ['--cflags', '--libs', 'libpng', 'libswscale', 'libavutil'], { encoding: 'utf8' });
        const temp = join(work, 'focus');
        execFileSync('c++', ['-std=c++17', '-O3', source, '-o', temp, ...flags.trim().split(/\s+/)], { stdio: 'inherit' });
        renameSync(temp, executable);
    }
    return executable;
}

function timeline(story, dir) {
    const details = [];
    const steps = [];
    const lines = [];
    const mobile = story.view === 'phone';
    const first = readFileSync(resolve(dir, story.steps[0].shots[0].file));
    const scale = mobile && first.readUInt32BE(16) >= story.width * 2 ? 2 : 1;
    const width = Math.ceil((story.width * scale) / 2) * 2;
    const height = Math.ceil((story.height * scale) / 2) * 2;
    let frames = 0;
    let seconds = 0;
    let previous;
    const ids = new Set();

    for (const entry of story.steps) {
        if (ids.has(entry.id)) {
            throw new Error('Duplicate step ID: ' + entry.id);
        }
        ids.add(entry.id);
        steps.push({ id: entry.id, start: time(frames) });
        for (const scene of entry.shots) {
            const path = resolve(dir, scene.file);
            for (const point of [scene.from, scene.pointer]) {
                if (point && (point[0] > story.width || point[1] > story.height)) {
                    throw new Error('Pointer outside viewport: ' + entry.id + ' / ' + scene.file);
                }
            }
            for (const rect of [scene.focus, scene.detail]) {
                if (rect && (rect[0] + rect[2] > story.width + 0.5 || rect[1] + rect[3] > story.height + 0.5)) {
                    throw new Error('Target outside viewport: ' + entry.id + ' / ' + scene.file);
                }
            }
            // Round the cumulative time, so subframes cannot lengthen the film.
            seconds += scene.seconds;
            const next = Math.max(frames + 1, Math.round(fps * seconds));
            const [x, y, w, h] = scene.focus ?? [0, 0, 0, 0];
            const visible = Boolean(scene.focus || scene.pointer);
            const end = scene.pointer ?? [x + w - Math.min(10, w * 0.26), y + h - Math.min(6, h * 0.22)];
            const start = scene.from ?? previous ?? [Math.min(story.width - 9, end[0] + 32), Math.min(story.height - 9, end[1] + 48)];
            const click = visible && (scene.click ?? (!scene.drag && Boolean(scene.focus)));
            lines.push(
                [next - frames, Number(visible), Number(click), Number(Boolean(scene.drag)), x, y, w, h, ...start, ...end].join(' ') +
                    '\t' +
                    path,
            );
            if (scene.detail) {
                const [dx, dy, dw, dh] = scene.detail.map((n) => Math.round(n * scale));
                details.push({
                    start: time(frames),
                    end: time(next),
                    x: dx,
                    y: dy,
                    w: Math.min(width - dx, dw),
                    h: Math.min(height - dy, dh),
                });
            }
            frames = next;
            previous = visible ? end : undefined;
        }
    }
    return { lines, frames, scale, width, height, steps, details, duration: time(frames) };
}

function variantFor(take, other, lang) {
    const { width, height, duration, steps, details } = take;
    const compatible =
        other?.width === width && other.height === height && other.duration === duration && isDeepStrictEqual(other.steps, steps);
    if (lang === 'ru') {
        if (!compatible) {
            throw new Error('Render English first. Russian needs the same dimensions, step IDs and clock.');
        }
        return { ...other, ru: true, ruDetails: details };
    }
    const variant = { width, height, duration, steps, details };
    if (other?.ru && compatible) {
        return { ...variant, ru: true, ruDetails: other.ruDetails };
    }
    return variant;
}

async function complete(child, name) {
    const [status, signal] = await once(child, 'exit');
    if (status !== 0) {
        throw new Error(name + ' failed (' + (signal ?? status) + ')');
    }
}

async function encode(story, take, work) {
    const recipe = join(work, 'shots.tsv');
    writeFileSync(recipe, take.lines.join('\n') + '\n');
    const { width, height, scale } = take;
    const output = join(work, 'lesson.mp4');
    const studio = spawn(compile(work), [String(width), String(height), String(scale), story.view === 'phone' ? '1' : '0', recipe], {
        stdio: ['ignore', 'pipe', 'inherit'],
    });
    const encoder = spawn(
        'ffmpeg',
        [
            '-loglevel',
            'error',
            '-nostdin',
            '-f',
            'rawvideo',
            '-pix_fmt',
            'rgb24',
            '-s',
            width + 'x' + height,
            '-framerate',
            String(fps),
            '-i',
            'pipe:0',
            '-an',
            '-c:v',
            'libx264',
            '-threads',
            '2',
            '-preset',
            'medium',
            '-pix_fmt',
            'yuv420p',
            '-crf',
            '23',
            '-g',
            '240',
            '-movflags',
            '+faststart',
            output,
        ],
        { stdio: ['pipe', 'ignore', 'inherit'] },
    );
    await Promise.all([complete(studio, 'Compositor'), complete(encoder, 'Encoder'), pipeline(studio.stdout, encoder.stdin)]);
    const count = execFileSync(
        'ffprobe',
        ['-v', 'error', '-select_streams', 'v:0', '-show_entries', 'stream=nb_frames', '-of', 'csv=p=0', output],
        { encoding: 'utf8' },
    );
    if (Number(count.trim()) !== take.frames) {
        throw new Error('Encoded film length differs from step clock');
    }
    const first = take.details.find((detail) => detail.end - detail.start > 0.75);
    const delay = first ? Math.min(first.start + 0.75, (first.start + first.end) / 2) : 0;
    execFileSync(
        'ffmpeg',
        ['-loglevel', 'error', '-nostdin', '-ss', String(delay), '-i', output, '-frames:v', '1', join(work, 'poster.png')],
        { stdio: 'inherit' },
    );
    execFileSync('magick', [join(work, 'poster.png'), '-strip', '-quality', '78', join(work, 'poster.webp')], { stdio: 'inherit' });
}

async function render(input) {
    const story = v.parse(storySchema, JSON.parse(readFileSync(input, 'utf8')));
    const take = timeline(story, dirname(input));
    const outDir = join('landing/public/films', story.slug);
    const info = join('landing/app/tutorial-media', story.slug + '.json');
    const base = join(outDir, 'v2-' + story.view + (story.lang === 'ru' ? '-ru' : ''));
    const scratch = resolve('.devkit/guide-render');
    mkdirSync(scratch, { recursive: true });
    const work = mkdtempSync(join(scratch, 'record-'));
    try {
        await encode(story, take, work);
        const manifest = existsSync(info) ? JSON.parse(readFileSync(info, 'utf8')) : {};
        manifest[story.view] = variantFor(take, manifest[story.view], story.lang);
        mkdirSync(outDir, { recursive: true });
        mkdirSync(dirname(info), { recursive: true });
        renameSync(join(work, 'lesson.mp4'), base + '.mp4');
        renameSync(join(work, 'poster.webp'), base + '.webp');
        writeFileSync(info, JSON.stringify(manifest, null, 2) + '\n');
        console.log(base, take.duration + 's', take.steps.length + ' steps', statSync(base + '.mp4').size + ' bytes');
    } finally {
        rmSync(work, { recursive: true, force: true });
    }
}

if (process.argv.length < 3) {
    throw new Error('Usage: node landing/recorder/guides/render.mjs story.json [...]');
}
for (const input of process.argv.slice(2)) {
    await render(resolve(input));
}
