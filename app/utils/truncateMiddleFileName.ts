export function truncateMiddleFileName(name: string) {
    const chars = Array.from(name);
    const dot = chars.lastIndexOf('.');
    const extensionLength = dot > 0 && chars.length - dot <= 9 ? chars.length - dot : 0;
    const tail = Math.min(Math.floor(chars.length / 2), 6 + extensionLength);
    return { start: chars.slice(0, chars.length - tail).join(''), end: chars.slice(chars.length - tail).join('') };
}
