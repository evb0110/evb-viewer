// The digest travels through a job output, independently of the files.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, chmodSync, copyFileSync, lstatSync, readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { hostPackagePlan, reserveOutput, verifyBuild } from './package-plan.mjs';

export function macPartDigest(directory, part, plan, env) {
    const names =
        part === 'app'
            ? [
                  'evb-viewer-next' + plan.extension,
                  plan.helper && plan.helper + plan.extension,
                  plan.legacyLauncher,
                  'THIRD-PARTY-NOTICES.txt',
              ].filter(Boolean)
            : plan.platform === 'darwin'
              ? ['evb-engine', 'pdf-print-dialog']
              : plan.platform === 'win32'
                ? ['evb-engine.exe', 'evb-windows-job-launcher.exe', 'vcruntime140.dll']
                : ['evb-engine'];
    const files = readdirSync(directory).sort();
    if (!['app', 'engine'].includes(part) || JSON.stringify(files) !== JSON.stringify(names.sort())) {
        throw new Error('Unexpected payload contents for ' + part);
    }
    const hashes = files.map((name) => {
        const file = path.join(directory, name);
        const stat = lstatSync(file);
        if (!stat.isFile() || !stat.size) {
            throw new Error('Invalid payload file ' + name);
        }
        return [name, createHash('sha256').update(readFileSync(file)).digest('hex')];
    });
    const binding = [
        env.GITHUB_RUN_ID,
        env.GITHUB_RUN_ATTEMPT,
        env.EVB_RELEASE_TARGET_SHA,
        plan.identity,
        // Engine binaries are version-independent (on Windows, package-windows.mjs stamps plan.version during packaging),
        // so incoming and outgoing paired rehearsal builds verify the same engine part digest.
        part === 'app' ? plan.version : null,
        plan.platform,
        plan.arch,
        plan.expected.macTeam,
        plan.expected.windowsPublisher,
        part,
        hashes,
    ];
    return createHash('sha256').update(JSON.stringify(binding)).digest('hex');
}

export function verifyMacPrograms(plan, directory, app) {
    const read = (name, flag) =>
        execFileSync(path.join(directory, name + plan.extension), [flag], {
            encoding: 'utf8',
            timeout: 15000,
            windowsHide: true,
        }).trim();
    verifyBuild(plan, 'evb-viewer-next', JSON.parse(read(app, '--build-info')));
    if (plan.helper) {
        verifyBuild(plan, plan.helper, JSON.parse(read(plan.helper, '--build-info')));
    }
    if (read(app, '--version') !== plan.version) {
        throw new Error('Wrong viewer version');
    }
}

export function assembleMacParts(root, output, plan, env) {
    reserveOutput(output);
    for (const part of ['app', 'engine']) {
        const directory = path.join(root, part);
        const expected = env['PART_' + part.toUpperCase() + '_DIGEST'] ?? env['MAC_' + part.toUpperCase() + '_DIGEST'];
        if (macPartDigest(directory, part, plan, env) !== expected) {
            throw new Error('Mismatched release input ' + part);
        }
        for (const name of readdirSync(directory)) {
            const file = path.join(output, name);
            copyFileSync(path.join(directory, name), file);
            if (plan.platform !== 'win32') {
                chmodSync(file, name === 'THIRD-PARTY-NOTICES.txt' ? 0o644 : 0o755);
            }
        }
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const [, , command, directory] = process.argv;
    const env = process.env;
    const plan = hostPackagePlan({ identity: env.EVB_RELEASE_IDENTITY, version: env.EVB_RELEASE_VERSION });
    if (command === 'assemble') {
        assembleMacParts(directory, path.join(env.RUNNER_TEMP, 'verified-parts'), plan, env);
    } else if (command === 'signed') {
        verifyMacPrograms(plan, directory, plan.executable);
    } else {
        if (execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim() !== env.EVB_RELEASE_TARGET_SHA) {
            throw new Error('Wrong builder checkout');
        }
        if (command === 'app') {
            verifyMacPrograms(plan, directory, 'evb-viewer-next');
        }
        const osKey = plan.platform === 'darwin' ? 'mac' : plan.platform === 'win32' ? 'win' : 'linux';
        appendFileSync(
            env.GITHUB_OUTPUT,
            `${env.JOB_PREFIX ?? ''}${osKey}_${plan.arch}_${command}=${macPartDigest(directory, command, plan, env)}\n`,
        );
    }
}
