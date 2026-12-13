export const USAGE_ANALYTICS_DEFAULT_ORIGIN = 'https://stats.evb-viewer.com';
export const USAGE_ANALYTICS_DEFAULT_ENDPOINT = `${USAGE_ANALYTICS_DEFAULT_ORIGIN}/api/send`;

export const USAGE_ANALYTICS_WEBSITE_IDS = {
    landing: '4b5d9f83-c54d-40e8-af12-95b249db26d0',
    web: '92a7e187-d86e-40e7-822d-e0836c563297',
    desktop: '6e36ef5a-d77e-4150-adc2-fe0aade06c0e',
} as const satisfies {
    readonly landing: string;
    readonly web: string;
    readonly desktop: string;
};

export const USAGE_ANALYTICS_DESKTOP_HOSTNAME = 'desktop.evb-viewer.com';
