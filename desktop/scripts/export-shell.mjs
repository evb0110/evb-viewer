// D16. Use the same source modules as the other clients. Cargo invokes this
// script in a sparse checkout, before npm dependencies are available.
import { registerHooks } from 'node:module';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { gzipSync } from 'node:zlib';
import { shellInputs } from '../../desktop-shell-inputs.ts';

for (const input of shellInputs) {
    console.log(`cargo:rerun-if-changed=../${input.replace(/\/\*\*$/u, '')}`);
}

const output = process.argv[2];
const packages = new URL('../../packages/', import.meta.url);
registerHooks({
    resolve(specifier, context, nextResolve) {
        const match = /^@(i18n-core|i18n-app|contracts)(?:\/([a-zA-Z0-9/]+))?$/.exec(specifier);
        if (match) {
            return nextResolve(new URL(`${match[1]}/${match[2] ?? 'index'}.ts`, packages).href, context);
        }
        return nextResolve(specifier, context);
    },
});

const { DEFAULT_LOCALE, LOCALE_DEFINITIONS, PRIVACY_MESSAGES, getNestedTranslationLeaf, isPluralMessage } =
    await import('../../packages/i18n-core/index.ts');
const { LOCALE_MESSAGES } = await import('../../packages/i18n-app/locales.ts');
const { READER_COMMANDS, READER_COMMAND_DESCRIPTORS } = await import('../../packages/contracts/readerCommands.ts');

function flatten(messages, prefix = '') {
    return Object.entries(messages).flatMap(([key, value]) => {
        const name = prefix + key;
        if (typeof value === 'string' || isPluralMessage(value)) {
            return [[name, value]];
        }
        return flatten(value, name + '.');
    });
}

const base = flatten(LOCALE_MESSAGES[DEFAULT_LOCALE]);
// Capture Stable's date format with a single-digit day and hour to distinguish
// zero-padded fields. Take the month in context (including grammatical case).
function localDateFormat(code, index) {
    const formatter = new Intl.DateTimeFormat(code, {
        dateStyle: 'medium',
        timeStyle: 'short',
        timeZone: 'UTC',
    });
    const parts = (month, hour) => formatter.formatToParts(Date.UTC(2026, month, 3, hour, 5));
    const part = (fields, key) => fields.find(({ type }) => type === key).value;
    const months = Array.from({ length: 12 }, (_, month) => part(parts(month, 4), 'month'));
    const sample = parts(0, 4);
    const twelveHour = sample.some(({ type }) => type === 'dayPeriod');
    const pattern = sample
        .map(({ type, value }) => {
            switch (type) {
                case 'literal':
                    // Older Node releases return a narrow space in parts where format() uses a space.
                    return value.replaceAll('\u202f', ' ');
                case 'month':
                    return '{month}';
                case 'year':
                    return '{year}';
                case 'day':
                    return value.startsWith('0') ? '{day:02}' : '{day}';
                case 'hour':
                    return value.startsWith('0') ? '{hour:02}' : '{hour}';
                case 'minute':
                    return '{minute:02}';
                case 'dayPeriod':
                    return '{period}';
                default:
                    throw new Error(`Unexpected date field ${code}.${type}`);
            }
        })
        .join('');
    const clock = twelveHour
        ? `
        let period = if hour < 12 { ${JSON.stringify(part(sample, 'dayPeriod'))} } else { ${JSON.stringify(part(parts(0, 16), 'dayPeriod'))} };
        let hour = (hour + 11) % 12 + 1;`
        : '';
    return `${index} => {
        let month = ${JSON.stringify(months)}[month_index];${clock}
        format!(${JSON.stringify(pattern)})
    },`;
}

writeFileSync(
    join(output, 'local_time.rs'),
    `match language {
        ${LOCALE_DEFINITIONS.map(({ code }, index) => localDateFormat(code, index)).join('\n')}
        _ => unreachable!("unknown catalog language"),
    }`,
);

function localNumberFormat(code) {
    const decimal =
        new Intl.NumberFormat(code, { minimumFractionDigits: 1, maximumFractionDigits: 1 })
            .formatToParts(1.5)
            .find(({ type }) => type === 'decimal')?.value ?? '.';
    const group = new Intl.NumberFormat(code).formatToParts(10000).find(({ type }) => type === 'group')?.value ?? '';
    const groupsFourDigits = new Intl.NumberFormat(code).formatToParts(1000).some(({ type }) => type === 'group');
    const minGroupDigits = group ? (groupsFourDigits ? 4 : 5) : 0;
    const percentParts = new Intl.NumberFormat(code, { style: 'percent' }).formatToParts(0.5);
    const integerIndex = percentParts.findIndex(({ type }) => type === 'integer');
    const percentSuffix =
        integerIndex >= 0
            ? percentParts
                  .slice(integerIndex + 1)
                  .map(({ value }) => value)
                  .join('')
            : '%';
    return `NumberFormat { decimal: ${JSON.stringify(decimal)}, group: ${JSON.stringify(group)}, min_group_digits: ${minGroupDigits}, percent_suffix: ${JSON.stringify(percentSuffix)} }`;
}

const settingsAboutDescription = {
    de: 'Zeigt die App-Version und rechtliche Hinweise.',
    en: 'View the app version and legal notices.',
    es: 'Consulta la versión de la aplicación y los avisos legales.',
    fr: 'Consultez la version de l’application et les mentions légales.',
    it: 'Visualizza la versione dell’app e le note legali.',
    nl: 'Bekijk de appversie en juridische kennisgevingen.',
    pt: 'Consulte a versão da aplicação e as informações legais.',
    'pt-BR': 'Veja a versão do aplicativo e as informações legais.',
    ru: 'Версия приложения и правовая информация.',
};

const chunks = [];
const names = [];
const numberFormats = [];
for (const { code, name } of LOCALE_DEFINITIONS) {
    const messages = LOCALE_MESSAGES[code];
    const values = Object.fromEntries(flatten(messages));
    for (const [key, leaf] of base) {
        if (typeof values[key] !== typeof leaf) {
            throw new Error(`Missing or incompatible desktop translation ${code}.${key}`);
        }
    }
    if (Object.keys(values).length !== base.length) {
        throw new Error(`Unexpected desktop translation in ${code}`);
    }
    const aboutDescription = settingsAboutDescription[code];
    if (typeof aboutDescription !== 'string') {
        throw new Error(`Missing Next About description for ${code}`);
    }
    values['settings.aboutDescription'] = aboutDescription;
    // The website renders these same sections from i18n-core.
    const privacy = PRIVACY_MESSAGES[code];
    values['about.privacyDocument'] = [
        privacy.hero.subtitle,
        privacy.hero.effectiveDate,
        ...Object.values(privacy).flatMap((section) => ('heading' in section ? [`## ${section.heading}`, section.body] : [])),
    ].join('\n\n');
    // One zlib stream per locale. Loading the active language does not expand the others.
    writeFileSync(join(output, `${code}.json.gz`), gzipSync(JSON.stringify(values), { level: 9 }));
    names.push(`(${JSON.stringify(code)}, ${JSON.stringify(name)})`);
    chunks.push(`include_bytes!("${code}.json.gz")`);
    numberFormats.push(localNumberFormat(code));
}

const variants = [];
const info = [];
for (const id of READER_COMMANDS) {
    const { labelKey, icon } = READER_COMMAND_DESCRIPTORS[id];
    if (!/^[a-z]+(?:-[a-z]+)*$/.test(id) || typeof getNestedTranslationLeaf(LOCALE_MESSAGES[DEFAULT_LOCALE], labelKey) !== 'string') {
        throw new Error(`Invalid reader command ${id}`);
    }
    const variant = id
        .split('-')
        .map((word) => word[0].toUpperCase() + word.slice(1))
        .join('');
    variants.push(variant);
    info.push(`Self::${variant} => (${[id, labelKey, icon].map((item) => JSON.stringify(item)).join(', ')}),`);
}
writeFileSync(
    join(output, 'catalog.rs'),
    `
pub const LANGUAGES: &[(&str, &str)] = &[${names.join(', ')}];
const CATALOGS: &[&[u8]] = &[${chunks.join(', ')}];
const NUMBER_FORMATS: &[NumberFormat] = &[${numberFormats.join(', ')}];
const DEFAULT: &str = ${JSON.stringify(DEFAULT_LOCALE)};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command { ${variants.join(', ')} }
impl Command {
    #[cfg(test)]
    pub const ALL: &[Self] = &[${variants.map((name) => 'Self::' + name).join(', ')}];
    pub fn descriptor(self) -> (&'static str, &'static str, &'static str) {
        match self { ${info.join('\n')} }
    }
}
`,
);

// The OCR registry (M20): languages, pinned models and their digests, from the
// one table every client reads. Names sort per locale as the picker sorts them.
const ocr = await import('../../packages/contracts/ocrLanguages.ts');
// The picker's name keys (`OCR_LANGUAGE_NAME_KEYS`): each code's own, the early-print
// models their language's. The English catalog holds the canonical English names.
const OCR_NAME_OF_MODEL = { ita_old: 'ita', lat_dictionary: 'lat' };
const OCR_LANGUAGE_NAME_KEYS = Object.fromEntries(
    ocr.OCR_MODEL_CODES.map((code) => {
        const key = `ocr.languagePicker.names.${OCR_NAME_OF_MODEL[code] ?? code}`;
        if (typeof getNestedTranslationLeaf(LOCALE_MESSAGES.en, key) !== 'string') {
            throw new Error(`Missing OCR language name ${key}`);
        }
        return [code, key];
    }),
);
const OCR_LANGUAGE_ENGLISH_FALLBACK_NAMES = Object.fromEntries(
    ocr.OCR_MODEL_CODES.map((code) => [code, getNestedTranslationLeaf(LOCALE_MESSAGES.en, OCR_LANGUAGE_NAME_KEYS[code])]),
);
const shortCode = (code) => {
    try {
        const short = Intl.getCanonicalLocales(code)[0]?.split('-')[0];
        return short && short !== code ? short : null;
    } catch {
        return null;
    }
};
const languageRows = ocr.AVAILABLE_OCR_LANGUAGES.map(({ code, script, direction }) => {
    const short = shortCode(code);
    return `Language { code: ${JSON.stringify(code)}, script: ${JSON.stringify(script)}, rtl: ${direction === 'rtl'}, name_key: ${JSON.stringify(OCR_LANGUAGE_NAME_KEYS[code])}, english: ${JSON.stringify(OCR_LANGUAGE_ENGLISH_FALLBACK_NAMES[code])}, short: ${short ? `Some(${JSON.stringify(short)})` : 'None'} },`;
});
const modelRows = ocr.OCR_MODEL_CODES.map(
    (code) =>
        `Model { code: ${JSON.stringify(code)}, url: ${JSON.stringify(ocr.getOcrModelDownloadUrl(code))}, sha256: ${JSON.stringify(ocr.OCR_LANGUAGE_MODEL_SHA256[code])}, bytes: ${ocr.OCR_LANGUAGE_MODEL_BYTES[code]}, name_key: ${JSON.stringify(OCR_LANGUAGE_NAME_KEYS[code])} },`,
);
const sublanguages = Object.entries(ocr.OCR_MODEL_SUBLANGUAGES).map(
    ([code, entries]) =>
        `(${JSON.stringify(code)}, &[${entries
            .filter((entry) => !entry.startsWith('~'))
            .map((entry) => JSON.stringify(entry))
            .join(', ')}]),`,
);
const nameOrder = LOCALE_DEFINITIONS.map(({ code }) => {
    const label = (language) => getNestedTranslationLeaf(LOCALE_MESSAGES[code], OCR_LANGUAGE_NAME_KEYS[language.code]);
    const sorted = [...ocr.AVAILABLE_OCR_LANGUAGES].sort(
        (left, right) => label(left).localeCompare(label(right), code) || left.code.localeCompare(right.code),
    );
    const rank = ocr.AVAILABLE_OCR_LANGUAGES.map((language) => sorted.indexOf(language));
    return `&[${rank.join(', ')}]`;
});
writeFileSync(
    join(output, 'ocr_registry.rs'),
    `
pub const LANGUAGES: &[Language] = &[${languageRows.join('\n')}];
pub const MODELS: &[Model] = &[${modelRows.join('\n')}];
pub const SUBLANGUAGES: &[(&str, &[&str])] = &[${sublanguages.join('\n')}];
pub const EARLY_PRINT: &[&str] = &[${ocr.EARLY_PRINT_MODEL_CODES.map((code) => JSON.stringify(code)).join(', ')}];
pub const MAX_LANGUAGES_PER_PAGE: usize = ${ocr.OCR_MAX_LANGUAGES_PER_PAGE};
/// For each interface language, in catalog order: each OCR language's place when sorted by its name there.
pub const NAME_ORDER: &[&[u16]] = &[${nameOrder.join(', ')}];
`,
);

// Native save mutation caps, shared directly with Stable (`packages/contracts/`).
const { PDF_NATIVE_MUTATION_LIMITS } = await import('../../packages/contracts/nativePdfMutationAdmission.ts');
const { PDF_NATIVE_IDENTITY_BINDING_LIMITS } = await import('../../packages/contracts/nativePdfIdentityBindings.ts');
const mutationLimits = [
    ['COLLECTION_ITEMS', 'usize', PDF_NATIVE_MUTATION_LIMITS.collectionItems],
    ['NOTE_TEXT_UPDATES', 'usize', PDF_NATIVE_MUTATION_LIMITS.noteTextUpdates],
    ['NOTE_GEOMETRY_UPDATES', 'usize', PDF_NATIVE_MUTATION_LIMITS.noteGeometryUpdates],
    ['NOTE_CHANGES', 'usize', PDF_NATIVE_MUTATION_LIMITS.noteChanges],
    ['TEXT_BOXES', 'usize', PDF_NATIVE_MUTATION_LIMITS.textBoxes],
    ['PAGE_GEOMETRY_MUTATIONS', 'usize', PDF_NATIVE_MUTATION_LIMITS.pageGeometryMutations],
    ['PAGE_LABEL_RANGES', 'usize', PDF_NATIVE_MUTATION_LIMITS.pageLabelRanges],
    ['BOOKMARK_ITEMS', 'usize', PDF_NATIVE_MUTATION_LIMITS.bookmarkItems],
    ['SHAPES', 'usize', PDF_NATIVE_MUTATION_LIMITS.shapes],
    ['SHAPE_POINTS', 'usize', PDF_NATIVE_MUTATION_LIMITS.shapePoints],
    ['SHAPE_STROKES', 'usize', PDF_NATIVE_MUTATION_LIMITS.shapeStrokes],
    ['SHAPE_CHUNK_POINTS', 'usize', PDF_NATIVE_MUTATION_LIMITS.shapeChunkPoints],
    ['MARKUP_GEOMETRY_ITEMS', 'usize', PDF_NATIVE_MUTATION_LIMITS.markupGeometryItems],
    ['PLACED_IMAGES', 'usize', PDF_NATIVE_MUTATION_LIMITS.placedImages],
    ['PLACED_IMAGE_BYTES', 'usize', PDF_NATIVE_MUTATION_LIMITS.placedImageBytes],
    ['PLACED_IMAGES_TOTAL_BYTES', 'u64', PDF_NATIVE_MUTATION_LIMITS.placedImagesTotalBytes],
    ['PLACED_IMAGES_INLINE_CHUNK_BYTES', 'usize', PDF_NATIVE_MUTATION_LIMITS.placedImagesInlineChunkBytes],
    ['PLACED_IMAGE_GEOMETRY_UPDATES', 'usize', PDF_NATIVE_MUTATION_LIMITS.placedImageGeometryUpdates],
    ['ANNOTATION_ID_BYTES', 'usize', PDF_NATIVE_IDENTITY_BINDING_LIMITS.annotationIdBytes],
    ['IDENTITY_CHUNK_ITEMS', 'usize', PDF_NATIVE_IDENTITY_BINDING_LIMITS.chunkItems],
    ['IDENTITY_CHUNK_BYTES', 'usize', PDF_NATIVE_IDENTITY_BINDING_LIMITS.chunkBytes],
    ['IDENTITY_SAVE_ITEMS', 'usize', PDF_NATIVE_IDENTITY_BINDING_LIMITS.saveItems],
];
for (const [name, , value] of mutationLimits) {
    if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
        throw new Error(`Invalid native mutation limit ${name}`);
    }
}
writeFileSync(
    join(output, 'native_mutation_limits.rs'),
    `${mutationLimits.map(([name, type, value]) => `pub const ${name}: ${type} = ${value};`).join('\n')}\n`,
);

// Compress the MCP contract at build time so the binary does not embed ~449 KiB of raw JSON.
console.log('cargo:rerun-if-changed=src/assistant/mcp/contract.json');
const mcpContract = JSON.stringify(JSON.parse(readFileSync(new URL('../src/assistant/mcp/contract.json', import.meta.url), 'utf8')));
writeFileSync(join(output, 'mcp_contract.json.gz'), gzipSync(mcpContract, { level: 9 }));
