/** Same spelling in a profile and in a reading; a Latin probe cannot reproduce every accent. */
export function foldOcrLanguageText(text: string) {
    return text
        .normalize('NFD')
        .replace(/\p{M}/gu, '')
        .toLowerCase()
        .replaceAll('ß', 'ss')
        .replaceAll('ł', 'l')
        .replaceAll('ø', 'o')
        .replaceAll('æ', 'ae')
        .replaceAll('œ', 'oe')
        .replaceAll('đ', 'd')
        .replaceAll('ı', 'i')
        .replaceAll('þ', 'th')
        .replaceAll('ð', 'd')
        .replaceAll('ſ', 's');
}

export function ocrLanguageWords(text: string) {
    return (
        text
            .normalize('NFC')
            .toLowerCase()
            .match(/\p{L}[\p{L}\p{M}]*/gu) ?? []
    );
}
