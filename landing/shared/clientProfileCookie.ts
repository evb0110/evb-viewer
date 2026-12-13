import {
    buildClientProfile,
    isUnsupportedBrowserPlatform,
    parseArchitectureHint,
    parsePlatformHint,
    type IUserAgentProfile,
    type TReleaseArch,
    type TReleasePlatform,
} from '@releaseSelection';

export const CLIENT_PROFILE_COOKIE_KEY = 'evb_landing_client_profile';
export const CLIENT_PROFILE_COOKIE_MAX_AGE_SECONDS = 60 * 60 * 24 * 180;

const VALID_PLATFORMS = new Set<TReleasePlatform>(['macos', 'windows', 'linux', 'android']);
const VALID_ARCHES = new Set<TReleaseArch>(['arm64', 'x64', 'universal']);

function stripHeaderQuotes(value?: string): string {
    return (value ?? '').trim().replace(/^"+|"+$/gu, '');
}

export function serializeClientProfileCookie(profile: IUserAgentProfile): string | null {
    if (!VALID_PLATFORMS.has(profile.platform)) {
        return null;
    }
    const arch = VALID_ARCHES.has(profile.arch) ? profile.arch : 'unknown';
    return `${profile.platform}-${arch}`;
}

export function parseClientProfileCookie(raw: unknown): IUserAgentProfile | null {
    if (typeof raw !== 'string') {
        return null;
    }
    const [rawPlatform, rawArch] = raw.trim().split('-');
    if (!rawPlatform || !VALID_PLATFORMS.has(rawPlatform as TReleasePlatform)) {
        return null;
    }
    const arch = rawArch && VALID_ARCHES.has(rawArch as TReleaseArch) ? (rawArch as TReleaseArch) : 'unknown';
    return {
        platform: rawPlatform as TReleasePlatform,
        arch,
    };
}

export function resolveInitialClientProfile(
    headers: {
        'user-agent'?: string;
        'sec-ch-ua-platform'?: string;
        'sec-ch-ua-arch'?: string;
    },
    cookieRaw: unknown,
): IUserAgentProfile {
    const userAgent = headers['user-agent'] ?? '';
    const rawPlatformHint = stripHeaderQuotes(headers['sec-ch-ua-platform']);
    const rawArchHint = stripHeaderQuotes(headers['sec-ch-ua-arch']);

    if (isUnsupportedBrowserPlatform(`${rawPlatformHint} ${userAgent}`)) {
        return {
            platform: 'unknown',
            arch: 'unknown',
        };
    }

    const hintedPlatform = parsePlatformHint(rawPlatformHint);
    const hintedArch = parseArchitectureHint(rawArchHint);
    const headerProfile = buildClientProfile(userAgent, hintedPlatform, hintedArch);
    const cookieProfile = parseClientProfileCookie(cookieRaw);

    if (headerProfile.platform !== 'unknown') {
        // Prefer an explicit Sec-CH-UA-Arch header, then a persisted architecture
        // for the same platform (e.g. Windows ARM64 whose UA still reports Win64; x64),
        // and only then fall back to the UA-derived architecture.
        const resolvedArch =
            hintedArch !== 'unknown'
                ? hintedArch
                : cookieProfile && cookieProfile.platform === headerProfile.platform && cookieProfile.arch !== 'unknown'
                  ? cookieProfile.arch
                  : headerProfile.arch;
        return {
            platform: headerProfile.platform,
            arch: resolvedArch,
        };
    }

    return (
        cookieProfile ?? {
            platform: 'unknown',
            arch: 'unknown',
        }
    );
}
