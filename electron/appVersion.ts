import packageJson from '@root-package';
import { runtimeConfig } from '@electron/runtimeConfig';

const bundledApplicationVersion = packageJson.version.trim();
const embeddedBuildGitSha = normalizeGitSha(runtimeConfig.buildGitSha);

if (!bundledApplicationVersion) {
    throw new Error('The root package.json must define the canonical application version.');
}

/**
 * Packaged builds use Electron's signed bundle metadata. Development runs use
 * the version compiled from the repository manifest because the generic
 * Electron.app bundle otherwise reports the Electron runtime version.
 */
export function resolveApplicationVersion(
    app: {
        getVersion(): string;
        isPackaged: boolean;
    },
    buildGitSha = embeddedBuildGitSha,
) {
    return app.isPackaged ? app.getVersion() : formatDevelopmentApplicationVersion(buildGitSha);
}

/**
 * The user-facing application version without build commit metadata. Both the
 * native About panel and every renderer window receive this single value so
 * desktop UI surfaces can never disagree with `app.getVersion()`.
 */
export function resolveDisplayApplicationVersion(
    app: {
        getVersion(): string;
        isPackaged: boolean;
    },
    buildGitSha = embeddedBuildGitSha,
) {
    return resolveApplicationVersion(app, buildGitSha).split('+', 1)[0]!;
}

export const canonicalBundledApplicationVersion = bundledApplicationVersion;

function normalizeGitSha(value: string | undefined) {
    const sha = value?.trim().toLowerCase() ?? '';
    // Keep in sync with SCAN_CLEANUP_GIT_SHA_HEX_PATTERN in packages/scan-cleanup/core/provenanceStamp.ts.
    return /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/u.test(sha) ? sha : null;
}

function formatDevelopmentApplicationVersion(commitSha: string | null) {
    return commitSha === null ? bundledApplicationVersion : `${bundledApplicationVersion}+${commitSha}`;
}
