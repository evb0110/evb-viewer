// Run at repository root after a real-app capture. Only the selected route's
// film, thumbnail and geometry are shipped; PNGs and the executable stay local.
import { execFileSync, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { pipeline } from 'node:stream/promises';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { format, resolveConfig } from 'prettier';
import * as v from 'valibot';

import { detailScale, gestureAt, tutorialFps as fps } from '../../shared/tutorialGesture.ts';
import { isPortraitTutorialLayout, tutorialFilmStem, tutorialLayouts } from '../../shared/tutorials.ts';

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
export const storySchema = v.strictObject({
    slug: id,
    view: v.picklist(tutorialLayouts),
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
        const flags = execFileSync('pkg-config', ['--cflags', '--libs', 'libpng', 'libswscale', 'libavutil', 'libwebp'], {
            encoding: 'utf8',
        });
        const temp = join(work, 'focus');
        execFileSync('c++', ['-std=c++17', '-O3', source, '-o', temp, ...flags.trim().split(/\s+/)], { stdio: 'inherit' });
        renameSync(temp, executable);
    }
    return executable;
}

// Preserve all of the author's chosen landmarks. Add only enough surrounding
// pixels for the resting pointer to fit, including its white stroke.
function detailWindow(scene, story, tip) {
    if (!scene.detail) {
        return [0, 0, 0, 0];
    }
    const [x, y, w, h] = scene.detail;
    if (isPortraitTutorialLayout(story.view) || (!scene.focus && !scene.pointer)) {
        return scene.detail;
    }
    const [tx, ty] = tip;
    const left = Math.max(0, Math.min(x, Math.floor(tx - (tx > story.width - 18 ? 17 : 2))));
    const top = Math.max(0, Math.min(y, Math.floor(ty - (ty > story.height - 24 ? 22 : 2))));
    const right = Math.min(story.width, Math.max(x + w, Math.ceil(tx + (tx > story.width - 18 ? 2 : 17))));
    const bottom = Math.min(story.height, Math.max(y + h, Math.ceil(ty + (ty > story.height - 24 ? 2 : 22))));
    return [left, top, right - left, bottom - top];
}

export function timeline(story, dir) {
    const details = [];
    const steps = [];
    const lines = [];
    const mobile = isPortraitTutorialLayout(story.view);
    const scale = mobile ? 2 : 1;
    let stripWidth = 0;
    let stripHeight = 0;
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
            const [dx, dy, dw, dh] = detailWindow(scene, story, end).map((n) => Math.round(n * detailScale));
            const gesture = visible ? { from: start, to: end, click, drag: Boolean(scene.drag) } : undefined;
            const count = next - frames;
            lines.push([count, Number(visible), x, y, w, h, dx, dy, dw, dh].join(' ') + '\t' + path);
            if (gesture) {
                for (let i = 0; i < count; ++i) {
                    const frame = gestureAt(gesture, i, count, mobile);
                    lines.push([frame.x, frame.y, frame.radius, frame.opacity].join(' '));
                }
            }
            if (scene.detail) {
                details.push({
                    start: time(frames),
                    end: time(next),
                    top: stripHeight,
                    x: dx,
                    y: dy,
                    w: dw,
                    h: dh,
                    gesture,
                });
                stripWidth = Math.max(stripWidth, dw);
                stripHeight += dh;
            }
            frames = next;
            previous = visible ? end : undefined;
        }
    }
    if (!stripWidth || !stripHeight || Math.max(stripWidth, stripHeight) > 16383) {
        throw new Error('Expected a non-empty detail strip within WebP limits');
    }
    return { lines, frames, scale, width, height, steps, details, stripWidth, stripHeight, duration: time(frames) };
}

export function variantFor(take, other, lang) {
    const { width, height, duration, steps, details } = take;
    const compatible =
        other?.width === width && other.height === height && other.duration === duration && isDeepStrictEqual(other.steps, steps);
    if (lang === 'ru') {
        if (!compatible) {
            throw new Error('Render English first. Russian needs the same dimensions, step IDs and clock.');
        }
        const { ruDetails: _ignored, ...base } = other;
        return isDeepStrictEqual(other.details, details) ? { ...base, ru: true } : { ...base, ru: true, ruDetails: details };
    }
    const variant = { width, height, duration, steps, details };
    if (other?.ru && compatible) {
        return other.ruDetails && !isDeepStrictEqual(details, other.ruDetails)
            ? { ...variant, ru: true, ruDetails: other.ruDetails }
            : { ...variant, ru: true };
    }
    return variant;
}

export async function waitForProcess(child, name) {
    const [status, signal] = await once(child, 'close');
    if (status !== 0) {
        throw new Error(name + ' failed (' + (signal ?? status) + ')');
    }
}

export function countVideoFrames(file) {
    return Number(
        execFileSync('ffprobe', ['-v', 'error', '-select_streams', 'v:0', '-show_entries', 'stream=nb_frames', '-of', 'csv=p=0', file], {
            encoding: 'utf8',
        }).trim(),
    );
}

async function encode(story, take, work) {
    const recipe = join(work, 'shots.tsv');
    const header = [story.width * detailScale, story.height * detailScale, detailScale, take.stripWidth, take.stripHeight];
    writeFileSync(recipe, [header.join(' '), ...take.lines].join('\n') + '\n');
    const { width, height, scale } = take;
    const output = join(work, 'lesson.mp4');
    const studio = spawn(
        compile(work),
        [
            String(width),
            String(height),
            String(scale),
            isPortraitTutorialLayout(story.view) ? '1' : '0',
            recipe,
            join(work, 'details.webp'),
        ],
        {
            stdio: ['ignore', 'pipe', 'inherit'],
        },
    );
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
    await Promise.all([waitForProcess(studio, 'Compositor'), waitForProcess(encoder, 'Encoder'), pipeline(studio.stdout, encoder.stdin)]);
    if (countVideoFrames(output) !== take.frames) {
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
    const base = join(outDir, tutorialFilmStem(story.view, story.lang === 'ru'));
    const scratch = resolve('.devkit/guide-render');
    mkdirSync(scratch, { recursive: true });
    const work = mkdtempSync(join(scratch, 'record-'));
    try {
        await encode(story, take, work);
        const manifest = existsSync(info) ? JSON.parse(readFileSync(info, 'utf8')) : {};
        manifest[story.view] = variantFor(take, manifest[story.view], story.lang);
        const metadata = await format(JSON.stringify(manifest, null, 2), { ...(await resolveConfig(info)), filepath: info });
        mkdirSync(outDir, { recursive: true });
        mkdirSync(dirname(info), { recursive: true });
        renameSync(join(work, 'lesson.mp4'), base + '.mp4');
        renameSync(join(work, 'poster.webp'), base + '.webp');
        renameSync(join(work, 'details.webp'), base + '.details.webp');
        writeFileSync(info, metadata);
        console.log(
            base,
            take.duration + 's',
            take.steps.length + ' steps',
            statSync(base + '.mp4').size + ' video bytes',
            statSync(base + '.details.webp').size + ' detail bytes',
        );
    } finally {
        rmSync(work, { recursive: true, force: true });
    }
}

const isDirectRun = process.argv[1] !== undefined && resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
    if (process.argv.length < 3) {
        throw new Error('Usage: node landing/recorder/guides/render.mjs story.json [...]');
    }
    for (const input of process.argv.slice(2)) {
        await render(resolve(input));
    }
}
