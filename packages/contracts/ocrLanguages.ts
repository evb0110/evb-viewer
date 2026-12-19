import { isOneOf, isRecord } from '@contracts/runtimeGuards';

/** The writing system of a language's text, which decides what a recognized page may contain. */
export type TOcrLanguageScript = 'latin' | 'cyrillic' | 'greek' | 'georgian' | 'hebrew' | 'arabic' | 'syriac';

export type TOcrLanguageDirection = 'ltr' | 'rtl';

interface IOcrLanguageDefinition {
    code: string;
    script: TOcrLanguageScript;
    direction: TOcrLanguageDirection;
    /** The model's path in evb-ocr-models (tessdata_best layout), without `.traineddata`. */
    source: string;
}

export type TOcrModelState = 'installed' | 'downloading' | 'missing';

export interface IOcrLanguage {
    code: TOcrLanguageCode;
    script: TOcrLanguageScript;
    direction: TOcrLanguageDirection;
    modelState?: TOcrModelState;
    /**
     * The early-print models a run in Latin-script languages only reads beside
     * this one (`getEarlyPrintModelCodes`), so the picker can say such a run downloads them.
     */
    earlyPrintModelState?: TOcrModelState;
}

const OCR_LANGUAGE_SCRIPTS = [
    'latin',
    'cyrillic',
    'greek',
    'georgian',
    'hebrew',
    'arabic',
    'syriac',
] as const satisfies readonly TOcrLanguageScript[];
const OCR_LANGUAGE_DIRECTIONS = ['ltr', 'rtl'] as const satisfies readonly TOcrLanguageDirection[];
const OCR_LANGUAGE_MAX_COUNT = 128;
const OCR_LANGUAGE_CODE_MAX_LENGTH = 32;
const OCR_LANGUAGE_MODEL_STATES = ['installed', 'downloading', 'missing'] as const satisfies readonly TOcrModelState[];

export function decodeOcrLanguages(value: unknown): IOcrLanguage[] | null {
    if (!Array.isArray(value) || value.length === 0 || value.length > OCR_LANGUAGE_MAX_COUNT) {
        return null;
    }
    const languages: IOcrLanguage[] = [];
    const codes = new Set<string>();
    for (const candidate of value) {
        if (
            !isRecord(candidate) ||
            typeof candidate.code !== 'string' ||
            candidate.code.length > OCR_LANGUAGE_CODE_MAX_LENGTH ||
            !/^[a-z][a-z0-9_]*$/u.test(candidate.code) ||
            !isAvailableOcrLanguageCode(candidate.code) ||
            typeof candidate.script !== 'string' ||
            !isOneOf(OCR_LANGUAGE_SCRIPTS, candidate.script) ||
            typeof candidate.direction !== 'string' ||
            !isOneOf(OCR_LANGUAGE_DIRECTIONS, candidate.direction) ||
            (candidate.modelState !== undefined && !isOneOf(OCR_LANGUAGE_MODEL_STATES, candidate.modelState)) ||
            (candidate.earlyPrintModelState !== undefined && !isOneOf(OCR_LANGUAGE_MODEL_STATES, candidate.earlyPrintModelState)) ||
            codes.has(candidate.code)
        ) {
            return null;
        }
        const entry = findOcrLanguage(candidate.code);
        if (!entry || candidate.script !== entry.script || candidate.direction !== entry.direction) {
            return null;
        }
        codes.add(candidate.code);
        languages.push({
            code: candidate.code,
            script: candidate.script,
            direction: candidate.direction,
            ...(candidate.modelState === undefined ? {} : { modelState: candidate.modelState }),
            ...(candidate.earlyPrintModelState === undefined ? {} : { earlyPrintModelState: candidate.earlyPrintModelState }),
        });
    }
    return languages;
}

/**
 * Every language the OCR picker offers, with the script its text is written
 * in, its reading direction and the evb-ocr-models path (tessdata_best layout)
 * its recognizer downloads from. Script and direction are separate: Hebrew, Arabic and Syriac
 * are three scripts that share a direction.
 */
export const AVAILABLE_OCR_LANGUAGES = [
    {
        code: 'eng',
        script: 'latin',
        direction: 'ltr',
        source: 'eng',
    },
    {
        code: 'fra',
        script: 'latin',
        direction: 'ltr',
        source: 'fra',
    },
    {
        code: 'spa',
        script: 'latin',
        direction: 'ltr',
        source: 'spa',
    },
    {
        code: 'por',
        script: 'latin',
        direction: 'ltr',
        source: 'por',
    },
    {
        code: 'ita',
        script: 'latin',
        direction: 'ltr',
        source: 'ita',
    },
    {
        code: 'nld',
        script: 'latin',
        direction: 'ltr',
        source: 'nld',
    },
    {
        code: 'deu',
        script: 'latin',
        direction: 'ltr',
        source: 'deu',
    },
    {
        code: 'pol',
        script: 'latin',
        direction: 'ltr',
        source: 'pol',
    },
    {
        code: 'ces',
        script: 'latin',
        direction: 'ltr',
        source: 'ces',
    },
    {
        code: 'slk',
        script: 'latin',
        direction: 'ltr',
        source: 'slk',
    },
    {
        code: 'hun',
        script: 'latin',
        direction: 'ltr',
        source: 'hun',
    },
    {
        code: 'ron',
        script: 'latin',
        direction: 'ltr',
        source: 'ron',
    },
    {
        code: 'swe',
        script: 'latin',
        direction: 'ltr',
        source: 'swe',
    },
    {
        code: 'dan',
        script: 'latin',
        direction: 'ltr',
        source: 'dan',
    },
    {
        code: 'nor',
        script: 'latin',
        direction: 'ltr',
        source: 'nor',
    },
    {
        code: 'fin',
        script: 'latin',
        direction: 'ltr',
        source: 'fin',
    },
    {
        code: 'hrv',
        script: 'latin',
        direction: 'ltr',
        source: 'hrv',
    },
    {
        code: 'ind',
        script: 'latin',
        direction: 'ltr',
        source: 'ind',
    },
    {
        code: 'vie',
        script: 'latin',
        direction: 'ltr',
        source: 'vie',
    },
    {
        code: 'lat',
        script: 'latin',
        direction: 'ltr',
        source: 'script/Latin',
    },
    {
        code: 'tur',
        script: 'latin',
        direction: 'ltr',
        source: 'tur',
    },
    {
        code: 'ell',
        script: 'greek',
        direction: 'ltr',
        source: 'ell',
    },
    {
        code: 'grc',
        script: 'greek',
        direction: 'ltr',
        source: 'grc',
    },
    {
        code: 'kmr',
        script: 'latin',
        direction: 'ltr',
        source: 'kmr',
    },
    {
        code: 'lit',
        script: 'latin',
        direction: 'ltr',
        source: 'lit',
    },
    {
        code: 'lav',
        script: 'latin',
        direction: 'ltr',
        source: 'lav',
    },
    {
        code: 'isl',
        script: 'latin',
        direction: 'ltr',
        source: 'isl',
    },
    {
        code: 'sqi',
        script: 'latin',
        direction: 'ltr',
        source: 'sqi',
    },
    {
        code: 'rus',
        script: 'cyrillic',
        direction: 'ltr',
        source: 'rus',
    },
    {
        code: 'ukr',
        script: 'cyrillic',
        direction: 'ltr',
        source: 'ukr',
    },
    {
        code: 'bul',
        script: 'cyrillic',
        direction: 'ltr',
        source: 'bul',
    },
    {
        code: 'srp',
        script: 'cyrillic',
        direction: 'ltr',
        source: 'srp',
    },
    {
        code: 'kat',
        script: 'georgian',
        direction: 'ltr',
        source: 'kat',
    },
    {
        code: 'ara',
        script: 'arabic',
        direction: 'rtl',
        source: 'ara',
    },
    {
        code: 'heb',
        script: 'hebrew',
        direction: 'rtl',
        source: 'heb',
    },
    {
        code: 'syr',
        script: 'syriac',
        direction: 'rtl',
        source: 'syr',
    },
] as const satisfies ReadonlyArray<IOcrLanguageDefinition>;

export type TOcrLanguageCode = (typeof AVAILABLE_OCR_LANGUAGES)[number]['code'];

/**
 * The models that read a Latin-script page printed before about 1800 beside
 * its language's own: `ita_old` reads the long s (ſ) and grave accents, `fra`
 * reads æ and œ. `lat_dictionary` keeps the Latin word list beside the
 * script recognizer. A run consults them only on a page its own model read
 * with the long-s signature.
 */
export const EARLY_PRINT_MODEL_CODES = ['ita_old', 'fra', 'lat_dictionary'] as const;

/**
 * The early-print models an OCR run fetches beside a language when every
 * selected language is Latin-script: `ita_old` and `fra`, and the Latin word
 * list for Latin. Other scripts read none.
 */
export function getEarlyPrintModelCodes(code: string): TOcrModelCode[] {
    if (!isLatinScriptOcrLanguage(code)) {
        return [];
    }
    return code === 'lat' ? ['ita_old', 'fra', 'lat_dictionary'] : ['ita_old', 'fra'];
}

/** A set of model files is installed once every one is; otherwise it reports the first state that is not. */
export function combineOcrModelStates(states: readonly TOcrModelState[]): TOcrModelState {
    return states.find((state) => state !== 'installed') ?? 'installed';
}

/** A model file in evb-ocr-models: each language's recognizer and early-print data. */
export type TOcrModelCode = TOcrLanguageCode | (typeof EARLY_PRINT_MODEL_CODES)[number];

// isAvailableOcrLanguageCode narrows to TOcrLanguageCode, so a caller able to
// add to this set could mint that type for any string.
export const AVAILABLE_OCR_LANGUAGE_CODES: ReadonlySet<string> = new Set<string>(AVAILABLE_OCR_LANGUAGES.map((language) => language.code));

export function isAvailableOcrLanguageCode(value: unknown): value is TOcrLanguageCode {
    return typeof value === 'string' && AVAILABLE_OCR_LANGUAGE_CODES.has(value);
}

/**
 * How many languages one OCR request reads each page with. Desktop IPC, the
 * browser engine and the assistant all check selections against this one
 * bound through `validateOcrLanguageSelection`.
 */
export const OCR_MAX_LANGUAGES_PER_PAGE = 4;

export type TOcrLanguageSelection =
    | {
          ok: true;
          languages: TOcrLanguageCode[];
      }
    | {
          ok: false;
          problem: string;
      };

/**
 * The one check every OCR entry point applies to a requested language list,
 * the assistant's advertised schema included: a non-empty array of exact
 * registry codes, each at most once, with at most `OCR_MAX_LANGUAGES_PER_PAGE`
 * languages. Nothing is trimmed or merged, so every entry point accepts and
 * refuses the same lists for the same reasons.
 */
export function validateOcrLanguageSelection(value: unknown): TOcrLanguageSelection {
    if (!Array.isArray(value) || value.length === 0) {
        return {
            ok: false,
            problem: 'Choose an OCR language to recognize',
        };
    }
    if (value.length > OCR_LANGUAGE_MAX_COUNT) {
        return {
            ok: false,
            problem: `OCR languages exceed maximum size (${OCR_LANGUAGE_MAX_COUNT})`,
        };
    }
    const languages: TOcrLanguageCode[] = [];
    for (const candidate of value) {
        if (!isAvailableOcrLanguageCode(candidate)) {
            return {
                ok: false,
                problem: `Unsupported OCR language: ${typeof candidate === 'string' ? candidate.slice(0, OCR_LANGUAGE_CODE_MAX_LENGTH) : typeof candidate}`,
            };
        }
        languages.push(candidate);
    }
    if (languages.length > OCR_MAX_LANGUAGES_PER_PAGE) {
        return {
            ok: false,
            problem: `OCR recognition accepts at most ${OCR_MAX_LANGUAGES_PER_PAGE} languages per request`,
        };
    }
    const duplicate = languages.find((code, index) => languages.indexOf(code) !== index);
    if (duplicate !== undefined) {
        return {
            ok: false,
            problem: `Duplicate OCR language: ${duplicate}`,
        };
    }
    return {
        ok: true,
        languages,
    };
}

const OCR_LANGUAGE_BY_CODE: ReadonlyMap<string, (typeof AVAILABLE_OCR_LANGUAGES)[number]> = new Map(
    AVAILABLE_OCR_LANGUAGES.map((language) => [language.code, language]),
);

export function findOcrLanguage(code: string) {
    return OCR_LANGUAGE_BY_CODE.get(code);
}

/** Keep language selections and local filenames stable when their upstream model differs. */
export function getOcrModelSourcePath(code: string) {
    const language = findOcrLanguage(code);
    if (language) {
        return language.source;
    }
    return code === 'lat_dictionary' ? 'lat' : code;
}

/**
 * The evb-ocr-models commit all OCR models (float32 re-encodings of the pinned
 * tessdata_best models plus EVB's Syriac model), on desktop and in the browser,
 * are pinned to.
 */
export const EVB_OCR_MODELS_REF = '2fa989c591b7ea28b54d956878ab3a995a319912';

/** Where a pinned model downloads from; its bytes must match `OCR_LANGUAGE_MODEL_SHA256`. */
export function getOcrModelDownloadUrl(code: TOcrModelCode) {
    const sourcePath = getOcrModelSourcePath(code).split('/').map(encodeURIComponent).join('/');
    return `https://raw.githubusercontent.com/evb0110/evb-ocr-models/${EVB_OCR_MODELS_REF}/${sourcePath}.traineddata`;
}

/** SHA-256 digests for the exact evb-ocr-models commit used by runtime downloads. */
export const OCR_LANGUAGE_MODEL_SHA256 = {
    ara: '165d91abdc9af5525fe481fc73de964a6504efb4ecf509e34559bcafe5fa1bf2',
    bul: 'ca53746be89979bed7dbfbb0d04fb387e9fbd55114211f3b7adcfc3a9efdd3db',
    ces: '91cdb758203d6a78a368f90cd2e3d095675e6bbe9f3dd0b07e830db82c05beac',
    dan: '0bd6e68729d3907b20b743d56fa1a390a9c90b2e3211f3d640c9f03ce8055868',
    deu: 'c0b5a7619f4ae1d60c47cf7a4c1d1bb1e4daeedeab12739a877145c265027ed2',
    ell: '56b49437dc77d21a1d0c52ecb3f6d7021bea1a267fe2a1d5c06039a40db38c25',
    eng: '57379f36691b9e26be57bdf14b2e5543636f96d78ce7c361d4075135e6425e01',
    fin: '282701b41fd6cf9f554c68cbc638b2068bdf2b5b23b87e0e714e60576bb40ce7',
    fra: 'ebd7447cfc68419c419a1040465c79797341eb16afb9b2da600d88aa53311ff4',
    grc: 'ca79f8778803aab7c295c956055673ae4ffcbba7996331cb533c4c3e3f64a05e',
    heb: '9943e9ad46631390e8a670e6e85103004dcf7d73b812705f4b31ccb726846d41',
    hrv: '171831fe60eeaff845040e026bb7bc37d51701f29d89b00ae28831264582d55b',
    hun: '9707ffa08435faf394963f45888d01e2bc55135f3eaaa4fe8ab2600495f10e4c',
    ind: 'eca02faa1d803ad91822f33c774863aa6d8b814b09f71c2ee8b39866cf440df7',
    isl: 'd8d1b55b8878321f52d2a63eb529d8a50599d8550bd9e25cf08851dc3e6277b6',
    ita: '5b53667190ca548f28ab83b8f5964926aef113fcb8f8226bee50eaa04972cc2b',
    ita_old: '5e538884a2bef4b69c67d23787ec479b0c387c661811ef3247f149c40ba51d2b',
    kat: '229362ee4a714004d9c45f20b4258c00146dcf46a754806c75acc406d3e737d7',
    kmr: '430a85f625684fc25347333a15b55c27898f3dc5ad04e63093c51428d377de55',
    lat: '1205c637c8fa17911ed1fe77b7318844f39903c62a2a6eca693672e4e00d6e99',
    lat_dictionary: '45628fdcfc5ca19390d7103b36dc280cd24c13f9cca910e8e0872911ee2673a1',
    lav: 'b24606f3ac256b61377d77a1484a0190b706f1affda8b149788c2d11e23b1993',
    lit: '153110a43d029008daa7cbd429ff20e1c3caae6c30a62db02b75d348dba01ad7',
    nld: '3f90d9b36ff57126f5df4019d5db809f6b17b0e7e3d2ec4852ceb3c882b042eb',
    nor: '94dab451822b42a9201752bb0d032574acb506661686011c28e7ccfdeb4ec1d1',
    pol: 'f0930c56f509e9f6a56abbcb293691cbf7b81abf52c56d447c281ad656e9c0fd',
    por: '779e27821024d347bebf69e0ba4fb5297e22be8355f1e284b4a12d3723d1833c',
    ron: 'b4303ec26d196ad2ff2d501dcdc8df1056d3a7a16066bf3594487ccc89b14dd3',
    rus: 'c7f331e29ecefa372f1d6f317123808ee24512ffb1c422c043f3c68be29b9ac7',
    slk: 'd17b169c55af3ceefad1222d05b1f88e7f51b734c0bad5c978f52c5dc661a74f',
    spa: 'a495cd40dbcc7552a89f76744edc1dae3e8ab92635be561dbc787ee9bb06fe2a',
    sqi: '9d09a17ff8d01de6d650c984a29f5456c124283b01c0373a6e6415de483b95a7',
    srp: '7c299fe4a6e337e2f1ee9eca17f736e7a451652370c71633461727e4fcc3ad89',
    swe: 'c97ff410d2a199e48ef69246feab34abb37bac0820b332595d77af21a27b43ef',
    syr: '1c7792054c35bf0885e9b069128446db5524fe67731faf9e845b1be1a9223794',
    tur: '5ffd92aa068e268580486976473e42cf973b389213d3a41e1891da40cc4365e1',
    ukr: 'b33ad3a16eb7826fa986a6ee4c293aa8cae2b5a2b085a6c7b08c912e7742aaa0',
    vie: '3c11703bd19593f323022570fc832a3ec009614cde36fdf952840b5c07a75853',
} as const satisfies Record<TOcrModelCode, string>;

/** Byte sizes from the same pinned evb-ocr-models revision as the SHA-256 registry. */
export const OCR_LANGUAGE_MODEL_BYTES = {
    ara: 6812976,
    bul: 5118729,
    ces: 7148368,
    dan: 6019938,
    deu: 4868697,
    ell: 5032797,
    eng: 9556501,
    fin: 10641015,
    fra: 2407197,
    grc: 3489250,
    heb: 2193201,
    hrv: 7449520,
    hun: 8616821,
    ind: 4540042,
    isl: 5732832,
    ita: 5573871,
    ita_old: 6087787,
    kat: 3358372,
    kmr: 6396660,
    lat: 95166853,
    lat_dictionary: 5968481,
    lav: 4020257,
    lit: 6503696,
    nld: 7272728,
    nor: 8482597,
    pol: 8222183,
    por: 4870175,
    ron: 5843691,
    rus: 9430988,
    slk: 7776328,
    spa: 7732243,
    sqi: 3112902,
    srp: 5606107,
    swe: 8506073,
    syr: 5911014,
    tur: 5861541,
    ukr: 7136277,
    vie: 6267234,
} as const satisfies Record<TOcrModelCode, number>;

export const OCR_MODEL_CODES = Object.keys(OCR_LANGUAGE_MODEL_SHA256) as TOcrModelCode[];

/**
 * The sub-languages each pinned model's own config names in
 * `tessedit_load_sublangs`, in Tesseract's `-l` syntax. Tesseract loads a
 * sub-language from the model's directory and silently reads without it when
 * the file is absent, so a plain code is fetched, verified and mounted with
 * the model. `~code` keeps that recognizer out of the run instead: Serbian is
 * offered as Cyrillic. The resource generator checks this against the models.
 */
export const OCR_MODEL_SUBLANGUAGES: Partial<Record<TOcrModelCode, ReadonlyArray<TOcrModelCode | `~${string}`>>> = {
    ell: ['grc'],
    srp: ['~srp_latn'],
};

/** The model files a run of these models reads: each model and the sub-languages its config loads. */
export function withOcrModelSublanguages(codes: readonly TOcrModelCode[]): TOcrModelCode[] {
    return [
        ...new Set(
            codes.flatMap((code) => [
                code,
                ...(OCR_MODEL_SUBLANGUAGES[code] ?? []).filter((entry): entry is TOcrModelCode => !entry.startsWith('~')),
            ]),
        ),
    ];
}

/** The script a language's text is written in, or `undefined` for a code the registry does not offer. */
export function getOcrLanguageScript(code: string): TOcrLanguageScript | undefined {
    return findOcrLanguage(code)?.script;
}

export function isRtlOcrLanguage(code: string) {
    return findOcrLanguage(code)?.direction === 'rtl';
}

export function isGreekOcrLanguage(code: string) {
    return getOcrLanguageScript(code) === 'greek';
}

export function isLatinScriptOcrLanguage(code: string) {
    return getOcrLanguageScript(code) === 'latin';
}
