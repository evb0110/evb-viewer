// Local release preflight. The UI validates the copy and the timeline during
// the Nuxt build. This checks the files they point at, without adding FFmpeg
// or ImageMagick to the public deployment's build dependencies.
import { strict as assert } from 'node:assert';
import { execFileSync } from 'node:child_process';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { tutorialFilmStem, tutorialGroups, tutorialLayouts, tutorialPrimaryLayout } from '../../shared/tutorials.ts';

const landing = resolve(import.meta.dirname, '../..');
const media = join(landing, 'app/tutorial-media');
const all = tutorialGroups.flatMap((group) => group.slugs);
const requested = process.argv.slice(2);
const slugs = requested.length ? requested : all;

if (requested.length === 0) {
    assert.deepEqual(readdirSync(media).sort(), all.map((slug) => slug + '.json').sort(), 'Missing or stale film manifest');
}

let movies = 0;
let total = 0;

function checkDetails(path, cues) {
    const file = path + '.details.webp';
    const bytes = readFileSync(file);
    assert.equal(bytes.toString('ascii', 8, 16), 'WEBPVP8L', file + ': not lossless WebP');
    const width = Math.max(...cues.map((c) => c.w));
    let height = 0;
    for (const crop of cues) {
        assert.equal(crop.top, height, file + ': out-of-sequence detail');
        height += crop.h;
    }
    const dimensions = execFileSync('magick', ['identify', '-format', '%wx%h', file], { encoding: 'utf8' });
    assert.equal(dimensions, width + 'x' + height, file + ': wrong strip dimensions');
}

function checkFilm(path, view) {
    const bytes = readFileSync(path + '.mp4');
    const moov = bytes.indexOf('moov');
    assert.ok(moov > 0 && moov < bytes.indexOf('mdat'), path + ': not a fast-start MP4');
    const { streams } = JSON.parse(
        execFileSync(
            'ffprobe',
            [
                '-v',
                'error',
                '-show_entries',
                'stream=codec_name,pix_fmt,width,height,nb_frames,avg_frame_rate,duration',
                '-of',
                'json',
                path + '.mp4',
            ],
            { encoding: 'utf8' },
        ),
    );
    assert.equal(streams.length, 1, path + ': expected a single silent video');
    const stream = streams[0];
    assert.equal(stream.codec_name, 'h264', path);
    assert.equal(stream.pix_fmt, 'yuv420p', path);
    assert.equal(stream.avg_frame_rate, '24/1', path);
    assert.equal(stream.width, view.width, path);
    assert.equal(stream.height, view.height, path);
    assert.equal(Number(stream.nb_frames), Math.round(view.duration * 24), path);
    assert.ok(Math.abs(Number(stream.duration) - view.duration) < 0.001, path + ': incorrect duration');
    const poster = execFileSync('magick', ['identify', '-format', '%m %wx%h', path + '.webp'], { encoding: 'utf8' });
    assert.equal(poster, 'WEBP ' + view.width + 'x' + view.height, path + ': invalid poster');
    movies++;
}

for (const slug of slugs) {
    assert.ok(all.includes(slug), 'Unknown tutorial: ' + slug);
    const dir = join(landing, 'public/films', slug);
    const films = JSON.parse(readFileSync(join(media, slug + '.json'), 'utf8'));
    const expected = [];
    assert.ok(films[tutorialPrimaryLayout(slug)], slug + ': missing primary layout');
    for (const [layout, view] of Object.entries(films)) {
        assert.ok(tutorialLayouts.includes(layout), slug + ': unknown layout ' + layout);
        if (view.ruDetails) {
            assert.ok(view.ru, slug + ': Russian detail data requires ru flag');
        }
        for (const russian of view.ru ? [false, true] : [false]) {
            const stem = tutorialFilmStem(layout, russian);
            checkFilm(join(dir, stem), view);
            checkDetails(join(dir, stem), russian && view.ruDetails ? view.ruDetails : view.details);
            expected.push(stem + '.mp4', stem + '.webp', stem + '.details.webp');
        }
    }
    if (slug === 'clean-scans') {
        expected.push('v2-wide.webp', 'v2-wide-ru.webp');
    }
    assert.deepEqual(readdirSync(dir).sort(), expected.sort(), slug + ': missing or obsolete media');
    const size = expected.reduce((sum, file) => sum + statSync(join(dir, file)).size, 0);
    total += size;
    console.log(slug + ': ' + size + ' bytes');
}
console.log(slugs.length + ' guides, ' + movies + ' silent videos, ' + total + ' media bytes including stills.');
