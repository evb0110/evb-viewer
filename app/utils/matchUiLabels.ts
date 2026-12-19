// These labels are translated UI strings. Keep document text searches and
// file matching independent of the command and preference filters.
function foldLabel(text: string) {
    return text.toLowerCase().normalize('NFD').replace(/\p{M}/gu, '');
}

export function matchUiLabels(query: string) {
    const words = foldLabel(query.trim()).split(/\s+/u);
    return (...labels: string[]) => {
        const text = foldLabel(labels.join(' '));
        return words.every((word) => text.includes(word));
    };
}
