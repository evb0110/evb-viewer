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
            ? ['evb-viewer-next', plan.helper, plan.legacyLauncher, 'THIRD-PARTY-NOTICES.txt'].filter(Boolean)
            : ['evb-engine', 'pdf-print-dialog'];
    const files = readdirSync(directory).sort();
    if (!['app', 'engine'].includes(part) || JSON.stringify(files) !== JSON.stringify(names.sort())) {
        throw new Error('Unexpected Mac payload contents for ' + part);
    }
    const hashes = files.map((name) => {
        const file = path.join(directory, name);
        const stat = lstatSync(file);
        if (!stat.isFile() || !stat.size) {
            throw new Error('Invalid Mac payload file ' + name);
        }
        return [name, createHash('sha256').update(readFileSync(file)).digest('hex')];
    });
    const binding = [
        env.GITHUB_RUN_ID,
        env.GITHUB_RUN_ATTEMPT,
        env.EVB_RELEASE_TARGET_SHA,
        plan.identity,
        plan.version,
        plan.platform,
        plan.arch,
        plan.expected.macTeam,
        part,
        hashes,
    ];
    return createHash('sha256').update(JSON.stringify(binding)).digest('hex');
}

export function verifyMacPrograms(plan, directory, app) {
    const read = (name, flag) => execFileSync(path.join(directory, name), [flag], { encoding: 'utf8', timeout: 15000 }).trim();
    verifyBuild(plan, 'evb-viewer-next', JSON.parse(read(app, '--build-info')));
    verifyBuild(plan, plan.helper, JSON.parse(read(plan.helper, '--build-info')));
    if (read(app, '--version') !== plan.version) {
        throw new Error('Wrong Mac viewer version');
    }
}

export function assembleMacParts(root, output, plan, env) {
    reserveOutput(output);
    for (const part of ['app', 'engine']) {
        const directory = path.join(root, part);
        if (macPartDigest(directory, part, plan, env) !== env['MAC_' + part.toUpperCase() + '_DIGEST']) {
            throw new Error('Mismatched Mac release input ' + part);
        }
        for (const name of readdirSync(directory)) {
            const file = path.join(output, name);
            copyFileSync(path.join(directory, name), file);
            chmodSync(file, name === 'THIRD-PARTY-NOTICES.txt' ? 0o644 : 0o755);
        }
    }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
    const [, , command, directory] = process.argv;
    const env = process.env;
    const plan = hostPackagePlan({ identity: env.EVB_RELEASE_IDENTITY, version: env.EVB_RELEASE_VERSION });
    if (command === 'assemble') {
        assembleMacParts(directory, path.join(env.RUNNER_TEMP, 'verified-mac'), plan, env);
    } else if (command === 'signed') {
        verifyMacPrograms(plan, directory, plan.executable);
    } else {
        if (execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim() !== env.EVB_RELEASE_TARGET_SHA) {
            throw new Error('Wrong Mac builder checkout');
        }
        if (command === 'app') {
            verifyMacPrograms(plan, directory, 'evb-viewer-next');
        }
        appendFileSync(env.GITHUB_OUTPUT, command + '=' + macPartDigest(directory, command, plan, env) + '\n');
    }
}
