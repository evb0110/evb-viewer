import { execFileSync } from 'node:child_process';

// Only release builds stamp package.json (release.yml writes the tag's version
// before building and never commits it), so every other build names its own
// version from git: the newest release tag reaching HEAD, plus the commit when
// HEAD is past that tag. The About page and the Sentry release read it
// (EVB_APP_VERSION in nuxt.config.ts); the Chrome extension also counts the
// commits past the tag, because its store needs each upload's version higher.
// release.yml creates the release tag on origin without touching local checkouts,
// so read the release tags from origin first; otherwise a build of a just-cut
// release silently names the previous version.

/** @param {string} projectRoot @returns {{version: string, commitsSinceTag: number, commit: string}} */
export function describeReleaseVersion(projectRoot) {
    const git = (/** @type {string[]} */ args) =>
        String(
            execFileSync('git', args, {
                cwd: projectRoot,
                encoding: 'utf8',
                stdio: ['ignore', 'pipe', 'pipe'],
            }),
        ).trim();
    try {
        git(['fetch', '--quiet', '--no-tags', 'origin', 'refs/tags/v*:refs/tags/v*']);
    } catch (error) {
        throw new Error('Cannot name the viewer version: fetching release tags from origin failed.', { cause: error });
    }
    let description;
    try {
        description = git([
            'describe',
            '--tags',
            '--match',
            'v[0-9]*',
            // Releases are vMAJOR.MINOR.PATCH (release.yml); skip any other v* tag.
            '--exclude',
            'v*-*',
            '--long',
            '--abbrev=12',
            'HEAD',
        ]);
    } catch (error) {
        throw new Error('Cannot name the viewer version: no release tag reaches HEAD.', { cause: error });
    }
    const parts = description.match(/^v(?<version>\d+\.\d+\.\d+)-(?<commitsSinceTag>\d+)-g(?<commit>[0-9a-f]+)$/u)?.groups;
    if (!parts?.version || !parts.commitsSinceTag || !parts.commit) {
        throw new Error(`Cannot name the viewer version from release tag description ${description}.`);
    }
    return {
        version: parts.version,
        commitsSinceTag: Number(parts.commitsSinceTag),
        commit: parts.commit,
    };
}

/** @param {string} projectRoot */
export function resolveViewerAppVersion(projectRoot) {
    const { version, commitsSinceTag, commit } = describeReleaseVersion(projectRoot);
    return commitsSinceTag === 0 ? version : `${version}+${commit}`;
}
