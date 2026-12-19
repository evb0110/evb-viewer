import { buildLandingRobotsTxt } from '~~/shared/seo';

export default defineEventHandler((event) => {
    const runtimeConfig = useRuntimeConfig(event);

    setHeader(event, 'content-type', 'text/plain; charset=utf-8');
    return buildLandingRobotsTxt(runtimeConfig.public.siteUrl);
});
