import { captionedTutorials } from '~~/shared/tutorials';

export function useTutorials() {
    const { t, locale } = useTypedI18n();
    return computed(() => [
        // The first lesson has a separate recording with translated controls in each language.
        {
            slug: 'extract-pages',
            group: 'pages',
            film: `/films/extract-pages/${locale.value}`,
            captions: `/films/extract-pages/${locale.value}.vtt`,
            sharedFilm: false,
            desktopOnly: false,
            title: t('tutorials.extractPages.title'),
            aliases: t('tutorials.extractPages.aliases'),
            description: t('tutorials.extractPages.description'),
            steps: (['open', 'select', 'extract'] as const).map((id) => ({
                title: t(`tutorials.extractPages.${id}`),
                text: t(`tutorials.extractPages.${id}Text`),
            })),
        },
        ...captionedTutorials.map(({ slug, group, translations, desktopOnly = false }) => ({
            slug,
            group,
            film: `/films/${slug}/demo`,
            captions: `/films/${slug}/${locale.value}.vtt`,
            sharedFilm: true,
            desktopOnly,
            ...translations[locale.value],
        })),
    ]);
}
