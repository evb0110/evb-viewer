import * as v from 'valibot';

export type TUsageEventValue = string | number | boolean;
export type TUsageEventData = Record<string, TUsageEventValue>;

export interface IUsageAnalyticsConfig {
    readonly enabled: boolean;
    readonly endpoint: string;
    readonly websiteId: string;
}

export interface IUmamiEventInput {
    readonly websiteId: string;
    readonly hostname: string;
    readonly path: string;
    readonly referrer?: string | undefined;
    readonly language?: string | undefined;
    readonly screen?: string | undefined;
    readonly name?: string | undefined;
    readonly data?: Readonly<Record<string, TUsageEventValue | null | undefined>> | undefined;
}

export interface IUmamiPayload {
    readonly website: string;
    readonly hostname: string;
    readonly url: string;
    readonly referrer?: string;
    readonly language?: string;
    readonly screen?: string;
    readonly name?: string;
    readonly data?: TUsageEventData;
}

export interface IUmamiSendBody {
    readonly type: 'event';
    readonly payload: IUmamiPayload;
}

export type TUsageFetch = (input: string, init?: RequestInit) => Promise<{ readonly ok: boolean }>;

const nonEmptyTrimmedStringSchema = v.pipe(v.string(), v.trim(), v.minLength(1));

const usageAnalyticsConfigSchema = v.object({
    enabled: v.union([v.boolean(), v.number(), v.string()]),
    endpoint: v.optional(v.string(), ''),
    websiteId: v.optional(v.string(), ''),
});

function parseHttpUrl(value: string): URL | null {
    try {
        const parsed = new URL(value);
        return parsed.protocol === 'https:' || parsed.protocol === 'http:' ? parsed : null;
    } catch {
        return null;
    }
}

function isEnabledFlag(value: boolean | number | string): boolean {
    if (typeof value === 'boolean') {
        return value;
    }
    if (typeof value === 'number') {
        return value === 1;
    }
    const normalized = value.trim().toLowerCase();
    return normalized === '1' || normalized === 'true';
}

export function parseUsageAnalyticsConfig(raw: unknown): IUsageAnalyticsConfig | null {
    const parsed = v.safeParse(usageAnalyticsConfigSchema, raw);
    if (!parsed.success || !isEnabledFlag(parsed.output.enabled)) {
        return null;
    }

    const endpoint = parsed.output.endpoint.trim();
    const websiteId = parsed.output.websiteId.trim();
    if (!parseHttpUrl(endpoint) || !v.safeParse(nonEmptyTrimmedStringSchema, websiteId).success) {
        return null;
    }

    return {
        enabled: true,
        endpoint,
        websiteId,
    };
}

export function parseUsageAnalyticsOrigin(endpoint: string): string {
    const parsed = parseHttpUrl(endpoint.trim());
    return parsed ? parsed.origin : '';
}

export function stripUrlQueryAndFragment(rawPath: string): string {
    const trimmed = rawPath.trim();
    if (!trimmed) {
        return '/';
    }

    const parsed = parseHttpUrl(trimmed);
    const pathOnly = parsed ? parsed.pathname : (trimmed.split(/[?#]/u, 1)[0] ?? '/');
    if (!pathOnly) {
        return '/';
    }
    return pathOnly.startsWith('/') ? pathOnly : `/${pathOnly}`;
}

export function extractReferrerOrigin(rawReferrer: string | undefined): string {
    if (!rawReferrer) {
        return '';
    }
    const parsed = parseHttpUrl(rawReferrer.trim());
    return parsed ? parsed.origin : '';
}

function sanitizeEventData(raw: Readonly<Record<string, TUsageEventValue | null | undefined>> | undefined): TUsageEventData | undefined {
    if (!raw) {
        return undefined;
    }

    const cleaned: TUsageEventData = {};
    let hasEntry = false;
    for (const [key, value] of Object.entries(raw)) {
        if (value === null || value === undefined) {
            continue;
        }
        if (typeof value === 'number' && !Number.isFinite(value)) {
            continue;
        }
        cleaned[key] = value;
        hasEntry = true;
    }
    return hasEntry ? cleaned : undefined;
}

export function buildUmamiPayload(input: IUmamiEventInput): IUmamiSendBody {
    const referrer = extractReferrerOrigin(input.referrer);
    const language = input.language?.trim() || undefined;
    const screen = input.screen?.trim() || undefined;
    const name = input.name?.trim() || undefined;
    const data = sanitizeEventData(input.data);

    const payload: IUmamiPayload = {
        website: input.websiteId.trim(),
        hostname: input.hostname.trim(),
        url: stripUrlQueryAndFragment(input.path),
        ...(referrer ? { referrer } : {}),
        ...(language ? { language } : {}),
        ...(screen ? { screen } : {}),
        ...(name ? { name } : {}),
        ...(data ? { data } : {}),
    };

    return {
        type: 'event',
        payload,
    };
}

export async function sendUsageEvent(endpoint: string, body: IUmamiSendBody, fetchImpl: TUsageFetch = fetch): Promise<boolean> {
    if (!parseHttpUrl(endpoint)) {
        return false;
    }

    try {
        // Default text/plain content type avoids CORS preflight; Umami parses JSON from the body.
        const response = await fetchImpl(endpoint, {
            method: 'POST',
            body: JSON.stringify(body),
            keepalive: true,
            credentials: 'omit',
            mode: 'cors',
        });
        return response.ok;
    } catch {
        return false;
    }
}
