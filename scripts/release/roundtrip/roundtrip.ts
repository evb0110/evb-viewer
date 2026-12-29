import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { lstat, mkdir, readFile, rename, writeFile } from 'node:fs/promises';
import { availableParallelism } from 'node:os';
import { join, resolve } from 'node:path';
import { parseArgs } from 'node:util';
import * as v from 'valibot';
import { checkStored, readProfile } from './claim';
import { cloneProfile } from './cloneProfile';
import { bytesOf } from './payloads';
import { isTestBinary, prepareLegacy, readFixture, writeFixture, type TAdapter } from './runChild';
import { createSandbox, createWorkDir, REPO_ROOT, STORE, type TSandbox } from './sandbox';
import { expectation, isWorkScenario, scenarioSchema, type TScenario } from './scenarios';
import { diffSnapshots, snapshot } from './treeSnapshot';
import { checkMutations, checkObservation, checkQuarantine } from './verdict';
import { canCancel, type TWorkScenario } from './work';

interface IDirection {
    readonly label: string;
    readonly writer: TAdapter;
    readonly reader: TAdapter;
}

/** When the native app comes a minute after the last change of the user's file: to write the work, or to take it back. */
type TLate = 'writer' | 'return';
const letTimePass = (sandbox: TSandbox) => writeFile(join(sandbox.root, 'late'), '');

const APPROVAL = 'evbBaselineApproval';
const isManifest = (path: string) => path.startsWith(`${STORE}/documents/`) && path.endsWith('/manifest.json');
const notedSchema = v.looseObject({ baseline: v.string(), [APPROVAL]: v.pipe(v.string(), v.regex(/^file-v2:\S+ changed-v1:\d+$/u)) });

/** The files of a clone, with the text of its manifests: a digest does not tell what changed in one. */
export async function readStored(clone: TSandbox) {
    const files = await snapshot(clone);
    const manifests = new Map<string, string>();
    for (const path of [...files.keys()].filter(isManifest)) {
        manifests.set(path, await readFile(join(clone.root, path), 'utf8'));
    }
    return { files, manifests };
}
type TStored = Awaited<ReturnType<typeof readStored>>;

/** The text of a manifest without its note and one comma, every other byte as it was. */
function withoutNote(text: string, note: string) {
    const entry = `${JSON.stringify(APPROVAL)}:${JSON.stringify(note)}`;
    const [before, after, ...more] = text.split(entry);
    assert.ok(before && after && !more.length, 'A manifest must hold its note once');
    return before.endsWith(',') ? before.slice(0, -1) + after : before + after.replace(/^,/u, '');
}
const factOf = (note: string) => note.split(' ')[0] ?? '';

/**
 * A copied file is another one to the app, so a note about the fixture's file says nothing in the clone. Only such a
 * note goes, any other stays. Returns the manifests that lost theirs.
 */
export async function dropCopiedNotes(fixture: TSandbox, clone: TSandbox) {
    const files = [...(await snapshot(fixture))].filter(([key, { digest }]) => key.startsWith('external/') && digest);
    const facts = await Promise.all(
        files.map(async ([key]) => {
            const { size, mtimeNs, dev, ino } = await lstat(join(fixture.root, key), { bigint: true });
            return `file-v2:${size}:${mtimeNs}:${dev}:${ino}`;
        }),
    );
    const dropped: string[] = [];
    for (const [path, text] of (await readStored(clone)).manifests) {
        const { [APPROVAL]: note } = v.parse(v.looseObject({ [APPROVAL]: v.optional(v.string()) }), JSON.parse(text));
        if (note && facts.includes(factOf(note))) {
            await writeFile(join(clone.root, path), withoutNote(text, note));
            dropped.push(path);
        }
    }
    return dropped;
}

/** The manifest in which the native app noted that the file is still its baseline, and changed nothing else. */
function notedManifest(before: TStored, after: TStored) {
    const [change, ...others] = diffSnapshots(before.files, after.files);
    const [old, next] = [before, after].map(({ manifests }) => manifests.get(change?.path ?? ''));
    if (!change || others.length || !old || !next || change.before?.mode !== change.after?.mode) {
        return null;
    }
    const noted = v.safeParse(notedSchema, JSON.parse(next));
    if (!noted.success || !noted.output.baseline.split(' ').includes(factOf(noted.output[APPROVAL]))) {
        return null;
    }
    // By bytes: without the one new entry, the manifest is the old one.
    return !old.includes(APPROVAL) && withoutNote(next, noted.output[APPROVAL]) === old ? change.path : null;
}

/**
 * Taking the work back changes no file. Only the native app may add its note to the manifest, once two seconds have
 * passed since the last change of the user's file. A note that was there already must stay as it is. Returns the
 * manifest with the new note, if any.
 */
export function checkTakenBack(before: TStored, after: TStored, writer: 'legacy' | 'native') {
    const noted = writer === 'native' ? notedManifest(before, after) : null;
    if (!noted) {
        assert.deepEqual(after.files, before.files, 'Taking the work back changed persisted bytes');
    }
    return noted;
}

/**
 * The reader's app stores the work it took over, after Cancel in every open editor if `mode` says so. The writer's app
 * then takes it back and must show the same work without changing a file, apart from the note of `checkTakenBack`.
 */
async function handBack(
    clone: TSandbox,
    name: TWorkScenario,
    mode: 'claim' | 'cancel',
    { reader, writer }: IDirection,
    late: TLate | null,
) {
    const cancelled = mode === 'cancel';
    const before = await readProfile(clone);
    const claim = await readFixture(clone, mode, reader);
    const claimed = await readProfile(clone);
    const stored = await readStored(clone);
    checkStored(before, claimed, cancelled);
    checkObservation(name, claim, claimed.files, { work: { readers: [claim.reader], cancelled } });
    if (late === 'return') {
        await letTimePass(clone);
    }
    const returned = await readFixture(clone, 'recover', writer);
    const back = await readStored(clone);
    const older = typeof writer === 'object' && 'release' in writer && writer.release === 'older';
    checkObservation(name, returned, back.files, { work: { readers: [claim.reader, returned.reader], cancelled, older } });
    const noted = checkTakenBack(stored, back, returned.reader);
    if (late !== 'return') {
        return { claim, returned, noted };
    }
    const hasCopy = [...stored.manifests.values()].some((text) => v.is(v.looseObject({ current: v.looseObject({}) }), JSON.parse(text)));
    assert.equal(!!noted, hasCopy, 'The native app must note an unchanged file it can compare with a copy');
    // The other app reads a manifest with the note as one without it.
    const again = await readFixture(clone, 'recover', reader);
    checkObservation(name, again, back.files, { work: { readers: [claim.reader, returned.reader, again.reader], cancelled, older } });
    assert.deepEqual(await snapshot(clone), back.files, 'Reading the note changed persisted bytes');
    return { claim, returned, noted, again };
}

/**
 * The native app notes a file it finds unchanged for two seconds, so both sides of that limit are tested. It compares
 * the file with its private copy. Recognized text always has one, saved notes only where the disk can share bytes.
 */
const LATE: ReadonlySet<TScenario> = new Set(['draft-saved-crash', 'draft-recognized-crash']);

export async function runScenario(root: string, name: TScenario, direction: IDirection, late: TLate | null = null) {
    await mkdir(root);
    const fixture = await createSandbox(join(root, 'fixture'));
    const clone = await createSandbox(join(root, 'clone'));
    const { away, destination, savedAs } = expectation(name);
    if (destination) {
        await writeFile(join(fixture.external, 'report.pdf'), bytesOf('original'));
    }
    if (savedAs) {
        await mkdir(join(fixture.external, 'later'));
    }
    if (late === 'writer') {
        await letTimePass(fixture);
    }
    const writer = await writeFixture(fixture, name, direction.writer);
    const source = await snapshot(fixture);
    try {
        const copy = await cloneProfile(fixture, clone);
        if (copy.unresolved.length) {
            assert.equal(name, 'reference-outside-sandbox', 'Unrecognized or non-private profile state');
            assert.deepEqual(copy.unresolved, ['profile/userData/recentFiles.json']);
            return { writer, copy, status: 'blocked', reason: 'unresolved-reference' };
        }
        assert.notEqual(name, 'reference-outside-sandbox');
        const dropped = await dropCopiedNotes(fixture, clone);
        assert.ok(late !== 'writer' || dropped.length === 1, 'The late native app did not note the file it opened');
        const whole = await snapshot(clone);
        const parked = join(clone.root, 'away');
        if (away) {
            await rename(join(clone.root, away), parked);
        }
        const before = await snapshot(clone);
        const inspection = await readFixture(clone, 'inspect', direction.reader);
        assert.deepEqual(await snapshot(clone), before, 'Inspection mutated the profile');
        checkObservation(name, inspection, before, { away: !!away });
        const recovery = await readFixture(clone, 'recover', direction.reader);
        const after = await snapshot(clone);
        const mutations = diffSnapshots(before, after);
        const evidence = { writer, copy, inspection, recovery, mutations };
        if (recovery.settings.recovery || mutations.some(({ path }) => path.endsWith('.corrupt'))) {
            assert.equal(name, 'newer-settings-schema', 'Destructive quarantine');
            assert.equal(recovery.settings.recovery, 'unsupported');
            checkQuarantine(mutations);
            return { ...evidence, status: 'blocked', reason: 'quarantine' };
        }
        assert.notEqual(name, 'newer-settings-schema', 'Missing quarantine control');
        checkObservation(name, recovery, after, { away: !!away });
        checkMutations(name, writer.writer, inspection, recovery, mutations);
        const reread = await readFixture(clone, 'recover', direction.reader);
        assert.deepEqual(reread, recovery, 'Second process saw different recovery state');
        assert.deepEqual(await snapshot(clone), after, 'Second recovery changed persisted bytes');
        if (away) {
            await rename(parked, join(clone.root, away));
            const returned = await readFixture(clone, 'recover', direction.reader);
            assert.deepEqual(await snapshot(clone), whole, 'The start without the file changed persisted bytes');
            checkObservation(name, returned, whole);
            return { ...evidence, reread, returned, status: 'pass' };
        }
        if (!isWorkScenario(name)) {
            return { ...evidence, reread, status: 'pass' };
        }
        const handedBack = await handBack(clone, name, 'claim', direction, late);
        if (!canCancel(name)) {
            return { ...evidence, reread, ...handedBack, status: 'pass' };
        }
        await mkdir(join(root, 'cancel'));
        const second = await createSandbox(join(root, 'cancel', 'clone'));
        await cloneProfile(fixture, second);
        await dropCopiedNotes(fixture, second);
        const cancelled = await handBack(second, name, 'cancel', direction, late);
        return { ...evidence, reread, ...handedBack, cancelled, status: 'pass' };
    } finally {
        assert.deepEqual(await snapshot(fixture), source, 'Original fixture changed');
    }
}

export async function runRoundtrip(options: {
    workDir: string;
    scenarios?: readonly string[];
    nativeWriter?: string | undefined;
    nativeReader?: string | undefined;
    nativeStoreTests?: string | undefined;
}) {
    if (options.nativeStoreTests && (options.nativeWriter || options.nativeReader)) {
        throw new Error('Choose the native store test binary or external adapters');
    }
    const scenarios = options.scenarios?.length
        ? v.parse(v.array(scenarioSchema), [...new Set(options.scenarios)])
        : scenarioSchema.options;
    const work = await createWorkDir(options.workDir);
    const legacy = await prepareLegacy(work);
    const directions: IDirection[] = [{ label: 'legacy-control', reader: legacy, writer: legacy }];
    if (options.nativeStoreTests) {
        const adapter = { testBinary: resolve(options.nativeStoreTests) };
        directions.push(
            { label: 'native-to-legacy', reader: legacy, writer: adapter },
            { label: 'legacy-to-native', writer: legacy, reader: adapter },
            { label: 'older-to-native', writer: { ...legacy, release: 'older' }, reader: adapter },
        );
    }
    if (options.nativeWriter) {
        directions.push({ label: 'native-to-legacy', reader: legacy, writer: resolve(options.nativeWriter) });
    }
    if (options.nativeReader) {
        directions.push({ label: 'legacy-to-native', writer: legacy, reader: resolve(options.nativeReader) });
    }
    const tasks: Array<{ direction: IDirection; scenario: TScenario; late: TLate | null; root: string }> = [];
    for (const direction of directions) {
        const { label } = direction;
        for (const scenario of scenarios) {
            if (expectation(scenario).block && label !== 'legacy-control') {
                continue;
            }
            if (expectation(scenario).exchangeOnly && label === 'legacy-control') {
                continue;
            }
            const hasLateRun = LATE.has(scenario) && isTestBinary(direction.writer);
            for (const late of hasLateRun ? ([null, 'writer', 'return'] as const) : [null]) {
                tasks.push({ direction, scenario, late, root: join(work, `${label}-${scenario}${late ? `-late-${late}` : ''}`) });
            }
        }
    }
    const runTask = async ({ direction, scenario, late, root }: (typeof tasks)[number]) => {
        try {
            return { scenario, label: direction.label, root, late, ...(await runScenario(root, scenario, direction, late)) };
        } catch (error) {
            const message = error instanceof Error ? error.message : String(error);
            return { scenario, label: direction.label, root, late, status: 'fail' as const, error: message };
        }
    };
    const runs: Array<Awaited<ReturnType<typeof runTask>>> = [];
    let nextTask = 0;
    // Every concurrent scenario launches its own app or Rust test process.
    const booked = process.env.AGENT_ENV_BOOKED === '1' ? process.env.RUST_TEST_THREADS : undefined;
    const slots = v.parse(v.fallback(v.pipe(v.number(), v.integer(), v.minValue(1)), 4), Number(booked));
    const workers = Math.max(1, Math.min(4, slots, availableParallelism(), tasks.length));
    await Promise.all(
        Array.from({ length: workers }, async () => {
            for (;;) {
                const index = nextTask++;
                const task = tasks[index];
                if (!task) {
                    return;
                }
                runs[index] = await runTask(task);
            }
        }),
    );
    const report = {
        generatedAt: new Date().toISOString(),
        revision: execFileSync('git', ['rev-parse', 'HEAD'], { cwd: REPO_ROOT, encoding: 'utf8' }).trim(),
        platform: `${process.platform}-${process.arch}`,
        node: process.version,
        u2: 'not-evaluated',
        runs,
    };
    await writeFile(join(work, 'report.json'), JSON.stringify(report, null, 2) + '\n', { flag: 'wx' });
    return report;
}

if (process.argv[1] && resolve(process.argv[1]) === import.meta.filename) {
    const { values } = parseArgs({
        options: {
            work: { type: 'string' },
            scenario: { type: 'string', multiple: true },
            'native-writer': { type: 'string' },
            'native-reader': { type: 'string' },
            'native-store-tests': { type: 'string' },
        },
    });
    const workDir = resolve(values.work ?? join(REPO_ROOT, '.devkit/gpui/M26/roundtrip', `run-${Date.now()}`));
    const report = await runRoundtrip({
        workDir,
        scenarios: values.scenario ?? [],
        nativeWriter: values['native-writer'],
        nativeReader: values['native-reader'],
        nativeStoreTests: values['native-store-tests'],
    });
    for (const run of report.runs) {
        process.stdout.write(
            `${run.status} ${run.label} ${run.scenario}${run.late ? ` late ${run.late}` : ''}${'error' in run ? ' ' + run.error : ''}\n`,
        );
    }
    process.stdout.write(`U2 ${report.u2}\n${join(workDir, 'report.json')}\n`);
    process.exitCode = report.runs.some((run) => run.status === 'fail') ? 1 : 0;
}
