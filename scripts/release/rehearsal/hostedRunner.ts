import * as v from 'valibot';

const protectedDrill = v.object({
    GITHUB_WORKFLOW_REF: v.literal('evb0110/evb-viewer/.github/workflows/release.yml@refs/heads/main'),
    GITHUB_REF: v.literal('refs/heads/main'),
    GITHUB_REF_PROTECTED: v.literal('true'),
    GITHUB_EVENT_NAME: v.literal('workflow_dispatch'),
    GITHUB_SHA: v.pipe(v.string(), v.regex(/^[0-9a-f]{40}$/u)),
    EVB_RELEASE_TARGET_SHA: v.string(),
    RUNNER_ENVIRONMENT: v.literal('github-hosted'),
    RUNNER_OS: v.picklist(['macOS', 'Windows', 'Linux']),
    EVB_RELEASE_CHANNEL: v.literal('nightly'),
    EVB_RELEASE_DRY_RUN: v.literal('true'),
    EVB_NATIVE_DRILL: v.literal('true'),
});

// This module also runs directly under Node in the package signing scripts.
export function requireSigningRunner(env: NodeJS.ProcessEnv, os: string) {
    const result = v.safeParse(protectedDrill, env);
    if (!result.success || result.output.RUNNER_OS !== os || result.output.GITHUB_SHA !== result.output.EVB_RELEASE_TARGET_SHA) {
        throw new Error('Native signing requires the hosted Nightly rehearsal on protected main');
    }
    return result.output.GITHUB_SHA;
}
