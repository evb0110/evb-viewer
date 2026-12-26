/**
 * Runs the update code of a released Electron version in plain Node against the private feed: its own
 * `electron/updates.ts` and its own electron-updater, bundled from the release tag. Only three things are
 * supplied from outside: Electron's API (frozenClientProcess.mjs), the answer of `codesign`, and the start of
 * the installer, which is recorded instead of done. The addresses are replaced as in predecessorFeedConfig.mjs.
 */
import { execFileSync, spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import * as v from 'valibot';
import { predecessorReplacements, productionMarkersIn, rewriteBundleText } from './predecessorFeedConfig.mjs';

const ROOT = fileURLToPath(new URL('../../../', import.meta.url));
const here = (name: string) => fileURLToPath(new URL(name, import.meta.url));

export async function freezeClient(tag: string, origin: string, workDir: string) {
    const commit = execFileSync('git', ['rev-parse', '--verify', `${tag}^{commit}`], { cwd: ROOT, encoding: 'utf8' }).trim();
    const source = mkdtempSync(join(workDir, 'source-'));
    const archive = execFileSync('git', ['archive', commit, 'electron', 'packages', 'package.json', 'tsconfig.base.json'], {
        cwd: ROOT,
        maxBuffer: 1024 ** 3,
    });
    execFileSync('tar', ['-x', '-C', source], { input: archive });
    symlinkSync(join(ROOT, 'node_modules'), join(source, 'node_modules'));
    const bundled = await build({
        stdin: {
            contents: "export * from '@electron/updates';",
            loader: 'ts',
            resolveDir: source,
        },
        tsconfig: join(source, 'tsconfig.base.json'),
        absWorkingDir: source,
        bundle: true,
        platform: 'node',
        format: 'cjs',
        target: 'node22',
        external: ['@sentry/*'],
        define: { 'import.meta.url': 'bundleUrl', 'import.meta.dirname': '__dirname' },
        banner: { js: 'const bundleUrl = require("node:url").pathToFileURL(__filename).href;' },
        minifyWhitespace: true,
        write: false,
        logLevel: 'error',
        plugins: [
            {
                name: 'outside-world',
                setup(context) {
                    context.onResolve({ filter: /^electron$/ }, () => ({ path: 'electron', namespace: 'outside' }));
                    context.onResolve({ filter: /\/checkMacCodeSignature$/ }, () => ({ path: 'codesign', namespace: 'outside' }));
                    context.onLoad({ filter: /.*/, namespace: 'outside' }, ({ path }) => ({
                        contents:
                            path === 'electron'
                                ? 'module.exports = globalThis.frozenElectron'
                                : 'export const checkMacCodeSignature = async () => true',
                    }));
                },
            },
        ],
    });
    const text = rewriteBundleText(bundled.outputFiles[0]?.text ?? '', predecessorReplacements(origin)).text;
    const leftovers = productionMarkersIn(text);
    if (leftovers.length) {
        throw new Error(`The frozen client still knows real addresses: ${leftovers.join(', ')}`);
    }
    const file = join(workDir, 'client.cjs');
    writeFileSync(file, text);
    rmSync(source, { recursive: true, force: true });
    return file;
}

const answerSchema = v.object({
    phase: v.string(),
    version: v.nullable(v.string()),
    reason: v.nullish(v.string()),
    message: v.nullish(v.string()),
    started: v.optional(v.boolean()),
    /** What the client handed over to be installed, in hex SHA-256 of the file. */
    installed: v.nullable(v.string()),
});
export type TClientAnswer = v.InferOutput<typeof answerSchema>;

export interface IFrozenClientOptions {
    readonly platform: 'win32' | 'darwin' | 'linux';
    readonly arch: 'x64' | 'arm64';
    readonly version: string;
    readonly osRelease?: string;
}

export function startFrozenClient(bundle: string, workDir: string, options: IFrozenClientOptions) {
    const home = mkdtempSync(join(workDir, 'client-'));
    mkdirSync(join(home, 'EVB Viewer.app/Contents/MacOS'), { recursive: true });
    const child = spawn(process.execPath, [here('./frozenClientProcess.mjs'), resolve(bundle), home, JSON.stringify(options)], {
        stdio: ['pipe', 'pipe', 'pipe'],
        env: { PATH: process.env.PATH ?? '', HOME: home, LOCALAPPDATA: home, TMPDIR: home },
    });
    let errors = '';
    child.stderr.setEncoding('utf8').on('data', (text: string) => (errors += text));
    const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    async function ask(command: 'check' | 'download' | 'install'): Promise<TClientAnswer> {
        child.stdin.write(`${command}\n`);
        for (;;) {
            const { value, done } = await lines.next();
            if (done) {
                throw new Error(`The frozen client ended during "${command}": ${errors}`);
            }
            if (String(value).startsWith('answer ')) {
                return v.parse(answerSchema, JSON.parse(String(value).slice(7)));
            }
            errors += `${value}\n`;
        }
    }
    return {
        check: () => ask('check'),
        download: () => ask('download'),
        install: () => ask('install'),
        log: () => errors,
        async stop() {
            const ended = new Promise((done) => child.once('exit', done));
            child.kill('SIGKILL');
            await ended;
            rmSync(home, { recursive: true, force: true });
        },
    };
}
