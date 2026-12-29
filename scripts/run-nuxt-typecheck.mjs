import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { bookedWorkers, resolveHostResourceBudget } from './lib/host-resource-budget.mjs';
import { withTypecheckNodeHeap } from './typecheckNodeEnv.mjs';

const ROOT_AUTO_IMPORT_DIRS = ['app/components', 'app/composables', 'app/utils', 'server', 'shared'];
const LANDING_AUTO_IMPORT_DIRS = [
    'landing/app/components',
    'landing/app/composables',
    'landing/app/utils',
    'landing/server',
    'landing/shared',
];

/** @param {string} rootDir @param {string} baseDir @param {string[]} results */
function collectRelativeFiles(rootDir, baseDir, results) {
    if (!existsSync(rootDir)) {
        return;
    }
    for (const entry of readdirSync(rootDir, { withFileTypes: true })) {
        if (entry.name === 'node_modules' || entry.name === '.nuxt') {
            continue;
        }
        const fullPath = path.join(rootDir, entry.name);
        if (entry.isDirectory()) {
            collectRelativeFiles(fullPath, baseDir, results);
        } else if (entry.isFile() || entry.isSymbolicLink()) {
            results.push(path.relative(baseDir, fullPath).split(path.sep).join('/'));
        }
    }
}

/** @param {{workspaceDir: string, target?: 'root' | 'landing'}} options @returns {string} */
export function computeNuxtPrepareKey({ workspaceDir, target = 'root' }) {
    const hash = createHash('sha256');
    // Both apps generate their icon bundle module and its types from packages/icons.
    const sharedModuleFiles = ['packages/icons/nuxtModule.ts', 'packages/icons/iconBundle.ts'];
    const configFiles =
        target === 'landing'
            ? ['landing/nuxt.config.ts', 'pnpm-lock.yaml', 'package.json', ...sharedModuleFiles]
            : ['nuxt.config.ts', 'pnpm-lock.yaml', 'package.json', ...sharedModuleFiles];
    const autoImportDirs = target === 'landing' ? LANDING_AUTO_IMPORT_DIRS : ROOT_AUTO_IMPORT_DIRS;

    for (const relativeFile of configFiles) {
        hash.update(`file:${relativeFile}\0`);
        const absolutePath = path.join(workspaceDir, relativeFile);
        if (existsSync(absolutePath)) {
            hash.update('exists\0');
            hash.update(readFileSync(absolutePath));
        } else {
            hash.update('missing\0');
        }
        hash.update('\0');
    }

    for (const dir of autoImportDirs) {
        hash.update(`dir:${dir}\0`);
        /** @type {string[]} */
        const files = [];
        collectRelativeFiles(path.join(workspaceDir, dir), workspaceDir, files);
        files.sort();
        for (const file of files) {
            hash.update(`${file}\0`);
        }
    }

    return hash.digest('hex');
}

/** @param {string} filePath @param {string} content */
function writeTextFileAtomic(filePath, content) {
    mkdirSync(path.dirname(filePath), { recursive: true });
    const tempPath = `${filePath}.${process.pid}.${randomUUID()}.tmp`;
    try {
        writeFileSync(tempPath, content, 'utf8');
        renameSync(tempPath, filePath);
    } finally {
        rmSync(tempPath, { force: true });
    }
}

/** @param {string} keyPath @returns {string | null} */
function readStoredPrepareKey(keyPath) {
    if (!existsSync(keyPath)) {
        return null;
    }
    try {
        return readFileSync(keyPath, 'utf8').trim();
    } catch {
        return null;
    }
}

/**
 * @param {{argv?: string[], cwd?: string, env?: NodeJS.ProcessEnv, memoryBudgetMb?: number}} options
 * @returns {{
 *   cacheDir: string,
 *   cold: boolean,
 *   env: NodeJS.ProcessEnv,
 *   includeLanding: boolean,
 *   landingPrepareKey: string,
 *   landingPrepareKeyPath: string,
 *   parallelPhases: boolean,
 *   prepareKey: string,
 *   prepareKeyPath: string,
 *   runLanding: boolean,
 *   scoped: boolean,
 *   skipLandingPrepare: boolean,
 *   skipPrepare: boolean,
 *   workspaceDir: string,
 *   workspaceEnv: NodeJS.ProcessEnv,
 * }}
 */
export function resolveNuxtTypecheckRun({
    argv = process.argv.slice(2),
    cwd = process.cwd(),
    env = process.env,
    memoryBudgetMb = undefined,
} = {}) {
    const budget = resolveHostResourceBudget({
        env,
        ...(memoryBudgetMb !== undefined ? { memoryBudgetMb } : {}),
    });
    const cold = argv.includes('--cold') || env.EVB_TYPECHECK_COLD === '1' || env.EVB_GATE_NO_CACHE === '1';
    const scoped = argv.includes('--scoped');
    const includeLanding = argv.includes('--include-landing');
    const runLanding = !scoped || includeLanding;
    const slots = bookedWorkers(env, 'GOMAXPROCS');
    const vueWorkers = runLanding ? 2 : 1;
    const parallelPhases = budget.typecheckParallelPhases && (slots === null || slots > vueWorkers);
    const workspaceEnv = parallelPhases && slots !== null ? { ...env, GOMAXPROCS: String(slots - vueWorkers) } : env;
    const workspaceArg = argv.find((argument) => !argument.startsWith('-'));
    const workspaceDir = workspaceArg ? path.resolve(cwd, workspaceArg) : cwd;
    const childEnv = /** @type {NodeJS.ProcessEnv} */ (withTypecheckNodeHeap(env, budget.typecheckNodeHeapMb));

    // pnpm injects npm-specific config vars that newer npm versions warn about
    // when Nuxt shells out through npm internals during typecheck.
    for (const key of Object.keys(childEnv)) {
        if (key.startsWith('npm_config_') && key !== 'npm_config_user_agent') {
            Reflect.deleteProperty(childEnv, key);
        }
    }

    const cacheDir = path.resolve(workspaceDir, '.devkit', 'cache', 'typecheck');
    // `nuxi prepare` prepares Nitro, which empties Nitro's output directory.
    // Keep that away from nuxt-output, the renderer build Electron E2E loads.
    childEnv.EVB_NUXT_OUTPUT_DIR ??= path.join(cacheDir, 'nuxt-output');

    const prepareKeyPath = path.join(cacheDir, 'prepare-key');
    const landingPrepareKeyPath = path.join(cacheDir, 'prepare-key-landing');
    const prepareKey = computeNuxtPrepareKey({ workspaceDir, target: 'root' });
    const landingPrepareKey = runLanding ? computeNuxtPrepareKey({ workspaceDir, target: 'landing' }) : '';

    const hasRootTsconfig = existsSync(path.join(workspaceDir, '.nuxt', 'tsconfig.json'));
    const skipPrepare = !cold && hasRootTsconfig && (env.EVB_NUXT_PREPARED === '1' || readStoredPrepareKey(prepareKeyPath) === prepareKey);

    const hasLandingTsconfig = existsSync(path.join(workspaceDir, 'landing', '.nuxt', 'tsconfig.app.json'));
    const skipLandingPrepare =
        !cold &&
        hasLandingTsconfig &&
        (env.EVB_NUXT_PREPARED === '1' || (landingPrepareKey !== '' && readStoredPrepareKey(landingPrepareKeyPath) === landingPrepareKey));

    return {
        cacheDir,
        cold,
        env: childEnv,
        includeLanding,
        landingPrepareKey,
        landingPrepareKeyPath,
        parallelPhases,
        prepareKey,
        prepareKeyPath,
        runLanding,
        scoped,
        skipLandingPrepare,
        skipPrepare,
        workspaceDir,
        workspaceEnv,
    };
}

/** @typedef {{stream: NodeJS.WriteStream, chunk: Buffer}} ICompilerOutput */

/** @param {string[]} args @param {string} cwd @param {NodeJS.ProcessEnv} env @param {ICompilerOutput[]} [output] @returns {Promise<{code: number | null, signal: NodeJS.Signals | null}>} */
function runNode(args, cwd, env, output) {
    return new Promise((resolve, reject) => {
        const child = spawn(process.execPath, args, {
            cwd,
            env,
            stdio: output ? ['inherit', 'pipe', 'pipe'] : 'inherit',
        });
        if (output) {
            child.stdout?.on('data', (chunk) => output.push({ stream: process.stdout, chunk }));
            child.stderr?.on('data', (chunk) => output.push({ stream: process.stderr, chunk }));
        }
        child.once('error', reject);
        child.once('close', (code, signal) => resolve({ code, signal }));
    });
}

async function runTypecheck() {
    const require = createRequire(import.meta.url);
    const vueTscBin = require.resolve('vue-tsc/bin/vue-tsc.js');
    const {
        cacheDir,
        cold,
        env,
        landingPrepareKey,
        landingPrepareKeyPath,
        parallelPhases,
        prepareKey,
        prepareKeyPath,
        runLanding,
        skipLandingPrepare,
        skipPrepare,
        workspaceDir,
        workspaceEnv,
    } = resolveNuxtTypecheckRun();
    mkdirSync(cacheDir, { recursive: true });
    if (cold) {
        rmSync(path.resolve(cacheDir, 'nuxt.tsbuildinfo'), { force: true });
        rmSync(prepareKeyPath, { force: true });
        rmSync(landingPrepareKeyPath, { force: true });
    }

    const nuxtBin = path.resolve(path.dirname(require.resolve('nuxt/package.json')), 'bin/nuxt.mjs');
    if (!process.argv.includes('--all')) {
        // Nuxt selects build mode for standalone workspaces with project references.
        return runNode([nuxtBin, 'typecheck'], workspaceDir, env);
    }

    const landingDir = path.join(workspaceDir, 'landing');
    const hasLandingWorkspace = runLanding && existsSync(path.join(landingDir, 'tsconfig.json'));
    const landingEnv = {
        ...env,
        EVB_NUXT_OUTPUT_DIR: path.join(cacheDir, 'landing-nuxt-output'),
        NODE_ENV: env.NODE_ENV || 'production',
    };

    if (!skipPrepare) {
        const prepareResult = await runNode([nuxtBin, 'prepare'], workspaceDir, env);
        if (prepareResult.code !== 0) {
            return prepareResult;
        }
        writeTextFileAtomic(prepareKeyPath, `${prepareKey}\n`);
    }
    if (hasLandingWorkspace && !skipLandingPrepare) {
        const landingPrepareResult = await runNode([nuxtBin, 'prepare'], landingDir, landingEnv);
        if (landingPrepareResult.code !== 0) {
            return landingPrepareResult;
        }
        writeTextFileAtomic(landingPrepareKeyPath, `${landingPrepareKey}\n`);
    }
    if (process.argv.includes('--prepare-only')) {
        return {
            code: 0,
            signal: null,
        };
    }

    // All compilers read Nuxt declarations, so start them after generation.
    const vueEnv = { ...env, NODE_ENV: env.NODE_ENV || 'production' };
    const workspaceArgs = ['scripts/run-workspace-package-typecheck.mjs', '--all', ...(cold ? ['--cold'] : [])];

    if (!parallelPhases) {
        // Serialize on small CPU bookings or when the compiler peaks would stack
        // beyond a tight memory budget (root 1.2 GiB, landing 0.7 GiB, ts7 3.3 GiB).
        const vueResult = await runNode([vueTscBin, '--noEmit'], workspaceDir, vueEnv);
        if (vueResult.code !== 0) {
            return vueResult;
        }
        if (hasLandingWorkspace) {
            const landingResult = await runNode([vueTscBin, '--build', ...(cold ? ['--force'] : [])], landingDir, landingEnv);
            if (landingResult.code !== 0) {
                return landingResult;
            }
        }
        return runNode(workspaceArgs, workspaceDir, workspaceEnv);
    }

    const vueTypecheck = runNode([vueTscBin, '--noEmit'], workspaceDir, vueEnv);
    /** @type {ICompilerOutput[]} */
    const landingOutput = [];
    const landingTypecheck = hasLandingWorkspace
        ? runNode([vueTscBin, '--build', ...(cold ? ['--force'] : [])], landingDir, landingEnv, landingOutput)
        : Promise.resolve({
              code: 0,
              signal: null,
          });
    // Preserve the serial command's diagnostics and exit status when Vue fails.
    /** @type {ICompilerOutput[]} */
    const workspaceOutput = [];
    const [vueResult, landingResult, workspaceResult] = await Promise.all([
        vueTypecheck,
        landingTypecheck,
        runNode(workspaceArgs, workspaceDir, workspaceEnv, workspaceOutput),
    ]);
    if (vueResult.code !== 0) {
        return vueResult;
    }
    for (const { stream, chunk } of landingOutput) {
        stream.write(chunk);
    }
    if (landingResult.code !== 0) {
        return landingResult;
    }

    for (const { stream, chunk } of workspaceOutput) {
        stream.write(chunk);
    }
    return workspaceResult;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
    const { code, signal } = await runTypecheck();
    if (signal) {
        process.kill(process.pid, signal);
    } else {
        process.exitCode = code ?? 1;
    }
}
