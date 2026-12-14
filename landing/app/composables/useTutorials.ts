import { tutorialGroups, type TTutorialSlug } from '~~/shared/tutorials';
import { readTutorial } from '~/utils/tutorial';

const scripts = import.meta.glob('../tutorials/*.json', { eager: true, import: 'default' });
const media = import.meta.glob('../tutorial-media/*.json', { eager: true, import: 'default' });
const lessons = tutorialGroups
    .map((group) => group.slugs)
    .flat()
    .map((slug: TTutorialSlug) => readTutorial(slug, scripts[`../tutorials/${slug}.json`], media[`../tutorial-media/${slug}.json`]));

export function useTutorials() {
    const { locale } = useTypedI18n();
    return computed(() => lessons.map((entry) => entry(locale.value)));
}
