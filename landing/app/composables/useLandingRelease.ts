import type { ILatestReleaseResponse } from '@releaseSelection';

export function useLandingRelease() {
    // Prerendered HTML is shared. Only the visitor may establish a rollout cohort.
    return useAsyncData(
        'latest-release-data',
        () => $fetch<ILatestReleaseResponse>('/api/releases/latest', { query: { view: 'downloads' } }),
        { server: false },
    );
}

export function useAndroidAvailability() {
    const { data } = useLandingRelease();
    return computed(() => data.value?.assets.some((asset) => asset.platform === 'android') ?? false);
}
