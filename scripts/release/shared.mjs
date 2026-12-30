import { run } from './command-runner.mjs';

/** @typedef {(command: string, args: string[], options?: import('node:child_process').ExecFileSyncOptions) => string} TCommandRunner */

/** @param {string} commitSha @param {{runCommand?: TCommandRunner, fetchParent?: boolean}} [options] */
export function getCommitParentSha(commitSha, { runCommand = run, fetchParent = true } = {}) {
    try {
        return runCommand('git', ['rev-parse', '--verify', '--quiet', `${commitSha}^`]);
    } catch (error) {
        if (!fetchParent) {
            throw error;
        }

        runCommand('git', ['fetch', '--depth=2', 'origin', commitSha], { stdio: 'inherit' });

        return runCommand('git', ['rev-parse', '--verify', '--quiet', `${commitSha}^`]);
    }
}

/** @param {string} parentSha @param {string} commitSha @param {{runCommand?: TCommandRunner}} [options] */
export function isVersionOnlyPackageCommit(parentSha, commitSha, { runCommand = run } = {}) {
    const numstat = runCommand('git', ['diff', '--numstat', parentSha, commitSha]).trim();
    if (!/^1\s+1\s+package\.json$/u.test(numstat)) {
        return false;
    }

    const diff = runCommand('git', ['diff', '-U0', parentSha, commitSha, '--', 'package.json']);
    const removedLines = diff.split('\n').filter((line) => line.startsWith('-') && !line.startsWith('---'));
    const addedLines = diff.split('\n').filter((line) => line.startsWith('+') && !line.startsWith('+++'));
    const removedVersion = removedLines[0] ?? '';
    const addedVersion = addedLines[0] ?? '';

    return (
        removedLines.length === 1 &&
        addedLines.length === 1 &&
        /^-\s*"version"\s*:\s*"[^"]+"\s*,?$/u.test(removedVersion) &&
        /^\+\s*"version"\s*:\s*"[^"]+"\s*,?$/u.test(addedVersion)
    );
}
