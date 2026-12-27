import * as v from 'valibot';
import { isPrivateDrillVersion, isReleaseTagForChannel, parseNightlyTag } from '../../../packages/contracts/releaseChannels.mjs';

const protectedRelease = v.object({
    GITHUB_WORKFLOW_REF: v.literal('evb0110/evb-viewer/.github/workflows/release.yml@refs/heads/main'),
    GITHUB_REF: v.literal('refs/heads/main'),
    GITHUB_REF_PROTECTED: v.literal('true'),
    GITHUB_EVENT_NAME: v.literal('workflow_dispatch'),
    GITHUB_SHA: v.pipe(v.string(), v.regex(/^[0-9a-f]{40}$/u)),
    EVB_RELEASE_TARGET_SHA: v.string(),
    RUNNER_ENVIRONMENT: v.literal('github-hosted'),
    RUNNER_OS: v.picklist(['macOS', 'Windows', 'Linux']),
    EVB_RELEASE_CHANNEL: v.picklist(['nightly', 'stable']),
    EVB_RELEASE_DRY_RUN: v.picklist(['true', 'false']),
    EVB_NATIVE_DRILL: v.picklist(['true', 'false']),
    EVB_RELEASE_DESKTOP: v.picklist(['rehearsal', 'native']),
});

// Node also loads this directly in the package signing scripts. Each caller
// must identify its output. A private run can never sign a public package.
export function requireSigningRunner(env: NodeJS.ProcessEnv, os: string, identity: string, version?: string) {
    const result = v.safeParse(protectedRelease, env);
    if (!result.success || result.output.RUNNER_OS !== os) {
        throw new Error('Native signing requires a protected release run on a hosted runner');
    }
    const { EVB_RELEASE_TARGET_SHA: target, EVB_RELEASE_CHANNEL: channel } = result.output;
    if (identity === 'stable') {
        // The gate allows an older commit of main as a stable candidate, so the
        // target may differ from the workflow's commit. A dry run signs the
        // same package a release would: an installed app accepts no other.
        if (
            channel !== 'stable' ||
            result.output.EVB_NATIVE_DRILL !== 'false' ||
            result.output.EVB_RELEASE_DESKTOP !== 'native' ||
            !/^[0-9a-f]{40}$/u.test(target) ||
            !isReleaseTagForChannel('v' + version, 'stable') ||
            isPrivateDrillVersion(version) ||
            version !== env.EVB_RELEASE_VERSION ||
            env.EVB_REHEARSAL_ORIGIN ||
            env.EVB_REHEARSAL_CA_DER
        ) {
            throw new Error('The package identity does not match the selected stable delivery path');
        }
        return target;
    }
    if (channel !== 'nightly' || result.output.GITHUB_SHA !== target) {
        throw new Error('Native signing requires the exact protected Nightly checkout on a hosted runner');
    }
    const { EVB_RELEASE_DRY_RUN: dry, EVB_NATIVE_DRILL: drill, EVB_RELEASE_DESKTOP: desktop, GITHUB_SHA: sha } = result.output;
    if (identity === 'rehearsal' && dry === 'true' && drill === 'true' && desktop === 'rehearsal') {
        return sha;
    }
    const slot = parseNightlyTag('v' + version);
    if (
        identity === (env.EVB_NATIVE_NIGHTLY === 'true' ? 'native-nightly' : 'nightly') &&
        dry === 'false' &&
        drill === 'false' &&
        desktop === 'native' &&
        slot &&
        slot.baseVersion !== '0.0.1' &&
        version === env.EVB_RELEASE_VERSION &&
        !env.EVB_REHEARSAL_ORIGIN &&
        !env.EVB_REHEARSAL_CA_DER
    ) {
        return sha;
    }
    throw new Error('The package identity does not match the selected Nightly delivery path');
}
