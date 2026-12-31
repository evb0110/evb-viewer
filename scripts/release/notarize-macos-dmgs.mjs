import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync } from 'node:fs';
import { basename, join, resolve } from 'node:path';

const DMG_EXTENSION = '.dmg';

/** @typedef {{env?: NodeJS.ProcessEnv, stdio?: import('node:child_process').StdioOptions}} ISpawnOptions */
/** @typedef {{ok: boolean, output: string}} ICommandResult */
/** @typedef {{id?: string, status?: string}} INotaryResponse */
/** @typedef {{artifactsDir?: string, env?: NodeJS.ProcessEnv, platform?: string, projectRoot?: string}} INotarizeMacDmgOptions */

/** @param {string} command @param {string[]} args @param {ISpawnOptions} [options] */
function runCommand(command, args, options = {}) {
    const result = spawnSync(command, args, {
        encoding: 'utf8',
        env: options.env ?? process.env,
        stdio: options.stdio ?? ['ignore', 'pipe', 'pipe'],
    });

    if (result.status !== 0) {
        const output = [result.stdout, result.stderr].filter(Boolean).join('\n').trim();
        throw new Error(`Command failed (${command} ${args.join(' ')}): ${output}`);
    }

    return `${result.stdout ?? ''}${result.stderr ?? ''}`;
}

/** @param {string} command @param {string[]} args @param {ISpawnOptions} [options] */
function tryRunCommand(command, args, options = {}) {
    const result = spawnSync(command, args, {
        encoding: 'utf8',
        env: options.env ?? process.env,
        stdio: ['ignore', 'pipe', 'pipe'],
    });
    return {
        ok: result.status === 0,
        output: `${result.stdout ?? ''}${result.stderr ?? ''}`,
    };
}

/** @param {string} output @param {string} context @returns {INotaryResponse} */
function parseNotaryJson(output, context) {
    try {
        return JSON.parse(output);
    } catch (error) {
        throw new Error(`${context} returned non-JSON output: ${output}`, { cause: error });
    }
}

/** @param {NodeJS.ProcessEnv} env */
function hasNotaryCredentials(env) {
    return Boolean(env.APPLE_API_KEY && env.APPLE_API_KEY_ID && env.APPLE_API_ISSUER);
}

/** @param {NodeJS.ProcessEnv} env */
function getNotaryCredentialArgs(env) {
    if (!env.APPLE_API_KEY || !env.APPLE_API_KEY_ID || !env.APPLE_API_ISSUER) {
        throw new Error('Apple notarization credentials are required');
    }
    return ['--key', env.APPLE_API_KEY, '--key-id', env.APPLE_API_KEY_ID, '--issuer', env.APPLE_API_ISSUER];
}

/** @param {string} rootDir @param {number} [depth] @returns {string | null} */
function findFirstAppBundle(rootDir, depth = 0) {
    if (depth > 4 || !existsSync(rootDir)) {
        return null;
    }

    for (const entry of readdirSync(rootDir, { withFileTypes: true })) {
        const entryPath = join(rootDir, entry.name);
        if (entry.isDirectory() && entry.name.endsWith('.app')) {
            return entryPath;
        }
        if (entry.isDirectory()) {
            const nestedMatch = findFirstAppBundle(entryPath, depth + 1);
            if (nestedMatch) {
                return nestedMatch;
            }
        }
    }

    return null;
}

/** @param {string} artifactsDir @param {NodeJS.ProcessEnv} env */
function resolveDmgSigningIdentity(artifactsDir, env) {
    if (env.CSC_NAME?.trim()) {
        return env.CSC_NAME.trim();
    }

    const appPath = findFirstAppBundle(artifactsDir);
    if (appPath) {
        const metadata = runCommand('codesign', ['-dv', '--verbose=4', appPath], { env });
        const authorityMatch = metadata.match(/^Authority=(Developer ID Application:.+)$/mu);
        if (authorityMatch) {
            const authority = authorityMatch[1];
            if (authority !== undefined) {
                return authority.trim();
            }
        }
    }

    const identities = tryRunCommand('security', ['find-identity', '-v', '-p', 'codesigning'], { env });
    const identityMatch = identities.output.match(/\)\s+([A-Fa-f0-9]{40})\s+"Developer ID Application:[^"]+"/u);
    return identityMatch?.[1] ?? null;
}

/** @param {string} dmgPath @param {string | null} signingIdentity @param {NodeJS.ProcessEnv} env */
function ensureSignedDmg(dmgPath, signingIdentity, env) {
    const signatureMetadata = tryRunCommand('codesign', ['-dv', '--verbose=4', dmgPath], { env });
    if (signatureMetadata.ok && /^Authority=Developer ID Application:/mu.test(signatureMetadata.output)) {
        return;
    }

    if (!signingIdentity) {
        throw new Error(`Cannot sign ${dmgPath}; no Developer ID Application identity found`);
    }

    process.stdout.write(`[mac-dmg] Signing ${basename(dmgPath)}.\n`);
    runCommand('codesign', ['--force', '--sign', signingIdentity, '--timestamp', dmgPath], {
        env,
        stdio: 'inherit',
    });
}

/** @param {string} dmgPath @param {NodeJS.ProcessEnv} env */
function notarizeAndStapleDmg(dmgPath, env) {
    const existingTicket = tryRunCommand('xcrun', ['stapler', 'validate', dmgPath], { env });
    if (existingTicket.ok) {
        process.stdout.write(`[mac-dmg] ${basename(dmgPath)} already has a valid stapled ticket.\n`);
        return;
    }

    process.stdout.write(`[mac-dmg] Submitting ${basename(dmgPath)} to Apple notary service.\n`);
    const submission = parseNotaryJson(
        runCommand(
            'xcrun',
            ['notarytool', 'submit', dmgPath, ...getNotaryCredentialArgs(env), '--output-format', 'json', '--no-progress'],
            { env },
        ),
        'notarytool submit',
    );
    if (!submission.id) {
        throw new Error(`notarytool submit did not return a submission id: ${JSON.stringify(submission)}`);
    }

    process.stdout.write(`[mac-dmg] Waiting for notarization submission ${submission.id}.\n`);
    const notarization = waitForNotarization(submission.id, env);
    if (notarization.status !== 'Accepted') {
        throw new Error(`Notarization submission ${submission.id} finished with status ${notarization.status}`);
    }

    process.stdout.write(`[mac-dmg] Stapling ${basename(dmgPath)}.\n`);
    runCommand('xcrun', ['stapler', 'staple', dmgPath], {
        env,
        stdio: 'inherit',
    });
    runCommand('xcrun', ['stapler', 'validate', dmgPath], {
        env,
        stdio: 'inherit',
    });
}

/** @param {string} submissionId @param {NodeJS.ProcessEnv} env @returns {INotaryResponse} */
function waitForNotarization(submissionId, env) {
    const args = [...getNotaryCredentialArgs(env), '--output-format', 'json', '--no-progress'];

    for (let attempt = 1; attempt <= 4; attempt += 1) {
        const waitResult = tryRunCommand('xcrun', ['notarytool', 'wait', submissionId, ...args, '--timeout', '8m'], { env });
        if (waitResult.ok) {
            return parseNotaryJson(waitResult.output, 'notarytool wait');
        }

        const infoResult = tryRunCommand('xcrun', ['notarytool', 'info', submissionId, ...args], { env });
        if (infoResult.ok) {
            const info = parseNotaryJson(infoResult.output, 'notarytool info');
            if (info.status && info.status !== 'In Progress') {
                if (info.status === 'Invalid') {
                    const logResult = tryRunCommand('xcrun', ['notarytool', 'log', submissionId, ...args], { env });
                    throw new Error(`Notarization submission ${submissionId} was Invalid: ${logResult.output}`);
                }
                return info;
            }
        }

        if (attempt === 4) {
            throw new Error(`Timed out waiting for notarization submission ${submissionId}: ${waitResult.output}`);
        }
        process.stdout.write(`[mac-dmg] Notary wait attempt ${attempt} timed out; retrying ${submissionId}.\n`);
    }

    throw new Error(`Timed out waiting for notarization submission ${submissionId}`);
}

/** @param {INotarizeMacDmgOptions} [options] */
export function notarizeMacDmgArtifacts({
    artifactsDir = 'release',
    env = process.env,
    platform = process.platform,
    projectRoot = process.cwd(),
} = {}) {
    const resolvedArtifactsDir = resolve(projectRoot, artifactsDir);
    if (platform !== 'darwin') {
        process.stdout.write('[mac-dmg] Skipping DMG notarization on non-macOS host.\n');
        return {
            processed: 0,
            skipped: true,
        };
    }
    if (!existsSync(resolvedArtifactsDir)) {
        process.stdout.write(`[mac-dmg] Skipping DMG notarization; ${artifactsDir}/ does not exist.\n`);
        return {
            processed: 0,
            skipped: true,
        };
    }
    if (!hasNotaryCredentials(env)) {
        process.stdout.write('[mac-dmg] APPLE_API_KEY/APPLE_API_KEY_ID/APPLE_API_ISSUER not set; skipping DMG notarization.\n');
        return {
            processed: 0,
            skipped: true,
        };
    }

    const dmgPaths = readdirSync(resolvedArtifactsDir)
        .filter((fileName) => fileName.endsWith(DMG_EXTENSION))
        .map((fileName) => join(resolvedArtifactsDir, fileName))
        .sort();
    if (dmgPaths.length === 0) {
        process.stdout.write('[mac-dmg] No DMG artifacts found; nothing to notarize.\n');
        return {
            processed: 0,
            skipped: true,
        };
    }

    const signingIdentity = resolveDmgSigningIdentity(resolvedArtifactsDir, env);
    for (const dmgPath of dmgPaths) {
        ensureSignedDmg(dmgPath, signingIdentity, env);
        notarizeAndStapleDmg(dmgPath, env);
    }

    return {
        processed: dmgPaths.length,
        skipped: false,
    };
}
