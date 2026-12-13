import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { homedir } from 'node:os';
import path from 'node:path';
import * as v from 'valibot';
import { USAGE_ANALYTICS_DEFAULT_ORIGIN, USAGE_ANALYTICS_WEBSITE_IDS } from '@usageAnalytics/defaults';

const DEFAULT_ENV_PATH = path.join(homedir(), '.config', 'evb-viewer', 'umami.env');
const DAY_MS = 24 * 60 * 60 * 1000;

const umamiEnvSchema = v.object({
    UMAMI_URL: v.optional(v.pipe(v.string(), v.trim()), USAGE_ANALYTICS_DEFAULT_ORIGIN),
    UMAMI_USER: v.pipe(v.string(), v.trim(), v.minLength(1)),
    UMAMI_PASSWORD: v.pipe(v.string(), v.minLength(1)),
});

const loginResponseSchema = v.object({
    token: v.pipe(v.string(), v.minLength(1)),
});

const metricValueSchema = v.union([
    v.number(),
    v.object({
        value: v.number(),
    }),
]);

const statsResponseSchema = v.object({
    pageviews: v.optional(metricValueSchema, 0),
    visitors: v.optional(metricValueSchema, 0),
});

const propertyCountRowSchema = v.object({
    value: v.union([v.string(), v.number(), v.boolean(), v.null()]),
    total: v.number(),
});

const propertyCountsResponseSchema = v.array(propertyCountRowSchema);

const githubReleaseSchema = v.object({
    draft: v.optional(v.boolean(), false),
    published_at: v.nullable(v.string()),
    assets: v.array(
        v.object({
            name: v.string(),
            download_count: v.number(),
        }),
    ),
});

function readMetricValue(metric: number | { readonly value: number }): number {
    return typeof metric === 'number' ? metric : metric.value;
}

function parseDaysArg(argv: readonly string[]): number {
    const flagIndex = argv.indexOf('--days');
    if (flagIndex === -1) {
        return 30;
    }
    const raw = argv[flagIndex + 1];
    const parsed = raw ? Number.parseInt(raw, 10) : Number.NaN;
    if (!Number.isFinite(parsed) || parsed < 1 || parsed > 365) {
        throw new Error(`Invalid --days value: ${raw ?? '(missing)'} (expected 1..365)`);
    }
    return parsed;
}

function readUmamiCredentials(envPath: string) {
    const values: Record<string, string> = {};
    if (existsSync(envPath)) {
        for (const rawLine of readFileSync(envPath, 'utf8').split(/\r?\n/u)) {
            const line = rawLine.trim();
            if (!line || line.startsWith('#')) {
                continue;
            }
            const eqIndex = line.indexOf('=');
            if (eqIndex <= 0) {
                continue;
            }
            const key = line.slice(0, eqIndex).trim();
            const val = line.slice(eqIndex + 1).trim();
            values[key] = val;
        }
    }

    const merged = {
        UMAMI_URL: process.env.UMAMI_URL || values.UMAMI_URL || USAGE_ANALYTICS_DEFAULT_ORIGIN,
        UMAMI_USER: process.env.UMAMI_USER || values.UMAMI_USER || '',
        UMAMI_PASSWORD: process.env.UMAMI_PASSWORD || values.UMAMI_PASSWORD || '',
    };

    const parsed = v.safeParse(umamiEnvSchema, merged);
    if (!parsed.success) {
        throw new Error(`Missing Umami credentials. Create ${envPath} with UMAMI_URL, UMAMI_USER, and UMAMI_PASSWORD.`);
    }
    return {
        url: parsed.output.UMAMI_URL.replace(/\/+$/u, ''),
        user: parsed.output.UMAMI_USER,
        password: parsed.output.UMAMI_PASSWORD,
    };
}

async function fetchJson(url: string, init: RequestInit): Promise<unknown> {
    const response = await fetch(url, init);
    if (!response.ok) {
        throw new Error(`Umami request failed (${response.status}) for ${new URL(url).pathname}`);
    }
    return (await response.json()) as unknown;
}

async function login(baseUrl: string, username: string, password: string): Promise<string> {
    const raw = await fetchJson(`${baseUrl}/api/auth/login`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username, password }),
    });
    return v.parse(loginResponseSchema, raw).token;
}

async function fetchSiteStats(baseUrl: string, token: string, websiteId: string, startAt: number, endAt: number) {
    const query = new URLSearchParams({
        startAt: String(startAt),
        endAt: String(endAt),
    });
    const raw = await fetchJson(`${baseUrl}/api/websites/${websiteId}/stats?${query.toString()}`, {
        headers: { Authorization: `Bearer ${token}` },
    });
    const parsed = v.parse(statsResponseSchema, raw);
    return {
        visitors: readMetricValue(parsed.visitors),
        pageviews: readMetricValue(parsed.pageviews),
    };
}

async function fetchEventPropertyCounts(
    baseUrl: string,
    token: string,
    websiteId: string,
    eventName: string,
    propertyName: string,
    startAt: number,
    endAt: number,
) {
    const query = new URLSearchParams({
        startAt: String(startAt),
        endAt: String(endAt),
        event: eventName,
        propertyName,
    });
    const raw = await fetchJson(`${baseUrl}/api/websites/${websiteId}/event-data/values?${query.toString()}`, {
        headers: { Authorization: `Bearer ${token}` },
    });
    return v.parse(propertyCountsResponseSchema, raw);
}

function readGithubReleaseDownloads(days: number): {
    readonly releases: number;
    readonly installersNet: number;
    readonly macAutoUpdatesNet: number;
} | null {
    try {
        const cutoff = new Date(Date.now() - days * DAY_MS).toISOString();
        const raw = execFileSync('gh', ['api', '--paginate', 'repos/evb0110/evb-viewer/releases?per_page=100'], {
            encoding: 'utf8',
            stdio: ['ignore', 'pipe', 'ignore'],
            maxBuffer: 32 * 1024 * 1024,
        });
        const normalized = raw.replace(/\]\s*\[/gu, ',');
        const parsedReleases = v.parse(v.array(githubReleaseSchema), JSON.parse(normalized));

        let releases = 0;
        let installersNet = 0;
        let macAutoUpdatesNet = 0;
        for (const release of parsedReleases) {
            if (release.draft || !release.published_at || release.published_at < cutoff) {
                continue;
            }
            releases += 1;
            const shaCount = release.assets.find((asset) => asset.name === 'SHA256SUMS')?.download_count ?? 1;
            for (const asset of release.assets) {
                const net = Math.max(0, asset.download_count - shaCount);
                if (/\.(?:dmg|exe|deb|AppImage|rpm|msi)$/iu.test(asset.name)) {
                    installersNet += net;
                } else if (/\.zip$/iu.test(asset.name)) {
                    macAutoUpdatesNet += net;
                }
            }
        }
        return { releases, installersNet, macAutoUpdatesNet };
    } catch {
        return null;
    }
}

function formatCountRows(rows: ReadonlyArray<{ readonly value: string | number | boolean | null; readonly total: number }>): string {
    if (rows.length === 0) {
        return 'none';
    }
    return rows.map((row) => `${String(row.value ?? 'unknown')}=${row.total}`).join(', ');
}

function sumFlagTrue(rows: ReadonlyArray<{ readonly value: string | number | boolean | null; readonly total: number }>): number {
    return rows.filter((row) => row.value === true || row.value === 'true' || row.value === 1).reduce((sum, row) => sum + row.total, 0);
}

async function main() {
    const days = parseDaysArg(process.argv.slice(2));
    const creds = readUmamiCredentials(DEFAULT_ENV_PATH);
    const token = await login(creds.url, creds.user, creds.password);
    const now = Date.now();
    const windows = Array.from(new Set([1, 7, days])).sort((a, b) => a - b);

    console.log(`EVB Viewer usage report (${creds.url}, window=${days}d)\n`);

    for (const [label, websiteId] of [
        ['landing', USAGE_ANALYTICS_WEBSITE_IDS.landing],
        ['web (vercel + yandex)', USAGE_ANALYTICS_WEBSITE_IDS.web],
    ] as const) {
        const summaries = await Promise.all(
            windows.map(async (windowDays) => {
                const stats = await fetchSiteStats(creds.url, token, websiteId, now - windowDays * DAY_MS, now);
                return `${windowDays}d: ${stats.visitors} visitors / ${stats.pageviews} views`;
            }),
        );
        console.log(`${label}: ${summaries.join(' | ')}`);
    }

    const startAt = now - days * DAY_MS;
    const [downloadsByPlatform, docsByKind, desktopDayOs, desktopWeekFlag, desktopMonthFlag, desktopOs, desktopVersion] = await Promise.all(
        [
            fetchEventPropertyCounts(creds.url, token, USAGE_ANALYTICS_WEBSITE_IDS.landing, 'download', 'platform', startAt, now),
            fetchEventPropertyCounts(creds.url, token, USAGE_ANALYTICS_WEBSITE_IDS.web, 'document_opened', 'documentKind', startAt, now),
            fetchEventPropertyCounts(creds.url, token, USAGE_ANALYTICS_WEBSITE_IDS.desktop, 'desktop_active', 'os', now - DAY_MS, now),
            fetchEventPropertyCounts(
                creds.url,
                token,
                USAGE_ANALYTICS_WEBSITE_IDS.desktop,
                'desktop_active',
                'newWeek',
                now - 7 * DAY_MS,
                now,
            ),
            fetchEventPropertyCounts(
                creds.url,
                token,
                USAGE_ANALYTICS_WEBSITE_IDS.desktop,
                'desktop_active',
                'newMonth',
                now - 30 * DAY_MS,
                now,
            ),
            fetchEventPropertyCounts(creds.url, token, USAGE_ANALYTICS_WEBSITE_IDS.desktop, 'desktop_active', 'os', startAt, now),
            fetchEventPropertyCounts(creds.url, token, USAGE_ANALYTICS_WEBSITE_IDS.desktop, 'desktop_active', 'version', startAt, now),
        ],
    );

    const desktopDau = desktopDayOs.reduce((sum, row) => sum + row.total, 0);
    const desktopWau = sumFlagTrue(desktopWeekFlag);
    const desktopMau = sumFlagTrue(desktopMonthFlag);

    console.log(`\nlanding downloads (${days}d): ${formatCountRows(downloadsByPlatform)}`);
    console.log(`web document_opened (${days}d): ${formatCountRows(docsByKind)}`);
    console.log(`desktop active: DAU(1d)=${desktopDau} | WAU(7d)=${desktopWau} | MAU(30d)=${desktopMau}`);
    console.log(`desktop pings by OS (${days}d): ${formatCountRows(desktopOs)}`);
    console.log(`desktop pings by version (${days}d): ${formatCountRows(desktopVersion)}`);

    const githubDownloads = readGithubReleaseDownloads(days);
    if (githubDownloads) {
        console.log(
            `\nGitHub release cross-check (${days}d, ${githubDownloads.releases} releases, net above SHA256SUMS baseline): installers=${githubDownloads.installersNet}, macAutoUpdates=${githubDownloads.macAutoUpdatesNet}`,
        );
    } else {
        console.log('\nGitHub release cross-check: unavailable (gh CLI not authenticated or offline)');
    }
}

await main();
