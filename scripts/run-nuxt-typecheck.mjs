import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { withTypecheckNodeHeap } from './typecheckNodeEnv.mjs';

/** @param {{argv?: string[], cwd?: string, env?: NodeJS.ProcessEnv}} options @returns {{cacheDir: string, cold: boolean, env: NodeJS.ProcessEnv, skipPrepare: boolean, workspaceDir: string}} */
export function resolveNuxtTypecheckRun({ argv = process.argv.slice(2), cwd = process.cwd(), env = process.env } = {}) {
    const cold = argv.includes('--cold') || env.EVB_TYPECHECK_COLD === '1' || env.EVB_GATE_NO_CACHE === '1';
    const workspaceArg = argv.find((argument) => !argument.startsWith('-'));
    const workspaceDir = workspaceArg ? path.resolve(cwd, workspaceArg) : cwd;
    const childEnv = /** @type {NodeJS.ProcessEnv} */ (withTypecheckNodeHeap(env));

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
    const skipPrepare = !cold && env.EVB_NUXT_PREPARED === '1' && existsSync(path.join(workspaceDir, '.nuxt', 'tsconfig.json'));

    return {
        cacheDir,
        cold,
        env: childEnv,
        skipPrepare,
        workspaceDir,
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
    const { cacheDir, cold, env, skipPrepare, workspaceDir } = resolveNuxtTypecheckRun();
    mkdirSync(cacheDir, { recursive: true });
    if (cold) {
        rmSync(path.resolve(cacheDir, 'nuxt.tsbuildinfo'), { force: true });
    }

    const nuxtBin = path.resolve(path.dirname(require.resolve('nuxt/package.json')), 'bin/nuxt.mjs');
    if (!process.argv.includes('--all')) {
        // Nuxt selects build mode for standalone workspaces with project references.
        return runNode([nuxtBin, 'typecheck'], workspaceDir, env);
    }

    const landingDir = path.join(workspaceDir, 'landing');
    const hasLandingWorkspace = existsSync(path.join(landingDir, 'tsconfig.json'));
    const skipLandingPrepare = !cold && env.EVB_NUXT_PREPARED === '1' && existsSync(path.join(landingDir, '.nuxt', 'tsconfig.app.json'));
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
    }
    if (hasLandingWorkspace && !skipLandingPrepare) {
        const landingPrepareResult = await runNode([nuxtBin, 'prepare'], landingDir, landingEnv);
        if (landingPrepareResult.code !== 0) {
            return landingPrepareResult;
        }
    }

    // All compilers read Nuxt declarations, so start them after generation.
    const vueTypecheck = runNode([vueTscBin, '--noEmit'], workspaceDir, { ...env, NODE_ENV: env.NODE_ENV || 'production' });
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
    const workspaceArgs = ['scripts/run-workspace-package-typecheck.mjs', '--all', ...(cold ? ['--cold'] : [])];
    const [vueResult, landingResult, workspaceResult] = await Promise.all([
        vueTypecheck,
        landingTypecheck,
        runNode(workspaceArgs, workspaceDir, process.env, workspaceOutput),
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
