import { setTimeout as delay } from 'node:timers/promises';

export const linuxKeys = {
    end: 'End',
    space: 'space',
    '2': '2',
    '3': '3',
    '4': '4',
    note: 'ctrl+shift+n',
    place: 'pointer',
    commit: 'ctrl+Return',
    save: 'ctrl+s',
    close: 'ctrl+w',
    quit: 'ctrl+q',
    up: 'Up',
    down: 'Down',
    tab: 'Tab',
    enter: 'Return',
    escape: 'Escape',
    settings: 'ctrl+comma',
    'select-all': 'ctrl+a',
    u: 'u',
    p: 'p',
    d: 'd',
    a: 'a',
    t: 't',
    e: 'e',
    s: 's',
} as const satisfies Readonly<Record<string, string>>;

export async function waitUntil(description: string, check: () => Promise<boolean>, timeout = 60_000) {
    const deadline = Date.now() + timeout;
    do {
        if (await check()) {
            return;
        }
        await delay(300);
    } while (Date.now() < deadline);
    throw new Error('Timed out waiting for ' + description);
}
