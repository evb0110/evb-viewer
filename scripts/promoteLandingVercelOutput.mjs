import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { buildSync } from 'esbuild';
import { fileURLToPath, pathToFileURL } from 'node:url';

const defaultProjectRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

export function promoteLandingVercelOutput(projectRoot = defaultProjectRoot) {
    const landingOutputRoot = path.join(projectRoot, 'landing', '.vercel', 'output');
    const landingConfigPath = path.join(landingOutputRoot, 'config.json');
    const rootOutputRoot = path.join(projectRoot, '.vercel', 'output');

    if (!existsSync(landingConfigPath)) {
        throw new Error(`Landing build did not produce ${landingConfigPath}.`);
    }

    rmSync(rootOutputRoot, {
        force: true,
        recursive: true,
    });
    mkdirSync(path.dirname(rootOutputRoot), { recursive: true });
    cpSync(landingOutputRoot, rootOutputRoot, {
        force: true,
        recursive: true,
        verbatimSymlinks: true,
    });

    // Negotiate the bare root before Vercel serves its prerendered English HTML.
    const middleware = path.join(rootOutputRoot, 'functions', 'locale.func');
    mkdirSync(middleware, { recursive: true });
    buildSync({
        entryPoints: [path.join(projectRoot, 'landing', 'localeMiddleware.ts')],
        bundle: true,
        format: 'esm',
        outfile: path.join(middleware, 'index.js'),
    });
    writeFileSync(path.join(middleware, '.vc-config.json'), JSON.stringify({ runtime: 'edge', entrypoint: 'index.js' }));
    const config = JSON.parse(readFileSync(landingConfigPath, 'utf8'));
    config.routes.unshift({ src: '^/$', middlewarePath: 'locale', continue: true });
    writeFileSync(path.join(rootOutputRoot, 'config.json'), JSON.stringify(config));
}

const isMain = process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isMain) {
    promoteLandingVercelOutput();
}
