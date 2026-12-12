import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { BROWSER_WASM_ARCHIVE, checkoutIdentity, restoreWasmTransfer, TRANSFER_REPOSITORY } from './wasm-transfer.mjs';

/** @param {string} root @param {string} executable @param {string[]} args */
function command(root, executable, args) {
    return execFileSync(executable, args, { cwd: root, encoding: 'utf8' }).trim();
}

/** @param {string} root @param {string} sha
 * @returns {{databaseId: number, headSha: string, status: string, conclusion: string}[]} */
function successfulCiRuns(root, sha) {
    const runs = /** @type {ReturnType<typeof successfulCiRuns>} */ (
        JSON.parse(
            command(root, 'gh', [
                'run',
                'list',
                '--repo',
                TRANSFER_REPOSITORY,
                '--workflow',
                'ci.yml',
                '--commit',
                sha,
                '--limit',
                '20',
                '--json',
                'databaseId,status,conclusion,headSha',
            ]),
        )
    );
    return runs.filter((run) => run.headSha === sha && run.status === 'completed' && run.conclusion === 'success');
}

/** @param {string} root @param {number} runId */
function hasBrowserWasm(root, runId) {
    return (
        command(root, 'gh', [
            'api',
            '--paginate',
            `repos/${TRANSFER_REPOSITORY}/actions/runs/${runId}/artifacts`,
            '--jq',
            '.artifacts[] | select(.name == "browser-wasm" and (.expired | not)) | .name',
        ]) !== ''
    );
}

// The main push can reuse its merged head's proof when the head contains the
// merge base and its tree is identical. GitHub's PR checkout can have a
// synthetic commit SHA; the signed CI run identity and the tree must match.
/** @param {string} root @param {string} commit @param {string} tree */
function mergedHeadRun(root, commit, tree) {
    const [, base, head] = command(root, 'git', ['rev-list', '--parents', '-n', '1', commit]).split(' ');
    if (!base || !head || checkoutIdentity(root, head).tree !== tree) {
        return undefined;
    }
    try {
        command(root, 'git', ['merge-base', '--is-ancestor', base, head]);
    } catch {
        return undefined;
    }
    return successfulCiRuns(root, head).find(({ databaseId }) => hasBrowserWasm(root, databaseId));
}

/** @param {string} root @param {string} destination */
export async function promoteCiBrowserWasm(root, destination) {
    const { commit, tree } = checkoutIdentity(root);
    const exactRuns = successfulCiRuns(root, commit);
    if (exactRuns.length === 0) {
        throw new Error(`HEAD ${commit} has no successful CI run`);
    }
    const exact = exactRuns.find(({ databaseId }) => hasBrowserWasm(root, databaseId));
    const run = exact ?? mergedHeadRun(root, commit, tree);
    if (!run) {
        throw new Error(`CI has no current browser-wasm artifact for ${commit} or a proven merged head with the same tree`);
    }

    const scratch = mkdtempSync(path.join(tmpdir(), 'evb-ci-wasm-'));
    try {
        command(root, 'gh', [
            'run',
            'download',
            String(run.databaseId),
            '--repo',
            TRANSFER_REPOSITORY,
            '--name',
            'browser-wasm',
            '--dir',
            scratch,
        ]);
        return await restoreWasmTransfer({
            archive: path.join(scratch, BROWSER_WASM_ARCHIVE),
            destination,
            expected: { kind: 'browser', commits: exact ? [commit] : null, tree, tag: null, runId: String(run.databaseId) },
        });
    } finally {
        rmSync(scratch, { recursive: true, force: true });
    }
}
