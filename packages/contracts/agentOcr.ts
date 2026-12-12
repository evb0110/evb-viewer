import {
    isOcrSupersessionAcknowledged,
    OCR_PREPROCESSING_MODES,
    OCR_QUALITY_PROFILES,
    OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM,
    OCR_TEXT_SUPERSESSION_POLICIES,
} from '@contracts/electronApiOcr';
import { AVAILABLE_OCR_LANGUAGES, OCR_MAX_LANGUAGES_PER_PAGE, validateOcrLanguageSelection } from '@contracts/ocrLanguages';
import * as v from 'valibot';

const AGENT_OCR_PAGE_RANGES = ['all', 'current', 'custom'] as const;
export const AGENT_OCR_PAGE_SEGMENTATION_MODES = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13] as const;

export type TOcrPageSegmentationMode = (typeof AGENT_OCR_PAGE_SEGMENTATION_MODES)[number];

export function isSupportedPageSegmentationMode(value: unknown): value is TOcrPageSegmentationMode {
    return typeof value === 'number' && AGENT_OCR_PAGE_SEGMENTATION_MODES.some((mode) => mode === value);
}

/** Why a page segmentation mode is refused, after the field name. */
export const UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM = `must be one of the output-capable Tesseract modes: ${AGENT_OCR_PAGE_SEGMENTATION_MODES.join(', ')}`;

const REPLACE_ALL_ACKNOWLEDGED_NOT_BOOLEAN_PROBLEM = 'replaceAllAcknowledged must be a boolean';

function findLanguageSelectionProblem(value: unknown) {
    const selection = validateOcrLanguageSelection(value);
    return selection.ok ? null : selection.problem;
}

/**
 * A field the advertised schema describes by `jsonSchema` and checks with the
 * same rule, and reason, the renderer and both OCR platforms apply.
 */
function sharedRuleField(rule: (value: unknown) => string | null, jsonSchema: Record<string, unknown>, description: string) {
    return v.optional(
        v.pipe(
            v.unknown(),
            v.check(
                (value) => rule(value) === null,
                (issue) => rule(issue.input) ?? '',
            ),
            v.metadata(jsonSchema),
            v.description(description),
        ),
    );
}

const advertisedLanguagesField = sharedRuleField(
    findLanguageSelectionProblem,
    {
        type: 'array',
        items: {
            type: 'string',
            enum: AVAILABLE_OCR_LANGUAGES.map((language) => language.code),
        },
        minItems: 1,
        maxItems: OCR_MAX_LANGUAGES_PER_PAGE,
        uniqueItems: true,
    },
    `Exact OCR language codes such as eng, deu, or rus, at most ${OCR_MAX_LANGUAGES_PER_PAGE} per run; the first is Primary and guides layout order. Defaults to the OCR popup current setting.`,
);
const advertisedPageSegmentationModeField = sharedRuleField(
    (value) => (isSupportedPageSegmentationMode(value) ? null : `pageSegmentationMode ${UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM}`),
    {
        type: 'integer',
        enum: [...AGENT_OCR_PAGE_SEGMENTATION_MODES],
    },
    'Optional Tesseract page segmentation mode supported by EVB output OCR.',
);
const advertisedReplaceAllAcknowledgedField = sharedRuleField(
    (value) => (typeof value === 'boolean' ? null : REPLACE_ALL_ACKNOWLEDGED_NOT_BOOLEAN_PROBLEM),
    { type: 'boolean' },
    'Required and must be true when the run replaces all existing text, whether supersessionPolicy says replace-all or the OCR popup is already set to it.',
);

/**
 * What an assistant may send to `ocr.start`. One object, so a refusal names
 * its field; languages, page segmentation and the replace-all acknowledgement
 * are checked by the rules `parseAgentOcrRunOptions` and the platforms apply.
 */
export const AGENT_OCR_RUN_INPUT_SCHEMA = v.pipe(
    v.strictObject({
        pageRange: v.optional(
            v.pipe(v.picklist(AGENT_OCR_PAGE_RANGES), v.description('Pages to OCR. Defaults to the OCR popup current setting.')),
        ),
        customRange: v.optional(
            v.pipe(
                v.string(),
                v.description(
                    'Custom page range such as 1-3,7, within the document. Used when pageRange is custom; an out-of-range or malformed part is refused.',
                ),
            ),
        ),
        languages: advertisedLanguagesField,
        qualityProfile: v.optional(
            v.pipe(v.picklist(OCR_QUALITY_PROFILES), v.description('OCR quality profile. Defaults to the OCR popup current setting.')),
        ),
        preprocessingMode: v.optional(
            v.pipe(
                v.picklist(OCR_PREPROCESSING_MODES),
                v.description('Optional image preprocessing mode before OCR. Defaults to the OCR popup current setting.'),
            ),
        ),
        pageSegmentationMode: advertisedPageSegmentationModeField,
        supersessionPolicy: v.optional(
            v.pipe(
                v.picklist(OCR_TEXT_SUPERSESSION_POLICIES),
                v.description('Existing text policy. Defaults to the OCR popup current setting.'),
            ),
        ),
        replaceAllAcknowledged: advertisedReplaceAllAcknowledgedField,
        open: v.optional(v.pipe(v.boolean(), v.description('Whether to open the OCR popup. Defaults to true.'))),
    }),
    v.check(
        (options) => isOcrSupersessionAcknowledged(options.supersessionPolicy, options.replaceAllAcknowledged),
        OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM,
    ),
    v.metadata({
        if: {
            properties: { supersessionPolicy: { const: 'replace-all' } },
            required: ['supersessionPolicy'],
        },
        then: {
            properties: { replaceAllAcknowledged: { const: true } },
            required: ['replaceAllAcknowledged'],
        },
    }),
);

// Popup-only choices fall back to the popup's setting; what desktop and the
// browser would refuse (languages, page segmentation, replace-all and its
// acknowledgement) is refused here too.
const agentOcrRunOptionsSchema = v.fallback(
    v.object({
        pageRange: v.fallback(v.optional(v.picklist(AGENT_OCR_PAGE_RANGES)), undefined),
        customRange: v.fallback(v.optional(v.string()), undefined),
        languages: v.optional(v.unknown()),
        qualityProfile: v.fallback(v.optional(v.picklist(OCR_QUALITY_PROFILES)), undefined),
        preprocessingMode: v.fallback(v.optional(v.picklist(OCR_PREPROCESSING_MODES)), undefined),
        pageSegmentationMode: v.optional(v.unknown()),
        supersessionPolicy: v.fallback(v.optional(v.picklist(OCR_TEXT_SUPERSESSION_POLICIES)), undefined),
        replaceAllAcknowledged: v.optional(v.unknown()),
        open: v.fallback(v.optional(v.boolean()), undefined),
    }),
    {},
);

export const AGENT_OCR_RUN_OPTIONS_SCHEMA = v.pipe(
    agentOcrRunOptionsSchema,
    v.rawTransform(({ dataset, addIssue, NEVER }) => {
        const options: v.InferOutput<typeof agentOcrRunOptionsSchema> = dataset.value;
        const languageSelection = options.languages === undefined ? undefined : validateOcrLanguageSelection(options.languages);
        if (languageSelection?.ok === false) {
            addIssue({ message: languageSelection.problem });
            return NEVER;
        }
        const { pageSegmentationMode } = options;
        if (pageSegmentationMode !== undefined && !isSupportedPageSegmentationMode(pageSegmentationMode)) {
            addIssue({ message: `pageSegmentationMode ${UNSUPPORTED_PAGE_SEGMENTATION_MODE_PROBLEM}` });
            return NEVER;
        }
        const { replaceAllAcknowledged } = options;
        if (replaceAllAcknowledged !== undefined && typeof replaceAllAcknowledged !== 'boolean') {
            addIssue({ message: REPLACE_ALL_ACKNOWLEDGED_NOT_BOOLEAN_PROBLEM });
            return NEVER;
        }
        if (!isOcrSupersessionAcknowledged(options.supersessionPolicy, replaceAllAcknowledged)) {
            addIssue({ message: OCR_REPLACE_ALL_UNACKNOWLEDGED_PROBLEM });
            return NEVER;
        }
        const customRange = options.customRange?.trim();
        return {
            ...(options.pageRange === undefined ? {} : { pageRange: options.pageRange }),
            ...(customRange ? { customRange } : {}),
            ...(languageSelection === undefined ? {} : { languages: languageSelection.languages }),
            ...(options.qualityProfile === undefined ? {} : { qualityProfile: options.qualityProfile }),
            ...(options.preprocessingMode === undefined ? {} : { preprocessingMode: options.preprocessingMode }),
            ...(pageSegmentationMode === undefined ? {} : { pageSegmentationMode }),
            ...(options.supersessionPolicy === undefined ? {} : { supersessionPolicy: options.supersessionPolicy }),
            ...(replaceAllAcknowledged === undefined ? {} : { replaceAllAcknowledged }),
            ...(options.open === undefined ? {} : { open: options.open }),
        };
    }),
);
export type IAgentOcrRunOptions = v.InferOutput<typeof AGENT_OCR_RUN_OPTIONS_SCHEMA>;

/**
 * An assistant's OCR options, validated with the rules desktop and the browser
 * apply to the request it becomes. Throws with the first refusal, before any
 * popup setting changes.
 */
export function parseAgentOcrRunOptions(value: unknown): IAgentOcrRunOptions {
    const result = v.safeParse(AGENT_OCR_RUN_OPTIONS_SCHEMA, value);
    if (!result.success) {
        throw new Error(result.issues[0].message);
    }
    return result.output;
}
