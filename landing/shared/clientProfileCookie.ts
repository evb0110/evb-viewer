import {
    buildClientProfile,
    parseArchitectureHint,
    parsePlatformHint,
    type IUserAgentProfile,
    type TReleaseArch,
    type TReleasePlatform,
} from '@releaseSelection';

export const CLIENT_PROFILE_COOKIE_KEY = 'evb_landing_client_profile';
export const CLIENT_PROFILE_COOKIE_MAX_AGE_SECONDS = 60 * 60 * 24 * 180;

const VALID_PLATFORMS = new Set<TReleasePlatform>(['macos', 'windows', 'linux']);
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
    const headerProfile = buildClientProfile(
        headers['user-agent'] ?? '',
        parsePlatformHint(stripHeaderQuotes(headers['sec-ch-ua-platform'])),
        parseArchitectureHint(stripHeaderQuotes(headers['sec-ch-ua-arch'])),
    );
    const cookieProfile = parseClientProfileCookie(cookieRaw);

    if (headerProfile.platform !== 'unknown') {
        if (cookieProfile && cookieProfile.platform === headerProfile.platform && headerProfile.arch === 'unknown') {
            return {
                platform: headerProfile.platform,
                arch: cookieProfile.arch,
            };
        }
        return headerProfile;
    }

    return (
        cookieProfile ?? {
            platform: 'unknown',
            arch: 'unknown',
        }
    );
}
