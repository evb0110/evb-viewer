import { getCliErrorMessage } from './lib/cli-error.mjs';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describeForbiddenArtifactPath } from './lib/local-artifact-policy.mjs';

const ZERO_OID = '0'.repeat(40);
const OID_PATTERN = /^[0-9a-f]{40,64}$/u;
const PUBLISHABLE_REF_PREFIXES = ['refs/heads/', 'refs/tags/'];

// Keep each `git` invocation well inside the platform argument limit while
// still batching a full-history scan into a handful of processes.
const COMMIT_BATCH_SIZE = 400;

const PRIVATE_DENYLIST_ENV = 'EVB_PRIVATE_DENYLIST';

/** @typedef {{commit: string, paths: string[]}} ICommitPaths */
/** @typedef {{content: string, oid: string, ref: string}} ITagObject */
/** @typedef {{matches: string[], subject: string}} IViolation */
/** @typedef {{nestedTagRefs?: string[], rejectedRefs?: string[]}} IPushPolicyOptions */
/** @typedef {{commits: string[], nestedTagRefs: string[], rejectedRefs: string[]}} IPrePushWork */
/** @typedef {{localOid: string, localRef: string, remoteOid: string, remoteRef: string}} IPrePushUpdate */
/** @typedef {{content: string, nested: boolean, oid: string}} IPushedTagObject */

/** @param {string[]} arguments_ @param {string} [cwd] @param {string} [input] @returns {string} */
function runGit(arguments_, cwd = process.cwd(), input) {
    const result = spawnSync('git', arguments_, {
        cwd,
        encoding: 'utf8',
        input,
        maxBuffer: 256 * 1024 * 1024,
    });
    if (result.status !== 0) {
        const detail = result.stderr.trim() || result.stdout.trim();
        throw new Error(`git ${arguments_.join(' ')} failed${detail ? `: ${detail}` : ''}`);
    }
    return result.stdout;
}

/** @param {string[]} arguments_ @param {string} cwd @returns {string | null} */
function tryGit(arguments_, cwd) {
    const result = spawnSync('git', arguments_, {
        cwd,
        encoding: 'utf8',
    });
    return result.status === 0 ? result.stdout : null;
}

/** @param {string[]} items @returns {string[][]} */
function batches(items) {
    /** @type {string[][]} */
    const result = [];
    for (let index = 0; index < items.length; index += COMMIT_BATCH_SIZE) {
        result.push(items.slice(index, index + COMMIT_BATCH_SIZE));
    }
    return result;
}

/** @param {string} input @returns {IPrePushUpdate[]} */
export function parsePrePushUpdates(input) {
    return input
        .split(/\r?\n/u)
        .filter(Boolean)
        .map((line) => {
            const fields = line.trim().split(/\s+/u);
            if (fields.length !== 4) {
                throw new Error(`Invalid pre-push update: ${line}`);
            }
            const [localRef, localOid, remoteRef, remoteOid] = fields;
            if (localRef === undefined || localOid === undefined || remoteRef === undefined || remoteOid === undefined) {
                throw new Error(`Invalid pre-push update: ${line}`);
            }
            return {
                localOid,
                localRef,
                remoteOid,
                remoteRef,
            };
        });
}

/** @param {string[]} arguments_ @param {string} cwd @returns {string[]} */
function listCommits(arguments_, cwd) {
    return runGit(['rev-list', '--reverse', ...arguments_], cwd)
        .split('\n')
        .filter(Boolean);
}

/** @param {string} revision @param {string} cwd @returns {boolean} */
function commitExists(revision, cwd) {
    return tryGit(['rev-parse', '--quiet', '--verify', `${revision}^{commit}`], cwd) !== null;
}

/**
 * Reads the remote's live ref advertisement. Stale `refs/remotes/*` are not
 * authoritative: they can name commits the remote never received, or miss
 * commits another push has since published.
 */
/** @param {(string | undefined)[]} remoteTargets @param {string} [cwd] @returns {string[]} */
export function readAdvertisedOids(remoteTargets, cwd = process.cwd()) {
    /** @type {string[]} */
    const errors = [];

    for (const target of remoteTargets) {
        if (!target) {
            continue;
        }
        const output = tryGit(['ls-remote', '--heads', '--tags', target], cwd);
        if (output === null) {
            errors.push(target);
            continue;
        }
        // `<oid>\t<ref>` plus a peeled `<oid>\t<ref>^{}` line per annotated tag.
        return output
            .split('\n')
            .map((line) => line.split('\t')[0]?.trim() ?? '')
            .filter((oid) => OID_PATTERN.test(oid));
    }

    throw new Error(
        `Cannot read the remote ref advertisement (${errors.join(', ') || 'no remote given'}); ` +
            'refusing to push without knowing what is already public.',
    );
}

/**
 * Commits already advertised by the remote are public and need no rescan.
 * Advertised objects missing locally simply cannot narrow the scan, which
 * widens it — the fail-closed direction.
 *
 * Each exclusion is spelled `^<oid>`. A repeated `--not` would *toggle* the
 * sense of everything that follows it, so `--not A --not B` excludes A and then
 * adds B back as a positive tip, dragging already-public history into the scan.
 */
/** @param {string[]} advertisedOids @param {string} cwd @returns {string[]} */
function publicExclusions(advertisedOids, cwd) {
    return [...new Set(advertisedOids)].filter((oid) => commitExists(oid, cwd)).map((oid) => `^${oid}`);
}

/**
 * Reads the annotated tag object a pushed tag ref points at, if there is one. A
 * lightweight tag names a commit directly and carries no text of its own.
 *
 * Release tags are created server-side by the release workflow and never travel
 * through this hook; a hand-made annotated tag push does, and its message and
 * tagger identity appear nowhere in the commit graph.
 *
 * This project publishes tags of commits only. Git does permit a tag of a tag,
 * but rather than walking a chain that would never exist here, a nested tag is
 * reported (`nested: true`) so the push fails closed with a clear reason instead
 * of the inner objects being silently skipped.
 */
/** @param {string} oid @param {string} cwd @returns {IPushedTagObject | null} */
function readPushedTagObject(oid, cwd) {
    if (tryGit(['cat-file', '-t', oid], cwd)?.trim() !== 'tag') {
        return null;
    }

    const content = runGit(['cat-file', 'tag', oid], cwd);

    return {
        content,
        nested: /^type tag$/mu.test(content),
        oid,
    };
}

/**
 * Resolves a pre-push stdin payload into everything that would become public:
 * the commits the remote does not already advertise, plus the annotated tag
 * objects themselves, whose messages and tagger identities never appear in the
 * commit graph.
 */
/** @param {string} input @param {(string | undefined)[]} remoteTargets @param {string} [cwd] @returns {IPrePushWork} */
export function collectPrePushWork(input, remoteTargets, cwd = process.cwd()) {
    const updates = parsePrePushUpdates(input);
    /** @type {string[]} */
    const rejectedRefs = [];
    /** @type {string[]} */
    const nestedTagRefs = [];
    /** @type {string[]} */
    const localOids = [];
    /** @type {ITagObject[]} */

    for (const update of updates) {
        if (update.localOid === ZERO_OID) {
            // Deleting a ref publishes nothing.
            continue;
        }
        if (!PUBLISHABLE_REF_PREFIXES.some((prefix) => update.remoteRef.startsWith(prefix))) {
            rejectedRefs.push(update.remoteRef);
            continue;
        }
        localOids.push(update.localOid);
        if (!update.remoteRef.startsWith('refs/tags/')) {
            continue;
        }
        const tagObject = readPushedTagObject(update.localOid, cwd);
        if (!tagObject) {
            continue;
        }
        if (tagObject.nested) {
            nestedTagRefs.push(update.remoteRef);
        }
    }

    return {
        commits:
            localOids.length === 0
                ? []
                : listCommits([...localOids, ...publicExclusions(readAdvertisedOids(remoteTargets, cwd), cwd)], cwd),
        nestedTagRefs,
        rejectedRefs,
    };
}

/**
 * Resolves the commits a push made public for CI.
 *
 * A one-time force rewrite leaves `before` pointing at an object this checkout
 * no longer contains, and unrelated histories share no merge base. Both cases
 * fall back to the complete history of the pushed head rather than erroring or
 * silently checking nothing.
 */
/** @param {string | undefined} beforeOid @param {string} headOid @param {string} [cwd] @returns {string[]} */
export function collectPushedRangeCommits(beforeOid, headOid, cwd = process.cwd()) {
    if (beforeOid === ZERO_OID) {
        const defaultBranch = 'refs/remotes/origin/main';
        return listCommits(commitExists(defaultBranch, cwd) ? [`${defaultBranch}..${headOid}`] : [headOid], cwd);
    }

    const hasUsableBefore =
        typeof beforeOid === 'string' &&
        beforeOid !== '' &&
        commitExists(beforeOid, cwd) &&
        tryGit(['merge-base', beforeOid, headOid], cwd) !== null;

    return listCommits(hasUsableBefore ? [`${beforeOid}..${headOid}`] : [headOid], cwd);
}

/**
 * Groups `git diff-tree --stdin -z` output back into per-commit path lists.
 *
 * `-z` is required: the default output quotes and escapes any path outside the
 * printable ASCII range, so `docs/тест/AGENTS.md` would arrive as
 * `"docs/\321\202\320\265\321\201\321\202/AGENTS.md"` and its basename would no
 * longer match. `-z` also emits paths containing newlines verbatim.
 */
/** @param {string} output @param {string[]} requestedCommits @returns {ICommitPaths[]} */
export function parseDiffTreeRecords(output, requestedCommits) {
    const requested = new Set(requestedCommits);
    /** @type {ICommitPaths[]} */
    const records = [];

    for (const token of output.split('\0')) {
        if (token.length === 0) {
            continue;
        }
        if (requested.has(token)) {
            records.push({
                commit: token,
                paths: [],
            });
            continue;
        }
        records.at(-1)?.paths.push(token);
    }

    return records;
}

/** @param {string[]} commits @param {string} cwd @returns {ICommitPaths[]} */
function readCommitPaths(commits, cwd) {
    return batches(commits).flatMap((batch) =>
        parseDiffTreeRecords(
            runGit(
                [
                    'diff-tree',
                    '--stdin',
                    '-r',
                    '-z',
                    '--name-only',
                    '--no-renames',
                    // Include the initial commit of a resurrected or orphan history.
                    '--root',
                    '--diff-merges=first-parent',
                    // Deletions are the remedy, not the offense: only paths a commit adds
                    // or updates keep the artifact reachable in the published history.
                    '--diff-filter=d',
                ],
                cwd,
                `${batch.join('\n')}\n`,
            ),
            batch,
        ),
    );
}

/** @param {string[]} commits @param {string} [cwd] @returns {IViolation[]} */
export function findHistoryArtifactViolations(commits, cwd = process.cwd()) {
    if (commits.length === 0) {
        return [];
    }
    return readCommitPaths(commits, cwd).flatMap(({ commit, paths }) => {
        const matches = [...new Set(paths.map((path) => describeForbiddenArtifactPath(path)).filter((match) => match !== null))];
        return matches.length > 0
            ? [
                  {
                      matches,
                      subject: commit,
                  },
              ]
            : [];
    });
}

/** @param {IViolation[][]} violationGroups @returns {IViolation[]} */
function mergeViolations(violationGroups) {
    const matchesBySubject = new Map();

    for (const { matches, subject } of violationGroups.flat()) {
        matchesBySubject.set(subject, [...new Set([...(matchesBySubject.get(subject) ?? []), ...matches])]);
    }

    return [...matchesBySubject].map(([subject, matches]) => ({
        matches,
        subject,
    }));
}

/** @param {string[]} commits @param {string} [cwd] @param {IPushPolicyOptions} [options] @returns {IViolation[]} */
export function findPushPolicyViolations(commits, cwd = process.cwd(), { nestedTagRefs = [], rejectedRefs = [] } = {}) {
    return mergeViolations([
        rejectedRefs.map((ref) => ({
            matches: ['destination outside refs/heads/* and refs/tags/*'],
            subject: ref,
        })),
        nestedTagRefs.map((ref) => ({
            matches: ['tag object points at another tag; this project publishes tags of commits only'],
            subject: ref,
        })),
        findHistoryArtifactViolations(commits, cwd),
    ]);
}

/** @param {IViolation[]} violations @returns {void} */
function rejectViolations(violations) {
    if (violations.length === 0) {
        return;
    }
    console.error('Push blocked: local-only artifacts, private names, or invalid ref destinations were found.');
    for (const { matches, subject } of violations) {
        console.error(`  ${subject}: ${matches.join(', ')}`);
    }
    console.error(
        'Fix every listed unpublished commit, not only the tip (amend, rebase, or drop it), ' +
            'and retry. Published history is not rewritten.',
    );
    process.exitCode = 1;
}

/**
 * Reads the optional machine-local denylist of private names (book titles,
 * authors, library folders) that must never reach the public repository. The
 * list stays outside git on purpose: a tracked list would publish the very
 * names it protects. One case-insensitive term per line; `#` starts a comment.
 */
/** @param {NodeJS.ProcessEnv} [env] @returns {string[]} */
export function readPrivateDenylist(env = process.env) {
    const listPath = env[PRIVATE_DENYLIST_ENV]?.trim() || join(homedir(), '.config', 'evb-viewer', 'private-denylist.txt');
    let text;
    try {
        text = readFileSync(listPath, 'utf8');
    } catch (error) {
        if (error instanceof Error && 'code' in error && error.code === 'ENOENT') {
            return [];
        }
        throw error;
    }
    return text
        .split(/\r?\n/u)
        .map((line) => line.trim())
        .filter((line) => line !== '' && !line.startsWith('#'));
}

/**
 * Finds denylisted terms in the added or modified paths and the added lines of
 * a change. Deleted paths and removed lines are the remedy, so they never match.
 */
/** @param {{paths: string[], patch: string}} change @param {string[]} terms @returns {string[]} */
export function findDenylistedTerms({ paths, patch }, terms) {
    if (terms.length === 0) {
        return [];
    }
    const addedLines = patch.split('\n').filter((line) => line.startsWith('+') && !line.startsWith('+++ '));
    const haystack = [...paths, ...addedLines].join('\n').toLowerCase();
    return terms.filter((term) => haystack.includes(term.toLowerCase()));
}

/** @param {string[]} revisionArguments @param {string} cwd @returns {string[]} */
function readChangedPaths(revisionArguments, cwd) {
    return runGit([...revisionArguments, '--name-only', '-z', '--no-renames', '--diff-filter=d'], cwd)
        .split('\0')
        .filter(Boolean);
}

/** @param {string[]} revisionArguments @param {string} cwd @returns {{paths: string[], patch: string}} */
function readChange(revisionArguments, cwd) {
    return {
        paths: readChangedPaths(revisionArguments, cwd),
        patch: runGit([...revisionArguments, '--no-color', '--no-renames', '--unified=0'], cwd),
    };
}

/** @param {string[]} commits @param {string[]} terms @param {string} cwd @returns {IViolation[]} */
function findHistoryDenylistViolations(commits, terms, cwd) {
    if (terms.length === 0) {
        return [];
    }
    return commits.flatMap((commit) => {
        const change = readChange(['show', '--format=', '--diff-merges=first-parent', commit], cwd);
        const matches = findDenylistedTerms(change, terms).map((term) => `private denylist term "${term}"`);
        return matches.length > 0 ? [{ matches, subject: commit }] : [];
    });
}

// `git diff --cached` compares against the empty tree when HEAD is unborn, so
// the very first commit of a repository is checked like any other.
/** @param {string} [cwd] @returns {string[]} */
export function findStagedArtifactViolations(cwd = process.cwd()) {
    return describeForbiddenArtifactPaths(readChangedPaths(['diff', '--cached'], cwd));
}

/** @param {string[]} paths @returns {string[]} */
function describeForbiddenArtifactPaths(paths) {
    return paths.map((path) => describeForbiddenArtifactPath(path)).filter((match) => match !== null);
}

/** @param {string} cwd @returns {void} */
function runStagedCheck(cwd) {
    const change = readChange(['diff', '--cached'], cwd);
    const denylistMatches = findDenylistedTerms(change, readPrivateDenylist()).map(
        (term) => `private denylist term "${term}" in staged changes`,
    );
    const matches = [...new Set([...describeForbiddenArtifactPaths(change.paths), ...denylistMatches])];
    if (matches.length === 0) {
        return;
    }
    console.error('Commit blocked: staged local-only artifacts or private names must never enter the history.');
    for (const match of matches) {
        console.error(`  ${match}`);
    }
    console.error(
        'Unstage local-only files (`git restore --staged <path>`) and replace private names ' +
            'with neutral, trait-based ones before committing.',
    );
    process.exitCode = 1;
}

/** @param {string[]} [arguments_] @param {string} [cwd] @returns {void} */
export function main(arguments_ = process.argv.slice(2), cwd = process.cwd()) {
    const stagedIndex = arguments_.indexOf('--staged');
    const prePushIndex = arguments_.indexOf('--pre-push');
    const pushedRangeIndex = arguments_.indexOf('--pushed-range');
    const modeCount = [stagedIndex !== -1, prePushIndex !== -1, pushedRangeIndex !== -1].filter(Boolean).length;

    if (modeCount !== 1) {
        throw new Error('Usage: check-publication-policy.mjs (--staged | --pushed-range <before> <head> | --pre-push <remote> [<url>])');
    }

    if (stagedIndex !== -1) {
        runStagedCheck(cwd);
        return;
    }

    if (pushedRangeIndex !== -1) {
        const headOid = arguments_[pushedRangeIndex + 2];
        if (!headOid) {
            throw new Error('--pushed-range requires the before and head revisions');
        }
        rejectViolations(findPushPolicyViolations(collectPushedRangeCommits(arguments_[pushedRangeIndex + 1], headOid, cwd), cwd));
        return;
    }

    const remoteName = arguments_[prePushIndex + 1];
    if (!remoteName) {
        throw new Error('--pre-push requires the remote name');
    }
    const work = collectPrePushWork(readFileSync(0, 'utf8'), [remoteName, arguments_[prePushIndex + 2]], cwd);
    rejectViolations(
        mergeViolations([
            findPushPolicyViolations(work.commits, cwd, work),
            findHistoryDenylistViolations(work.commits, readPrivateDenylist(), cwd),
        ]),
    );
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
    try {
        main();
    } catch (error) {
        console.error(getCliErrorMessage(error));
        process.exitCode = 1;
    }
}
