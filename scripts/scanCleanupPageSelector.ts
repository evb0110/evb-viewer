/** Pages of a selector such as `3,7-9`, in the order given. Empty tokens are skipped; a repeated page is an error. */
export function parsePageSelector(value: string, label = '--pages') {
    const pages = value
        .split(',')
        .map((token) => token.trim())
        .filter(Boolean)
        .flatMap((token) => {
            const [, first = '', last = first] = /^(\d+)(?:-(\d+))?$/u.exec(token) ?? [];
            const from = Number(first);
            const to = Number(last);
            if (!Number.isSafeInteger(from) || !Number.isSafeInteger(to) || from < 1 || to < from) {
                throw new Error(`Invalid page selector for ${label}: ${token}`);
            }
            return Array.from({ length: to - from + 1 }, (_, index) => from + index);
        });
    if (pages.length === 0 || new Set(pages).size !== pages.length) {
        throw new Error(`Invalid page selector for ${label}: ${value}`);
    }
    return pages;
}
