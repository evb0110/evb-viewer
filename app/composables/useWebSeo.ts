import { formatWebTitleTemplate } from '@app/utils/appWindowTitle';

// Static crawler metadata (description, OpenGraph, Twitter, canonical, and
// JSON-LD) is emitted into the HTML shell by server/plugins/staticDocumentHead.ts
// so client Unhead only manages the live localized title and document lang.
export const useWebSeo = () => {
    const { locale, t } = useTypedI18n();

    useHead(() => ({
        htmlAttrs: { lang: locale.value },
        title: t('seo.title'),
        titleTemplate: (title) => formatWebTitleTemplate(title, t('app.webTitle')),
    }));
};
