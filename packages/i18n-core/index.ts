export { DEFAULT_LOCALE, isSupportedLocale, LOCALE_CODES, resolveLocale, type TLocale } from '@i18n-core/localeCodes';

export { LOCALE_DEFINITIONS } from '@i18n-core/localeDefinitions';

export { PRIVACY_MESSAGES, type IPrivacyMessages, type IPrivacySectionMessages } from '@i18n-core/privacyMessages';

export {
    formatTranslationLeaf,
    getNestedTranslationLeaf,
    isPluralMessage,
    normalizeTranslationParams,
    plural,
    type IPluralMessage,
    type TMessageInterpolationValue,
    type TMessageParams,
    type TPluralCategory,
    type IPluralForms,
    type TTranslationLeaf,
} from '@i18n-core/messageFormat';

export type {
    TLocaleMessagesShapeFrom,
    TLocaleSchemaFrom,
    TTranslationLeafFromSchema,
    TTranslationKeyFromNode,
    TTranslationMessageFromSchema,
    TTranslationParamsFromSchema,
} from '@i18n-core/schemaTypes';

export {
    createLocaleRuntime,
    splitMessageTemplate,
    type ILocaleRuntime,
    type ILocaleRuntimeOptions,
    type IValueCell,
    type TLocaleMessages,
    type TMessageTemplatePart,
} from '@i18n-core/localeRuntime';
