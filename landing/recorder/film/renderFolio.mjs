// Offline only. Compile one approved scene once and use the cpp-renderer studio
// binary's raw RGBA output for all camera positions, not a new build per frame.
import { execFileSync } from 'node:child_process';
import { mkdirSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const recorder = fileURLToPath(new URL('../', import.meta.url));
const studio = path.join(process.env.CPP_RENDERER ?? path.join(homedir(), '.agents/skills/cpp-renderer'), 'scripts');
const folder = path.resolve(recorder, '../../.devkit/films/folio');
const textures = path.join(folder, 'textures');
const program = path.join(folder, 'studio');
const width = 1920;
const height = 1200;
const run = (tool, args) => execFileSync(tool, args, { stdio: 'inherit', env: { ...process.env, FOLIO_TEXTURES: textures } });

mkdirSync(textures, { recursive: true });
run('pdfimages', ['-j', path.join(recorder, 'documents/noldeke-1880-raw-scan.pdf'), path.join(textures, 'page')]);
for (const number of [0, 3]) {
    run('ffmpeg', [
        '-v',
        'error',
        '-y',
        '-i',
        path.join(textures, `page-00${number}.jpg`),
        '-pix_fmt',
        'rgb24',
        '-f',
        'rawvideo',
        path.join(textures, `${number}.rgb`),
    ]);
}
run(process.env.CXX ?? 'c++', [
    '-std=c++17',
    '-O3',
    '-pthread',
    '-Wall',
    '-Wextra',
    '-I',
    studio,
    path.join(recorder, 'film/folio.cpp'),
    path.join(studio, 'studio.cpp'),
    '-o',
    program,
]);

// Log-space dolly: the camera moves quickly in the middle and settles
// precisely over the first scan before the EVB toolbar appears.
for (let frame = 0; frame <= 42; frame++) {
    const t = frame / 42;
    const ratio = 4.86 / ((800 * 2.25) / 1240);
    const pose = (ratio ** (t * t * (3 - 2 * t)) - 1) / (ratio - 1);
    const target = path.join(folder, `page-${String(frame).padStart(2, '0')}.rgba`);
    console.log(`Folio ${frame}/42`);
    run(program, [String(width), String(height), frame === 0 ? '4' : '2', '7', '42', target, `pose=${pose}`]);
    if (statSync(target).size !== width * height * 4) {
        throw new Error(`Incomplete frame ${target}`);
    }
}
