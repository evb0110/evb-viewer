import { localizeLandingPath } from '~~/shared/localeRoutes';

export function useLocalePath() {
    const { locale } = useTypedI18n();
    return (path: string) => localizeLandingPath(path, locale.value);
}
