import assert from 'node:assert/strict';
import type { TObservation } from './contract';
import { payloadDigest } from './payloads';
import { STORE } from './sandbox';
import { expectation, isWorkScenario, type TScenario } from './scenarios';
import type { TMutation, TSnapshot } from './treeSnapshot';
import { checkWork, type IWorkHistory } from './work';

const original = 'external/report.pdf';
const later = 'external/later/report.pdf';

interface ICircumstances {
    /** The file cannot be reached. */
    readonly away?: boolean;
    /** The observing app alone, unless others replayed the work before it. */
    readonly work?: IWorkHistory;
}

export function checkObservation(name: TScenario, data: TObservation, tree: TSnapshot, circumstances: ICircumstances = {}) {
    const { away = false, work = { readers: [data.reader] } } = circumstances;
    const expected = expectation(name);
    const published = name.startsWith('publish-');
    const earlier = name === 'earlier-unsettled-crash';
    const inspecting = data.mode === 'inspect';
    const destination = expected.savedAs ? later : original;
    assert.equal(data.removedDocuments, 0, 'Startup collection lost state');
    assert.equal(data.settings.recovery, null, 'Settings were rejected');
    assert.equal(data.settings.present, name.startsWith('newer-') || name === 'graceful-quit');
    if (name === 'graceful-quit' || name.startsWith('newer-')) {
        assert.ok(data.settings.author, 'Lost author setting');
    }
    if (name === 'graceful-quit') {
        assert.ok(data.settings.nightly, 'Lost Nightly channel');
    }
    assert.equal(data.settings.extension, name === 'newer-unknown-settings-key');
    assert.deepEqual(data.recentFiles, name === 'forward-edits-crash' ? [later, original] : name === 'graceful-quit' ? [original] : []);
    assert.equal(tree.get(destination)?.digest, away ? undefined : expected.destination, 'Unexpected saved bytes');
    if (earlier && inspecting) {
        assert.ok(!tree.has(original));
        assert.equal(tree.get('external/.report.pdf.evb-replaced')?.digest, payloadDigest('original'));
    } else if (expected.savedAs) {
        assert.equal(tree.get(original)?.digest, payloadDigest('original'), 'Save As changed the original');
    }
    assert.equal(data.documents.length, expected.current ? 1 : 0, 'Unexpected document count');
    assert.deepEqual(
        data.checkpoints,
        data.documents.map((doc) => doc.id),
        'Missing or extra checkpoint reference',
    );
    const strays = name === 'stale-record-crash' ? 1 : 0;
    assert.deepEqual(data.strays, { unreadable: strays, dangling: strays }, 'Unexpected stray window records');
    const doc = data.documents[0];
    if (!doc) {
        return;
    }
    assert.equal(doc.destination, destination);
    assert.equal(doc.destinationDigest, away ? null : expected.destination);
    assert.equal(doc.current, away && expected.readsDestination ? null : expected.current, 'Lost committed revision');
    if (isWorkScenario(name)) {
        assert.ok(doc.drafts, 'Lost draft');
        if (!inspecting) {
            checkWork(name, doc.work, work);
        }
    } else {
        assert.equal(doc.drafts, expected.drafts ?? null, 'Lost draft');
    }
    assert.equal(doc.dirty, (inspecting && (published || earlier)) || !!expected.dirty);
    assert.equal(doc.pendingPublish, inspecting && published, 'Incorrect interrupted publish state');
    assert.equal(doc.unsettled, inspecting && earlier ? 1 : 0);
    assert.equal(doc.protected, name === 'draft-decrypted-crash', 'Lost that the file has a password');
    if (expected.history) {
        assert.ok(
            doc.history.some((revision) => revision.digest === expected.history),
            'Missing undo or redo prefix',
        );
    }
}

export function checkMutations(
    name: TScenario,
    writer: 'native' | 'legacy',
    before: TObservation,
    after: TObservation,
    changes: TMutation[],
) {
    const doc = before.documents[0];
    const dir = `${STORE}/documents/${doc?.id}/`;
    const removed = changes.filter((change) => !change.after);
    if (name === 'earlier-unsettled-crash') {
        // The native publisher chooses a fresh stage name. The legacy writer seeds a known one.
        const stage = removed.find(({ path }) => /^external\/\.[0-9a-f]{16}\.tmp$/u.test(path));
        assert.ok(stage);
        assert.equal(stage.before?.digest, payloadDigest('edited'));
        if (writer === 'legacy') {
            assert.equal(stage.path, 'external/.0123456789abcdef.tmp');
        }
        assert.deepEqual(
            changes.map(({ path }) => path).sort(),
            [original, 'external/.report.pdf.evb-replaced', stage.path, `${dir}manifest.json`].sort(),
        );
        assert.equal(removed.length, 2);
    } else if (name.startsWith('publish-')) {
        assert.ok(changes.some(({ path, before: old, after: next }) => path === `${dir}manifest.json` && old && next));
        if (name === 'publish-intent-crash') {
            assert.equal(removed.length, 1);
            assert.match(removed[0]?.path ?? '', /^external\/\.[0-9a-f]{16}\.tmp$/u);
            assert.equal(removed[0]?.before?.digest, payloadDigest('edited'));
        }
        assert.equal(changes.length, name === 'publish-intent-crash' ? 2 : 1);
    } else if (name === 'partial-append-crash') {
        assert.equal(changes.length, 1);
        assert.ok(changes[0]?.path.startsWith(dir));
        assert.equal(changes[0]?.before?.digest, payloadDigest('original', 'appendA', 'partialTail'));
        assert.equal(changes[0]?.after?.digest, doc?.current);
    } else if (name === 'uncommitted-rewrite-crash' || name === 'redo-prefix-crash') {
        assert.equal(changes.length, 1);
        assert.ok(removed[0]?.path.startsWith(dir));
        assert.equal(
            removed[0]?.before?.digest,
            name === 'redo-prefix-crash' ? payloadDigest('original', 'appendA', 'appendB') : payloadDigest('editedAgain'),
        );
    } else if (name === 'full-disk-crash') {
        // The refused rewrite may leave its file for the next start to remove. So may the refused save: a release
        // that copies the original for undo first leaves that copy, which no manifest names.
        assert.deepEqual(
            changes.filter(({ path, before: old, after: next }) => {
                const rewritten = path.startsWith(dir) && old?.digest === payloadDigest('editedAgain');
                const undoCopy = path === `${dir}r1.pdf` && old?.digest === payloadDigest('original');
                return next || !(rewritten || undoCopy);
            }),
            [],
            'Unexpected recovery mutation',
        );
    } else {
        assert.deepEqual(changes, [], 'Unexpected recovery mutation');
    }
    assert.deepEqual(
        after.documents.map(({ id, revision, history }) => ({ id, revision, history })),
        before.documents.map(({ id, revision, history }) => ({ id, revision, history })),
        'Recovery changed revision identity or history',
    );
}

export function checkQuarantine(changes: TMutation[]) {
    const originalSettings = changes.find(({ path }) => path === 'profile/userData/settings.json');
    const backup = changes.find(({ path }) => /^profile\/userData\/settings\.json\.\d+\.corrupt$/u.test(path));
    assert.equal(changes.length, 2);
    assert.ok(originalSettings?.before?.digest && originalSettings.after);
    assert.equal(backup?.after?.digest, originalSettings.before.digest, 'Quarantine did not preserve the original bytes');
}
