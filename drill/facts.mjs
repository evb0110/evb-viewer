// A copied profile has other file numbers, which both apps compare. Keeps the drill's copies equal to the original:
// facts.mjs save FACTS.json DIR... | rebind FACTS.json STORE
// Only facts that were true at the time of the copy are renewed; a fact that was stale stays stale.
import { lstatSync, readFileSync, readdirSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
const [step, file, ...dirs] = process.argv.slice(2);
const fact = (path) => {
    const s = statSync(path, { bigint: true });
    return `file-v2:${s.size}:${s.mtimeNs}:${s.dev}:${s.ino}`;
};
const walk = (dir) =>
    readdirSync(dir).flatMap((name) => {
        const p = join(dir, name);
        const s = lstatSync(p);
        return s.isDirectory() ? walk(p) : s.isFile() ? [p] : [];
    });
if (step === 'save') {
    writeFileSync(
        file,
        JSON.stringify(
            Object.fromEntries(
                dirs
                    .flatMap(walk)
                    .filter((p) => p.endsWith('.pdf'))
                    .map((p) => [p, fact(p)]),
            ),
        ),
    );
} else {
    const map = new Map(Object.entries(JSON.parse(readFileSync(file, 'utf8'))).map(([path, old]) => [old, fact(path)]));
    let count = 0;
    for (const p of walk(dirs[0]).filter((x) => x.endsWith('.json'))) {
        const before = readFileSync(p, 'utf8');
        const after = before.replace(/file-v2:\d+:\d+:\d+:\d+/gu, (old) => {
            const now = map.get(old);
            if (!now) {
                return old;
            }
            count++;
            return now;
        });
        if (after !== before) {
            const { atime, mtime } = statSync(p);
            writeFileSync(p, after);
            utimesSync(p, atime, mtime);
        }
    }
    console.log(`renewed ${count} file facts`);
}
