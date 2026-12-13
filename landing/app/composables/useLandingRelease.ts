import type { ILatestReleaseResponse } from '@releaseSelection';

export function useLandingRelease() {
    const requestFetch = useRequestFetch();
    const requestEvent = import.meta.server ? useRequestEvent() : undefined;
    // Docs and features are prerendered. Resolve their rollout cohort on the
    // visitor's device, never at build time.
    return useAsyncData<ILatestReleaseResponse>(
        'latest-release-data',
        async () => {
            if (import.meta.server && requestEvent) {
                return await requestFetch<ILatestReleaseResponse>('/api/releases/latest', {
                    onResponse({ response }) {
                        const setCookies = response.headers.getSetCookie?.() ?? [];
                        for (const cookie of setCookies) {
                            requestEvent.node.res.appendHeader('set-cookie', cookie);
                        }
                    },
                });
            }

            return await $fetch<ILatestReleaseResponse>('/api/releases/latest');
        },
        { server: !import.meta.prerender },
    );
}

export function useAndroidAvailability() {
    const { data } = useLandingRelease();
    return computed(() => data.value?.assets.some((asset) => asset.platform === 'android') ?? false);
}
