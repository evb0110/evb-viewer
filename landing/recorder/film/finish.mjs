// Rebuild the Viewer film from the repository root:
//   pnpm exec tsx landing/recorder/recordViewerWeb.mjs  # current production web app, isolated profiles
//   node landing/recorder/film/renderFolio.mjs         # cpp-renderer, C++17, pdfimages, ffmpeg
//   node landing/recorder/film/finish.mjs en-light     # proof in .devkit/films/folio/
//   node landing/recorder/film/finish.mjs              # publish all variants with ffmpeg + ffprobe
// Keep one recording of the same released build per locale/theme. The desktop
// archive and its older timing are not inputs to the browser demonstration.
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { pipeline } from 'node:stream/promises';
import { webFrames } from './webFrames.mjs';
import { readFileSync, writeFileSync, renameSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const landing = fileURLToPath(new URL('../../', import.meta.url));
const workspace = path.resolve(landing, '../.devkit/films');
const folio = path.join(workspace, 'folio');
const takes = path.join(workspace, 'released');
const media = 'public/films/viewer';
const metadata = 'app/films/viewer.json';
const source = JSON.parse(readFileSync(path.join(landing, metadata), 'utf8'));
const index = { fps: source.fps, variants: {}, width: 1440, height: 900 };
const fps = 30;
const size = `${index.width}x${index.height}`;
const ffmpeg = (...args) =>
    execFileSync('ffmpeg', ['-hide_banner', '-v', 'error', '-y', '-filter_complex_threads', '4', ...args], { stdio: 'inherit' });
const raw = (format, filename, resolution = size) => [
    '-f',
    'rawvideo',
    '-pix_fmt',
    format,
    '-s',
    resolution,
    '-framerate',
    String(fps),
    '-i',
    filename,
];
const variants = process.argv.slice(2);
if (source.fps !== fps || variants.some((v) => !Object.hasOwn(source.variants, v))) {
    throw new Error('Expected 30 fps and known variants. See film/finish.mjs.');
}

const frames = Array.from({ length: 43 }, (_, i) => path.join(folio, `page-${String(i).padStart(2, '0')}.rgba`));
function stage(theme) {
    const palette = theme === 'dark' ? '0x325774:c1=0x0c1828' : '0xe7f4fa:c1=0x8bb3cf';
    const output = path.join(folio, `${theme}.yuv`);
    // A broad shadow grounds the covers; a tighter occlusion follows the spine and ribbon.
    const graph = [
        `gradients=s=1920x1200:r=${fps}:speed=0:seed=42:x0=308:y0=48:x1=1700:y1=1160:c0=${palette}[desk]`,
        '[0:v]split=3[book][edge][shade]',
        '[shade]colorchannelmixer=rr=0:gg=0:bb=0:aa=0.43,gblur=sigma=50:steps=3[s]',
        '[edge]colorchannelmixer=rr=0:gg=0:bb=0:aa=0.45,gblur=sigma=10:steps=2[e]',
        '[desk][s]overlay=x=22:y=44:format=rgb:shortest=1[shadow]',
        '[shadow][e]overlay=x=4:y=9:format=rgb:shortest=1[stage]',
        `[stage][book]overlay=shortest=1:format=rgb,scale=${index.width}:${index.height}:flags=lanczos,format=yuv420p`,
    ];
    ffmpeg(...raw('rgba', `concat:${frames.join('|')}`, '1920x1200'), '-filter_complex', graph.join(';'), '-f', 'rawvideo', output);
    if (statSync(output).size !== index.width * index.height * 1.5 * frames.length) {
        throw new Error(`Incomplete stage: ${theme}`);
    }
    return output;
}

const firstMatch = 51;
const fade = 12;
const staged = new Map();
let release;
for (const variant of Object.keys(source.variants)) {
    if (variants.length && !variants.includes(variant)) {
        continue;
    }
    const folder = path.join(takes, variant);
    const take = JSON.parse(readFileSync(path.join(folder, 'take.json'), 'utf8'));
    release ??= take.build[0];
    if (!release || take.build[0] !== release || take.variant !== variant) {
        throw new Error('Mixed or unknown capture revision: ' + variant);
    }
    let duration = 0;
    let still;
    for (const step of take.steps) {
        if (step.file === 'cleaned.png') {
            still = firstMatch + duration + Math.floor(step.frames / 2);
        }
        duration += step.frames;
    }
    if (!still) {
        throw new Error('Missing cleaned comparison: ' + variant);
    }
    const theme = variant.split('-').at(-1);
    if (!staged.has(theme)) {
        staged.set(theme, stage(theme));
    }
    const lastMatch = firstMatch + duration - fade;
    const total = lastMatch + fade + 4;
    const graph = [
        '[0:v]split[opening][loop]',
        '[opening]tpad=start_mode=clone:start=12:stop_mode=clone:stop=8,settb=1/30[intro]',
        '[loop]trim=end_frame=1,tpad=stop_mode=clone:stop=15,settb=1/30[outro]',
        '[1:v]format=yuv444p,settb=1/30[app]',
        `[intro][app]xfade=duration=${fade / fps}:offset=${firstMatch / fps}[demo]`,
        `[demo][outro]xfade=duration=${fade / fps}:offset=${lastMatch / fps},format=yuv420p`,
    ];
    const target = path.join(folio, variant);
    console.log(`${variant}: ${total} frames`);
    const encoder = spawn(
        'ffmpeg',
        [
            '-v',
            'error',
            '-y',
            '-filter_complex_threads',
            '3',
            ...raw('yuv420p', staged.get(theme)),
            ...raw('rgba', 'pipe:0'),
            '-filter_complex',
            graph.join(';'),
            '-an',
            '-c:v',
            'libx264',
            '-threads',
            '5',
            '-preset',
            'medium',
            '-crf',
            '29',
            '-movflags',
            '+faststart',
            `${target}.mp4`,
        ],
        { stdio: ['pipe', 'ignore', 'inherit'] },
    );
    const [[status]] = await Promise.all([once(encoder, 'close'), pipeline(webFrames(folder, take, index), encoder.stdin)]);
    if (status !== 0) {
        throw new Error('Could not encode ' + variant);
    }
    const count = Number(
        execFileSync('ffprobe', [
            '-v',
            'error',
            '-select_streams',
            'v:0',
            '-show_entries',
            'stream=nb_frames',
            '-of',
            'csv=p=0',
            `${target}.mp4`,
        ]),
    );
    if (count !== total) {
        throw new Error(`Expected ${total} frames, got ${count}`);
    }
    for (const [suffix, frame] of [
        ['poster', 0],
        ['still', still],
    ]) {
        ffmpeg('-ss', String(frame / fps), '-i', `${target}.mp4`, '-frames:v', '1', '-q:v', '7', `${target}-${suffix}.jpg`);
    }
    index.variants[variant] = { frames: count, still };
}
// Only publish once the whole set has passed frame count and revision checks.
// Explicit variant lists always create unpublished proofs.
if (!variants.length) {
    for (const variant of Object.keys(index.variants)) {
        for (const ext of ['.mp4', '-poster.jpg', '-still.jpg']) {
            renameSync(path.join(folio, variant + ext), path.join(landing, media, variant + ext));
        }
    }
    writeFileSync(path.join(landing, metadata), `${JSON.stringify(index, null, 2)}\n`);
}
