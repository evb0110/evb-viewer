import { HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX, decodeHostResourceProfileSnapshot } from '@contracts/hostResourceProfile';
import {
    STARTUP_THEME_ARGUMENT_PREFIX,
    UI_SCALE_PREFERENCE_ARGUMENT_PREFIX,
    decodeStartupTheme,
    decodeUiScalePreference,
} from '@contracts/settings';
import {
    APP_VERSION_ARGUMENT_PREFIX,
    DIAGNOSTICS_POLICY_ARGUMENT_PREFIX,
    createDiagnosticsStartupPolicy,
    decodeStartupAppVersion,
    type IDiagnosticsStartupPolicy,
} from '@electron/platform-ipc/coreContract';
import { decodeBase64UrlUtf8 } from '@electron/preload/decodeBase64UrlUtf8';
import { HOST_ENVIRONMENT_ARGUMENT_PREFIX, decodePreloadHostEnvironmentSnapshot } from '@electron/preload/preloadDecoders';

/**
 * Parses the one `<prefix><base64url JSON>` argument main passed to this
 * window at creation; null when it is absent, repeated or malformed. Callers
 * validate the result with the value's contract decoder.
 */
function readStartupArgumentJson(prefix: string, argv: readonly string[]): unknown {
    const matchingArguments = argv.filter((argument) => argument.startsWith(prefix));
    if (matchingArguments.length !== 1) {
        return null;
    }

    const decodedJson = decodeBase64UrlUtf8(matchingArguments[0]!.slice(prefix.length));
    if (decodedJson === null) {
        return null;
    }

    try {
        return JSON.parse(decodedJson) as unknown;
    } catch {
        return null;
    }
}

export function readAppVersionArgument(argv: readonly string[] = process.argv) {
    return decodeStartupAppVersion(readStartupArgumentJson(APP_VERSION_ARGUMENT_PREFIX, argv));
}

export function readHostEnvironmentArgument(argv: readonly string[] = process.argv) {
    return decodePreloadHostEnvironmentSnapshot(readStartupArgumentJson(HOST_ENVIRONMENT_ARGUMENT_PREFIX, argv));
}

export function readHostResourceProfileArgument(argv: readonly string[] = process.argv) {
    return decodeHostResourceProfileSnapshot(readStartupArgumentJson(HOST_RESOURCE_PROFILE_ARGUMENT_PREFIX, argv));
}

export function readUiScalePreferenceArgument(argv: readonly string[] = process.argv) {
    return decodeUiScalePreference(readStartupArgumentJson(UI_SCALE_PREFERENCE_ARGUMENT_PREFIX, argv));
}

export function readStartupThemeArgument(argv: readonly string[] = process.argv) {
    return decodeStartupTheme(readStartupArgumentJson(STARTUP_THEME_ARGUMENT_PREFIX, argv));
}

/** Fails closed: anything but exactly one `{mode}` argument yields the frozen `unknown` policy. */
export function readDiagnosticsPolicyArgument(argv: readonly string[] = process.argv): Readonly<IDiagnosticsStartupPolicy> {
    const parsed = readStartupArgumentJson(DIAGNOSTICS_POLICY_ARGUMENT_PREFIX, argv);
    if (
        typeof parsed !== 'object' ||
        parsed === null ||
        Array.isArray(parsed) ||
        Reflect.ownKeys(parsed).length !== 1 ||
        !Object.hasOwn(parsed, 'mode')
    ) {
        return createDiagnosticsStartupPolicy('unknown');
    }
    return createDiagnosticsStartupPolicy((parsed as { mode?: unknown }).mode);
}
