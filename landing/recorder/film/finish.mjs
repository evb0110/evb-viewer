// Compose the two reusable camera passes with the localized Viewer recordings.
// The masters live outside public/ so running this twice never encodes a lossy edit of an edit.
// From the repo root, either make new masters (recorder/record.mjs and recorder/render.mjs)
// or restore the original captures for this cut from a full checkout:
//   mkdir -p .devkit/films/takes
//   git archive 9bf0389500c2e6f761d3fc016fa3ddb9a38c28a0 landing/public/films/viewer landing/app/films/viewer.json | tar -x -C .devkit/films/takes
// Then run:
//   node landing/recorder/film/renderFolio.mjs             # cpp-renderer, C++17, pdfimages, ffmpeg
//   node landing/recorder/film/finish.mjs en-light       # proof in .devkit/films/folio/
//   node landing/recorder/film/finish.mjs                # publish all variants with ffmpeg + ffprobe
// When replacing masters, recheck the cut points below against flows/viewer.mjs.
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, renameSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const landing = fileURLToPath(new URL('../../', import.meta.url));
const workspace = path.resolve(landing, '../.devkit/films');
const folio = path.join(workspace, 'folio');
const takes = path.join(workspace, 'takes/landing');
const media = 'public/films/viewer';
const metadata = 'app/films/viewer.json';
const source = JSON.parse(readFileSync(path.join(takes, metadata), 'utf8'));
const index = { fps: source.fps, variants: {}, width: 1440, height: 900 };
const fps = 30;
const size = '1920x1200';
const ffmpeg = (...args) =>
    execFileSync('ffmpeg', ['-hide_banner', '-v', 'error', '-y', '-filter_complex_threads', '4', ...args], { stdio: 'inherit' });
const raw = (format, filename) => ['-f', 'rawvideo', '-pix_fmt', format, '-s', size, '-framerate', String(fps), '-i', filename];
const variants = process.argv.slice(2);
if (source.fps !== fps || source.intro !== 10 || variants.some((v) => !Object.hasOwn(source.variants, v))) {
    throw new Error('Expected original Viewer recordings and known variants. See film/finish.mjs.');
}

const frames = Array.from({ length: 43 }, (_, i) => path.join(folio, `page-${String(i).padStart(2, '0')}.rgba`));
function stage(theme) {
    const palette = theme === 'dark' ? '0x325774:c1=0x0c1828' : '0xe7f4fa:c1=0x8bb3cf';
    const output = path.join(folio, `${theme}.yuv`);
    // A broad shadow grounds the covers; a tighter occlusion follows the spine and ribbon.
    const graph = [
        `gradients=s=${size}:r=${fps}:speed=0:seed=42:x0=308:y0=48:x1=1700:y1=1160:c0=${palette}[desk]`,
        '[0:v]split=3[book][edge][shade]',
        '[shade]colorchannelmixer=rr=0:gg=0:bb=0:aa=0.43,gblur=sigma=50:steps=3[s]',
        '[edge]colorchannelmixer=rr=0:gg=0:bb=0:aa=0.45,gblur=sigma=10:steps=2[e]',
        '[desk][s]overlay=x=22:y=44:format=rgb:shortest=1[shadow]',
        '[shadow][e]overlay=x=4:y=9:format=rgb:shortest=1[stage]',
        '[stage][book]overlay=shortest=1:format=rgb,format=yuv420p',
    ];
    ffmpeg(...raw('rgba', `concat:${frames.join('|')}`), '-filter_complex', graph.join(';'), '-f', 'rawvideo', output);
    if (statSync(output).size !== 1920 * 1200 * 1.5 * frames.length) {
        throw new Error(`Incomplete stage: ${theme}`);
    }
    return output;
}

// The viewer flow opens the PDF in frames 0..69 and ends with a 12-frame dip to white.
// Match page XXXI directly, retaining the actual localized clean-up, OCR and search actions.
const firstScan = 70;
const dip = 12;
const firstMatch = 51;
const fade = 12;
const still = 296 - firstScan + firstMatch;
const staged = new Map();
for (const [variant, take] of Object.entries(source.variants)) {
    if (variants.length && !variants.includes(variant)) {
        continue;
    }
    const theme = variant.split('-').at(-1);
    if (!staged.has(theme)) {
        staged.set(theme, stage(theme));
    }
    const lastMatch = firstMatch + take.frames - firstScan - dip - fade;
    const total = lastMatch + fade + 4;
    const graph = [
        '[0:v]split[opening][loop]',
        '[opening]tpad=start_mode=clone:start=12:stop_mode=clone:stop=8,settb=1/30[intro]',
        '[loop]trim=end_frame=1,tpad=stop_mode=clone:stop=15,settb=1/30[outro]',
        `[1:v]trim=start_frame=${firstScan}:end_frame=${take.frames - dip},setpts=PTS-STARTPTS,settb=1/30[app]`,
        `[intro][app]xfade=duration=${fade / fps}:offset=${firstMatch / fps}[demo]`,
        `[demo][outro]xfade=duration=${fade / fps}:offset=${lastMatch / fps},scale=${index.width}:${index.height}:flags=lanczos,format=yuv420p`,
    ];
    const target = path.join(folio, variant);
    console.log(`${variant}: ${total} frames`);
    ffmpeg(
        ...raw('yuv420p', staged.get(theme)),
        '-i',
        path.join(takes, media, `${variant}.mp4`),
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
        '27',
        '-movflags',
        '+faststart',
        `${target}.mp4`,
    );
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
    // An explicit variant list renders an unpublished proof, never a partial site.
    if (!variants.length) {
        for (const ext of ['.mp4', '-poster.jpg', '-still.jpg']) {
            renameSync(target + ext, path.join(landing, media, variant + ext));
        }
    }
}
if (!variants.length) {
    writeFileSync(path.join(landing, metadata), `${JSON.stringify(index, null, 2)}\n`);
}
