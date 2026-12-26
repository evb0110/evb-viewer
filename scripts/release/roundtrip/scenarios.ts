import * as v from 'valibot';
import { jsonDigest, DRAFT, payloadDigest } from './payloads';
import { workScenarioSchema, type TWorkScenario } from './work';

export const scenarioSchema = v.picklist([
    'graceful-quit',
    'saved-then-crash',
    'unsaved-drafts-crash',
    'forward-edits-crash',
    'earlier-unsettled-crash',
    'partial-append-crash',
    'uncommitted-rewrite-crash',
    'publish-intent-crash',
    'publish-ack-lost-crash',
    'redo-prefix-crash',
    'stale-record-crash',
    'full-disk-crash',
    'unreachable-folder-crash',
    'unreachable-file-crash',
    'newer-unknown-settings-key',
    'newer-settings-schema',
    'reference-outside-sandbox',
    ...workScenarioSchema.options,
]);
export type TScenario = v.InferOutput<typeof scenarioSchema>;

const ORIGINAL = payloadDigest('original');
const EDITED = payloadDigest('edited');
const APPENDED = payloadDigest('original', 'appendA');

interface IScenario {
    readonly current?: string;
    readonly destination?: string;
    readonly dirty?: boolean;
    readonly drafts?: string;
    readonly history?: string;
    readonly savedAs?: string;
    /** What the next start cannot reach, until it comes back for a later one. */
    readonly away?: 'external/later' | 'external/report.pdf';
    /** The document has no bytes of its own, so it cannot be read while its file is away. */
    readonly readsDestination?: true;
    readonly block?: 'quarantine' | 'unresolved-reference';
    /** The old app loses this work even without the native one, so only the exchange between the two is checked. */
    readonly exchangeOnly?: true;
}

/** Unsaved work on the file as opened. The digest of the draft is each writer's own; `work.ts` says what must be in it. */
const UNSAVED = { current: ORIGINAL, destination: ORIGINAL, dirty: true } as const satisfies IScenario;
/** Unsaved work on bytes a page change, a finished recognition or the open of a protected file has already rewritten. */
const UNSAVED_ON_REWRITE = { ...UNSAVED, current: EDITED } as const satisfies IScenario;

/** Independent expected bytes, including the last acknowledged Save and any later work. */
export const SCENARIOS = {
    'graceful-quit': { destination: EDITED },
    'saved-then-crash': { current: EDITED, destination: EDITED },
    'unsaved-drafts-crash': { current: EDITED, destination: ORIGINAL, dirty: true, drafts: jsonDigest(DRAFT) },
    'forward-edits-crash': {
        current: payloadDigest('editedAgain'),
        destination: EDITED,
        history: EDITED,
        savedAs: 'later/report.pdf',
        dirty: true,
        drafts: jsonDigest(DRAFT),
    },
    'earlier-unsettled-crash': { current: EDITED, destination: EDITED, savedAs: 'later/report.pdf' },
    'partial-append-crash': { current: APPENDED, destination: ORIGINAL, dirty: true },
    'uncommitted-rewrite-crash': { current: EDITED, destination: ORIGINAL, dirty: true },
    'publish-intent-crash': { current: EDITED, destination: ORIGINAL, dirty: true },
    'publish-ack-lost-crash': { current: EDITED, destination: EDITED },
    'redo-prefix-crash': {
        current: APPENDED,
        destination: ORIGINAL,
        dirty: true,
        history: payloadDigest('original', 'appendA', 'appendB'),
    },
    'stale-record-crash': { current: EDITED, destination: ORIGINAL, dirty: true, drafts: jsonDigest(DRAFT) },
    'full-disk-crash': { current: EDITED, destination: ORIGINAL, dirty: true, drafts: jsonDigest(DRAFT) },
    'unreachable-folder-crash': {
        current: payloadDigest('editedAgain'),
        destination: EDITED,
        savedAs: 'later/report.pdf',
        dirty: true,
        drafts: jsonDigest(DRAFT),
        away: 'external/later',
    },
    'unreachable-file-crash': { ...UNSAVED, drafts: jsonDigest(DRAFT), away: 'external/report.pdf', readsDestination: true },
    'newer-unknown-settings-key': {},
    'newer-settings-schema': { block: 'quarantine' },
    'reference-outside-sandbox': { block: 'unresolved-reference' },
    'draft-ink-crash': UNSAVED,
    'draft-shapes-crash': UNSAVED,
    'draft-picture-crash': UNSAVED,
    'draft-comment-crash': UNSAVED,
    'draft-comments-crash': UNSAVED,
    'draft-highlight-crash': UNSAVED,
    'draft-highlight-comment-crash': { ...UNSAVED, exchangeOnly: true },
    'draft-text-box-crash': UNSAVED,
    'draft-text-box-reopened-crash': UNSAVED,
    'draft-metadata-crash': UNSAVED,
    'draft-metadata-removed-crash': UNSAVED_ON_REWRITE,
    'draft-bookmarks-removed-crash': UNSAVED_ON_REWRITE,
    'draft-saved-crash': UNSAVED,
    'draft-raced-save-crash': UNSAVED,
    'draft-saved-label-crash': UNSAVED,
    'draft-saved-label-style-crash': UNSAVED,
    'draft-page-change-crash': UNSAVED_ON_REWRITE,
    'draft-recognized-crash': UNSAVED_ON_REWRITE,
    'draft-decrypted-crash': UNSAVED_ON_REWRITE,
} as const satisfies Readonly<Record<TScenario, IScenario>>;

export function expectation(name: TScenario): IScenario {
    return SCENARIOS[name];
}

export const isWorkScenario = (name: TScenario): name is TWorkScenario => v.is(workScenarioSchema, name);
