import { buildLandingLlmsTxt } from '~~/shared/seo';

export default defineEventHandler((event) => {
    const runtimeConfig = useRuntimeConfig(event);

    setHeader(event, 'content-type', 'text/plain; charset=utf-8');
    return buildLandingLlmsTxt({
        siteUrl: runtimeConfig.public.siteUrl,
        webAppUrl: runtimeConfig.public.webAppUrl,
        githubOwner: runtimeConfig.githubOwner,
        githubRepo: runtimeConfig.githubRepo,
    });
});
