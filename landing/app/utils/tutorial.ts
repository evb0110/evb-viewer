import * as v from 'valibot';
import { LOCALE_CODES, type TLocale } from '~/i18n/locales';
import { detailScale } from '~~/shared/tutorialGesture';
import {
    isPortraitTutorialLayout,
    tutorialFilmStem,
    tutorialLayouts,
    tutorialPrimaryLayout,
    type TTutorialLayout,
    type TTutorialSlug,
} from '~~/shared/tutorials';

const name = v.pipe(v.string(), v.nonEmpty());
const stepId = v.pipe(name, v.regex(/^[a-z0-9]+(?:-[a-z0-9]+)*$/));
const positive = v.pipe(v.number(), v.gtValue(0));
const offset = v.pipe(v.number(), v.minValue(0));
const textSteps = v.pipe(v.array(v.object({ id: v.optional(stepId), title: name, text: name })), v.nonEmpty());
const translation = v.object({
    title: name,
    description: name,
    aliases: v.optional(v.string()),
    steps: v.optional(textSteps),
    phoneSteps: v.optional(textSteps),
});
const point = v.strictTuple([offset, offset]);
const gesture = v.object({ from: point, to: point, drag: v.boolean(), click: v.boolean() });
const detail = v.object({
    start: offset,
    end: positive,
    top: offset,
    x: offset,
    y: offset,
    w: positive,
    h: positive,
    gesture: v.optional(gesture),
});
const movie = v.object({
    width: positive,
    height: positive,
    duration: positive,
    steps: v.pipe(v.array(v.object({ id: stepId, start: offset })), v.nonEmpty()),
    details: v.array(detail),
    ru: v.optional(v.boolean()),
    ruDetails: v.optional(v.array(detail)),
});
const variants = v.partial(v.strictObject({ computer: movie, phone: movie, mac: movie, android: movie }));
type TMovie = v.InferOutput<typeof movie>;
export type TTutorialFilm = TMovie & { readonly src: string; readonly english: boolean };
export interface ITutorialStep {
    readonly id: string;
    readonly title: string;
    readonly text: string;
    readonly original: string | undefined;
    readonly start: number;
}
export interface ITutorialVariant {
    readonly view: TTutorialLayout;
    readonly steps: readonly ITutorialStep[];
    readonly film: TTutorialFilm | undefined;
}

export function formatLessonTime(t: number) {
    const seconds = Math.floor(t);
    return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}

function checkFilm(film: TMovie, context: string, view: TTutorialLayout) {
    const factor = detailScale / (isPortraitTutorialLayout(view) ? 2 : 1);
    const { width, height, steps, duration } = film;
    if (
        steps[0]?.start !== 0 ||
        steps.some(({ start }, i) => start >= duration || start <= (steps[i - 1]?.start ?? -1)) ||
        new Set(steps.map((s) => s.id)).size !== steps.length
    ) {
        throw new Error(`${context}: invalid chapter order`);
    }
    for (const cues of [film.details, film.ruDetails ?? []]) {
        if (
            cues.some(
                ({ start, end, top, x, y, w, h }, i) =>
                    start >= end ||
                    end > duration + 0.001 ||
                    start < (cues[i - 1]?.end ?? 0) ||
                    top !== (cues[i - 1]?.top ?? 0) + (cues[i - 1]?.h ?? 0) ||
                    x + w > width * factor ||
                    y + h > height * factor,
            )
        ) {
            throw new Error(`${context}: invalid detail region or timing`);
        }
    }
}

function tutorialStepKey(view: TTutorialLayout) {
    return isPortraitTutorialLayout(view) ? 'phoneSteps' : 'steps';
}

// Parse generated timing and editorial data together. A missing film leaves the
// written variant intact; a film that disagrees with the script fails the build.
export function readTutorial(slug: TTutorialSlug, rawCopy: unknown, rawMedia: unknown) {
    const copy = v.parse(v.record(v.picklist(LOCALE_CODES), translation), rawCopy);
    const media = v.parse(variants, rawMedia ?? {});
    const english = copy.en;
    if (!english) {
        throw new Error(`${slug}: missing English instructions`);
    }
    const primary = tutorialPrimaryLayout(slug);
    const views: TTutorialLayout[] = [primary];
    if (primary !== 'android' && english.phoneSteps) {
        views.push('phone');
    }
    for (const view of tutorialLayouts) {
        const film = media[view];
        const context = `${slug}/${view}`;
        if (!views.includes(view)) {
            if (film) {
                throw new Error(`${context}: film without script`);
            }
            continue;
        }
        if (film) {
            checkFilm(film, context, view);
        }
        const key = tutorialStepKey(view);
        const source = english[key];
        if (!source || (film && film.steps.length !== source.length)) {
            throw new Error(`${context}: chapter count differs from script`);
        }
        for (const lang of LOCALE_CODES) {
            const text = copy[lang]?.[key];
            if (!text || text.length !== source.length || text.some((s, i) => s.id && s.id !== (film?.steps[i]?.id ?? source[i]?.id))) {
                throw new Error(`${context}: check chapter order and translation for ${lang}`);
            }
        }
    }
    return (locale: TLocale) => {
        const local = copy[locale];
        if (!local) {
            throw new Error(`${slug}: missing translation for ${locale}`);
        }
        const layouts = views.map((view): ITutorialVariant => {
            const film = media[view];
            const russian = locale === 'ru' && film?.ru === true;
            const showOriginal = Boolean(film && !russian && locale !== 'en');
            const key = tutorialStepKey(view);
            const original = english[key];
            const steps = local[key];
            if (!steps) {
                throw new Error(`${slug}: missing ${view} steps`);
            }
            return {
                view,
                film: film
                    ? {
                          ...film,
                          src: `/films/${slug}/${tutorialFilmStem(view, russian)}`,
                          english: showOriginal,
                          details: russian && film.ruDetails ? film.ruDetails : film.details,
                      }
                    : undefined,
                steps: steps.map(({ title, text }, i) => ({
                    id: film?.steps[i]?.id ?? original?.[i]?.id ?? `step-${i + 1}`,
                    title,
                    text,
                    start: film?.steps[i]?.start ?? 0,
                    original: showOriginal && original?.[i]?.title !== title ? original?.[i]?.title : undefined,
                })),
            };
        });
        return { slug, title: local.title, description: local.description, aliases: local.aliases, layouts };
    };
}
