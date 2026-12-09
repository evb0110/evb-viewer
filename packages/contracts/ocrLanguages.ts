import {isOneOf, isRecord} from '@contracts/runtimeGuards';

/** The writing system of a language's text, which decides what a recognized page may contain. */
export type TOcrLanguageScript = 'latin' | 'cyrillic' | 'greek' | 'georgian' | 'hebrew' | 'arabic' | 'syriac';

export type TOcrLanguageDirection = 'ltr' | 'rtl';

interface IOcrLanguageDefinition {
    code: string;
    script: TOcrLanguageScript;
    direction: TOcrLanguageDirection;
    /** The model's path in tessdata_best, without `.traineddata`. */
    source: string;
}

export interface IOcrLanguage {
    code: TOcrLanguageCode;
    script: TOcrLanguageScript;
    direction: TOcrLanguageDirection;
    modelState?: 'installed' | 'downloading' | 'missing';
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
const OCR_LANGUAGE_MODEL_STATES = ['installed', 'downloading', 'missing'] as const;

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
            ...(candidate.modelState === undefined ? {} : {modelState: candidate.modelState}),
        });
    }
    return languages;
}

/**
 * Every language the OCR picker offers, with the script its text is written
 * in, its reading direction and the tessdata_best path its recognizer
 * downloads from. Script and direction are separate: Hebrew, Arabic and Syriac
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
 * A tessdata_best model file: each language's recognizer and early-print data. OCR
 * no longer reads with `spa_old`; it stays pinned because the published
 * development tessdata archive carries it.
 */
export type TOcrModelCode = TOcrLanguageCode | (typeof EARLY_PRINT_MODEL_CODES)[number] | 'spa_old';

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

/** The tessdata_best commit upstream OCR models, on desktop and in the browser, are pinned to. */
export const TESSDATA_BEST_REF = 'e12c65a915945e4c28e237a9b52bc4a8f39a0cec';

/** The evb-ocr-models commit EVB-trained custom OCR models are pinned to. */
export const EVB_OCR_MODELS_REF = '40b8e484aa1e5112e65c7ca147d683100c186a05';

/** Models hosted in `evb0110/evb-ocr-models` rather than upstream `tessdata_best`. */
export const EVB_CUSTOM_OCR_MODEL_CODES: ReadonlySet<TOcrModelCode> = new Set<TOcrModelCode>(['syr']);

/** Where a pinned model downloads from; its bytes must match `OCR_LANGUAGE_MODEL_SHA256`. */
export function getOcrModelDownloadUrl(code: TOcrModelCode) {
    const sourcePath = getOcrModelSourcePath(code).split('/').map(encodeURIComponent).join('/');
    if (EVB_CUSTOM_OCR_MODEL_CODES.has(code)) {
        return `https://raw.githubusercontent.com/evb0110/evb-ocr-models/${EVB_OCR_MODELS_REF}/${sourcePath}.traineddata`;
    }
    return `https://raw.githubusercontent.com/tesseract-ocr/tessdata_best/${TESSDATA_BEST_REF}/${sourcePath}.traineddata`;
}

/** SHA-256 digests for the exact tessdata_best commit used by runtime downloads. */
export const OCR_LANGUAGE_MODEL_SHA256 = {
    ara: 'ab9d157d8e38ca00e7e39c7d5363a5239e053f5b0dbdb3167dde9d8124335896',
    bul: '87322f07ae023d0f61d3c12507f6f1ed22411c00f1b2e722d2e13b723584fad1',
    ces: 'd821773116d3c4e0360ea750066436c60ae45af02c39da3a840a543d761b3f41',
    dan: '28901bf4b58a657b511fddafce4ce245a1f21c5ee075734b479d01ab8d4cb6a5',
    deu: '8407331d6aa0229dc927685c01a7938fc5a641d1a9524f74838cdac599f0d06e',
    ell: '288b4ea00bab450cf39893d22f04a2835a8469b673b5b20dcb39b159d1bbc9b8',
    eng: '8280aed0782fe27257a68ea10fe7ef324ca0f8d85bd2fd145d1c2b560bcb66ba',
    fin: '96745dd0900fe997541516863d859616df6120430db546424feae72923828423',
    fra: '907743d98915c91a3906dfbf6e48b97598346698fe53aaa797e1a064ffcac913',
    grc: 'dfc9bda286cd9d8755b1832e5731a5425d1cf0803393a5fa6dee078466178cf1',
    heb: 'dbaa827aea6bc21215638447f17783a1004987c2d0bf5573d111fee397abdae5',
    hrv: 'a46566f0a1442502028bc0c35f043bc1780cc80e8567ec1b1df13d685c47215e',
    hun: '08786ad5fe25d502d1cfcdf606ba215f320409a1630109582fa1a38d93b3e32d',
    ind: '1f6596041ffb4cd5094e5f98764db43cfde04edb8f02b988f90ebc1353ac73b8',
    isl: 'b4bf195ce73fa9098ccdf7b8b25ffb7cfb1395346bb3fa1355c40d4bc9e6792a',
    ita: '8df9c89176fb93f56bf4b2d4ede04c01c1f31d4b7697fbd76cc336df700f3f38',
    ita_old: '6bba512704bc5417462435f7c98f6b2be86457d544bbb09c7f9ab5caef955b5d',
    kat: '557f48b753fdbbee2c77d83bae2542af249f915be6cf80883892a579ea2a81db',
    kmr: '6017f6284e6771419f85a72218a2e84c5c6c19a4ed0ef27286cd637981293b76',
    lat: 'cf7216998bf7f363f18e3def04cc6b28ae954d2a5a3bdad09f743c9d3538ef35',
    lat_dictionary: '60054dd32ac03ebd9b4f87d0665bd491a7ffe0d3ee99ceb91aefaf348b65e94f',
    lav: 'fc5b602bc21987e09468f9ec5baaef1d1a29e26eb334545531294a0af9407c69',
    lit: '7d47a118f60509408e1dae2dd967d7c553a770e57390fedf8e7af07a192fefe3',
    nld: '92e7a1ad4bf8082e268de57c7823316ec024935702c6ed2a1e473b3a071aa733',
    nor: '451d52ba1559aa1aecf163ccbfdeced2b9605fbd49480f5e8a53ace29b9eb0e7',
    pol: 'e80cc4cefbdface06e9223f43f089556b9dcf104020fbc0a200f6863c57d4405',
    por: '711de9dbb8052067bd42f16b9119967f30bada80d57e2ef24f65d09f531adb04',
    ron: '93588d7e59a28fad7920db07767345438ee5eeefa3c5f20541dfb9ad083a6d2e',
    rus: 'b617eb6830ffabaaa795dd87ea7fd251adfe9cf0efe05eb9a2e8128b7728d6b6',
    slk: '3553e335f64408412c8741fec19e443b5fda81d88abe59aa1401cba4e8825bed',
    spa: 'e2c1ffdad8b30f26c45d4017a9183d3a7f9aa69e59918be4f88b126fac99ab2c',
    spa_old: '82eda2ae145ce6560e34f8b7b037707bbd7dca109151a50e3356e2fa2ae635e8',
    sqi: '42fa3ff84e1684b8989423d53c9f7d4fb8adaa65a54a3d87f9d259228d01226c',
    srp: 'b090f9bb22366d9b4b0cb6baa2136c4f75e992ddba01ecb78240896e359e4072',
    swe: '360303308aa5d4a912ac3b3637691152b7532d9bd6e960639db1affb83db7ea9',
    syr: '7b8c7e805167d7a01969171e631db8af2b9629ac3fc742d4b28ebc8277a915fa',
    tur: 'e0c3338dc17503dc7d335a507c9ae01b2b46cfd07561171e1e1ac55d85e8e438',
    ukr: '1277f6e3b6f707063a92d40e7678e7f57154e8414e328e340be9ee9275eea9c8',
    vie: 'b6b49293d95d0b6dbd8780174627e82c75be957b6f4ed9862155540d6b00bb45',
} as const satisfies Record<TOcrModelCode, string>;

/** Byte sizes from the same pinned tessdata_best revision as the SHA-256 registry. */
export const OCR_LANGUAGE_MODEL_BYTES = {
    ara: 12603724,
    bul: 8844613,
    ces: 10918912,
    dan: 9758142,
    deu: 8628461,
    ell: 8945021,
    eng: 15400601,
    fin: 14369979,
    fra: 3972885,
    grc: 5168122,
    heb: 3704077,
    hrv: 11195424,
    hun: 12350405,
    ind: 8253606,
    isl: 9486436,
    ita: 8863635,
    ita_old: 9852171,
    kat: 4487336,
    kmr: 10196464,
    lat: 101402885,
    lat_dictionary: 9705145,
    lav: 5623473,
    lit: 10252680,
    nld: 8903736,
    nor: 14312333,
    pol: 11978867,
    por: 8159939,
    ron: 9595755,
    rus: 15301764,
    slk: 11542252,
    spa: 13570187,
    spa_old: 9476925,
    sqi: 4631498,
    srp: 9345851,
    swe: 14325549,
    syr: 11806414,
    tur: 7456265,
    ukr: 10859081,
    vie: 12435550,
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

/** Models seeded into an offline installation; every other supported model is downloaded on demand. */
export const BUNDLED_OCR_LANGUAGE_CODES = withOcrModelSublanguages(['eng', 'rus']);

export const BUNDLED_OCR_LANGUAGE_CODE_SET = new Set<string>(BUNDLED_OCR_LANGUAGE_CODES);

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
