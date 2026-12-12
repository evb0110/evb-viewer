import { getCliErrorMessage } from './lib/cli-error.mjs';
import { spawn } from 'node:child_process';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const currentDir = path.dirname(fileURLToPath(import.meta.url));
const projectRoot = path.resolve(currentDir, '..');
const buildLogPath = path.join(projectRoot, '.tmp', 'build.log');
const STRICT_BUILD_NODE_OPTIONS = '--max-old-space-size=6144';
const strictBuildNuxtArtifactsDir = path.join(projectRoot, '.devkit', 'cache', 'strict-build');

/** @typedef {import('node:child_process').SpawnOptions & {preserveExistingBuildLog?: boolean}} IBuildSpawnOptions */
/** @typedef {Error & {output: string, preserveExistingBuildLog?: boolean}} IBuildError */

/** @param {string[]} args @param {NodeJS.Platform} [platform] */
export function getPnpmInvocation(args, platform = process.platform) {
    if (platform === 'win32') {
        return {
            command: 'cmd.exe',
            args: ['/d', '/s', '/c', 'pnpm', ...args],
        };
    }

    return {
        command: 'pnpm',
        args,
    };
}

/** @param {NodeJS.ProcessEnv} [env] @returns {NodeJS.ProcessEnv} */
export function getStrictBuildEnv(env = process.env) {
    const nodeOptions = env.NODE_OPTIONS?.trim();
    const hasHeapLimit = nodeOptions ? /(?:^|\s)--max-old-space-size(?:=|\s)/u.test(nodeOptions) : false;

    return {
        ...env,
        NODE_OPTIONS: hasHeapLimit ? nodeOptions : [nodeOptions, STRICT_BUILD_NODE_OPTIONS].filter(Boolean).join(' '),
        EVB_NUXT_BUILD_DIR: env.EVB_NUXT_BUILD_DIR ?? path.join(strictBuildNuxtArtifactsDir, 'nuxt-build'),
        EVB_NUXT_VITE_CACHE_DIR: env.EVB_NUXT_VITE_CACHE_DIR ?? path.join(strictBuildNuxtArtifactsDir, 'vite-cache'),
    };
}

export const STRICT_BUILD_SCRIPT_NAME = 'build:desktop';

/** @param {string[]} [argv] @returns {string[]} */
export function parseStrictBuildScripts(argv = process.argv.slice(2)) {
    const stepsIndex = argv.indexOf('--steps');
    if (stepsIndex === -1) {
        if (argv.length > 0) {
            throw new Error(`Unsupported run-build-strict arguments: ${argv.join(' ')}`);
        }
        return [STRICT_BUILD_SCRIPT_NAME];
    }
    const scripts = argv.slice(stepsIndex + 1).filter(Boolean);
    if (stepsIndex !== 0 || scripts.length === 0 || scripts.some((script) => script.startsWith('-'))) {
        throw new Error('Usage: node scripts/run-build-strict.mjs [--steps <script>...]');
    }
    return scripts;
}
const COLLAPSED_WARNING_PATTERNS = [
    /\b(?:WARN|\[warn\])\s+\[plugin @tailwindcss\/vite:generate:build\] Sourcemap is likely to be incorrect: a plugin \(@tailwindcss\/vite:generate:build\) was used to transform files, but didn't generate a sourcemap for the transformation\. Consult the plugin documentation for help(?: \(x\d+\))?$/u,
];

/** @param {string} line @returns {boolean} */
function isCollapsedWarning(line) {
    return COLLAPSED_WARNING_PATTERNS.some((pattern) => pattern.test(line.trim()));
}

/** @param {(chunk: string) => void} write */
function createLineFilter(write) {
    let buffered = '';
    let collapsedWarningCount = 0;
    let lastCollapsedWarning = false;
    let pendingBlankLines = '';

    /** @param {string} line */
    const flushLine = (line) => {
        if (line.trim().length === 0) {
            pendingBlankLines += line;
            return;
        }

        if (isCollapsedWarning(line)) {
            collapsedWarningCount += 1;
            lastCollapsedWarning = true;
            pendingBlankLines = '';
            return;
        }

        if (!lastCollapsedWarning) {
            write(pendingBlankLines);
        }
        pendingBlankLines = '';
        lastCollapsedWarning = false;
        write(line);
    };

    return {
        /** @param {string} chunk */
        push(chunk) {
            buffered += chunk;
            const lines = buffered.split(/\r?\n/u);
            buffered = lines.pop() ?? '';

            for (const line of lines) {
                flushLine(`${line}\n`);
            }
        },
        flush() {
            if (buffered.length > 0) {
                flushLine(buffered);
                buffered = '';
            }
            if (!lastCollapsedWarning) {
                write(pendingBlankLines);
            }
            pendingBlankLines = '';

            return collapsedWarningCount;
        },
    };
}

/** @param {string} command @param {string[]} args @param {IBuildSpawnOptions} options @returns {Promise<string>} */
function run(command, args, options = {}) {
    const { preserveExistingBuildLog = false, ...spawnOptions } = options;

    return new Promise((resolve, reject) => {
        const child = spawn(command, args, {
            cwd: projectRoot,
            env: process.env,
            stdio: ['ignore', 'pipe', 'pipe'],
            ...spawnOptions,
        });

        let output = '';
        const stdoutFilter = createLineFilter((line) => process.stdout.write(line));
        const stderrFilter = createLineFilter((line) => process.stderr.write(line));

        child.stdout?.setEncoding('utf8');
        child.stderr?.setEncoding('utf8');

        /** @param {string} chunk */
        const handleStdout = (chunk) => {
            output += chunk;
            stdoutFilter.push(chunk);
        };
        /** @param {string} chunk */
        const handleStderr = (chunk) => {
            output += chunk;
            stderrFilter.push(chunk);
        };
        child.stdout?.on('data', handleStdout);
        child.stderr?.on('data', handleStderr);

        child.on('error', reject);
        child.on('close', (code, signal) => {
            const collapsedWarnings = stdoutFilter.flush() + stderrFilter.flush();
            if (collapsedWarnings > 0) {
                process.stderr.write(
                    `Collapsed ${collapsedWarnings} known Tailwind sourcemap warning(s); see .tmp/build.log for full build output.\n`,
                );
            }

            if (code === 0) {
                resolve(output);
                return;
            }

            const error = /** @type {IBuildError} */ (
                new Error(
                    signal
                        ? `${command} ${args.join(' ')} exited after signal ${signal}`
                        : `${command} ${args.join(' ')} exited with status ${code ?? 1}`,
                )
            );
            error.output = output;
            error.preserveExistingBuildLog = preserveExistingBuildLog;
            reject(error);
        });
    });
}

/** @param {unknown} error @returns {error is IBuildError} */
function isBuildError(error) {
    return typeof error === 'object' && error !== null && 'output' in error && typeof error.output === 'string';
}

/** @param {unknown} error @returns {boolean} */
export function shouldWriteErrorOutputToBuildLog(error) {
    return isBuildError(error) && error.output.length > 0 && !error.preserveExistingBuildLog;
}

/** @param {NodeJS.ProcessEnv} strictEnv @returns {Promise<string>} */
async function runParallelDesktopStrictBuild(strictEnv) {
    let combinedOutput = '';
    const runChecked = async (/** @type {string} */ command, /** @type {string[]} */ args) => {
        try {
            combinedOutput += await run(command, args, { env: strictEnv });
        } catch (error) {
            if (isBuildError(error) && !error.preserveExistingBuildLog && combinedOutput.length > 0) {
                error.output = `${combinedOutput}${error.output}`;
            }
            throw error;
        }
    };

    // Phase 1: stage WASM and committed build artifacts before compiling bundles.
    await runChecked(process.execPath, ['scripts/ensure-wasm-artifacts.mjs']);
    const generateInvocation = getPnpmInvocation(['run', 'generate:build-artifacts']);
    await runChecked(generateInvocation.command, generateInvocation.args);

    // Phase 2: build disjoint output roots in parallel:
    // nuxi build -> nuxt-output/, build:electron -> dist-electron/, build:native -> .tmp/windows-job-launcher/.
    const nuxiInvocation = getPnpmInvocation(['exec', 'nuxi', 'build']);
    const electronInvocation = getPnpmInvocation(['run', 'build:electron']);
    const nativeInvocation = getPnpmInvocation(['run', 'build:native']);
    const parallelResults = await Promise.allSettled([
        run(nuxiInvocation.command, nuxiInvocation.args, { env: strictEnv }),
        run(electronInvocation.command, electronInvocation.args, { env: strictEnv }),
        run(nativeInvocation.command, nativeInvocation.args, { env: strictEnv }),
    ]);
    /** @type {unknown[]} */
    const failures = [];
    for (const result of parallelResults) {
        if (result.status === 'fulfilled') {
            combinedOutput += result.value;
        } else {
            if (isBuildError(result.reason) && result.reason.output.length > 0) {
                combinedOutput += result.reason.output;
            }
            failures.push(result.reason);
        }
    }
    if (failures.length > 0) {
        const primary = failures[0];
        if (isBuildError(primary) && !primary.preserveExistingBuildLog) {
            primary.output = combinedOutput;
        }
        throw primary;
    }

    // Phase 3: sourcemap upload, artifact pruning, and web deploy verification.
    await runChecked(process.execPath, ['scripts/upload-sentry-sourcemaps.mjs']);
    await runChecked(process.execPath, ['scripts/prune-build-artifacts.mjs']);
    await runChecked(process.execPath, ['scripts/check-web-deploy-assets.mjs']);
    return combinedOutput;
}

/** @param {string[]} [argv] @returns {Promise<void>} */
async function main(argv = process.argv.slice(2)) {
    mkdirSync(path.dirname(buildLogPath), { recursive: true });
    const scripts = parseStrictBuildScripts(argv);
    const strictEnv = getStrictBuildEnv();
    let combinedOutput = '';
    if (scripts.length === 1 && scripts[0] === STRICT_BUILD_SCRIPT_NAME) {
        combinedOutput = await runParallelDesktopStrictBuild(strictEnv);
    } else {
        try {
            for (const scriptName of scripts) {
                const buildInvocation = getPnpmInvocation(['run', scriptName]);
                combinedOutput += await run(buildInvocation.command, buildInvocation.args, { env: strictEnv });
            }
        } catch (error) {
            if (isBuildError(error) && !error.preserveExistingBuildLog && combinedOutput.length > 0) {
                error.output = `${combinedOutput}${error.output}`;
            }
            throw error;
        }
    }
    writeFileSync(buildLogPath, combinedOutput);
    await run('node', ['scripts/check-build-warnings.mjs', '.tmp/build.log'], { preserveExistingBuildLog: true });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    /** @param {unknown} error */
    main().catch((error) => {
        if (shouldWriteErrorOutputToBuildLog(error)) {
            mkdirSync(path.dirname(buildLogPath), { recursive: true });
            writeFileSync(buildLogPath, error.output);
        }

        console.error(getCliErrorMessage(error));
        process.exit(1);
    });
}
