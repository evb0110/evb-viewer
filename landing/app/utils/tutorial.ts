// Matches a search query against lesson text regardless of case, accents, punctuation and PDF spelling.
export function searchableTutorialText(text: string) {
    return text
        .normalize('NFD')
        .replace(/\p{Mark}/gu, '')
        .toLowerCase()
        .replace(/[^\p{L}\p{N}]+/gu, ' ')
        .replace(/(?:^| )(?:пдф|pdf)(?:кой|к[аиуе]|ок)?(?= |$)/gu, ' pdf')
        .trim();
}

export function formatLessonTime(t: number) {
    const seconds = Math.floor(t);
    return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}
