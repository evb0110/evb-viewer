<template>
  <div class="language-switcher">
    <LandingPopover
      v-model:open="open"
      :content="{ align: 'end', sideOffset: 8 }"
    >
      <!-- The flag alone marks the current language; the menu lists the names. -->
      <LandingButton
        :icon="activeLanguage.icon"
        :aria-label="activeLanguage.name"
        :title="activeLanguage.name"
        color="neutral"
        variant="ghost"
        size="md"
        square
        class="language-switcher-trigger"
      />

      <template #content>
        <div class="language-switcher-menu">
          <LandingButton
            v-for="option in languageOptions"
            :key="option.code"
            :label="option.name"
            :icon="option.icon"
            color="neutral"
            :variant="option.code === activeLocaleCode ? 'soft' : 'ghost'"
            size="md"
            class="language-switcher-option"
            :aria-pressed="option.code === activeLocaleCode"
            @click="switchTo(option.code)"
          />
        </div>
      </template>
    </LandingPopover>
  </div>
</template>

<script setup lang="ts">
import { DEFAULT_LOCALE, LOCALE_CODES, LOCALE_DEFINITIONS, type TLocale } from '~/i18n/locales';

interface ILanguageOption {
  code: TLocale;
  icon: string;
  name: string;
}

const LOCALE_FLAG_ICONS = {
  en: 'i-circle-flags-gb',
  ru: 'i-circle-flags-ru',
  fr: 'i-circle-flags-fr',
  de: 'i-circle-flags-de',
  es: 'i-circle-flags-es',
  it: 'i-circle-flags-it',
  pt: 'i-circle-flags-pt',
  'pt-BR': 'i-circle-flags-br',
  nl: 'i-circle-flags-nl',
} as const satisfies Readonly<Record<TLocale, string>>;

const fallbackLanguageOption: ILanguageOption = {
  code: DEFAULT_LOCALE,
  icon: LOCALE_FLAG_ICONS[DEFAULT_LOCALE],
  name: LOCALE_DEFINITIONS[0].name,
};

const open = ref(false);

const { locale, setLocale } = useTypedI18n();

const languageOptions = computed<ILanguageOption[]>(() =>
  LOCALE_DEFINITIONS.map((localeDefinition) => ({
    code: localeDefinition.code,
    icon: LOCALE_FLAG_ICONS[localeDefinition.code],
    name: localeDefinition.name,
  })),
);

const activeLocaleCode = computed<TLocale>(() => {
  const currentLocale = locale.value;
  return isLocale(currentLocale) ? currentLocale : DEFAULT_LOCALE;
});

const activeLanguage = computed(
  () => languageOptions.value.find((option) => option.code === activeLocaleCode.value) ?? fallbackLanguageOption,
);

async function switchTo(code: TLocale) {
  open.value = false;

  if (code === activeLocaleCode.value) {
    return;
  }

  await setLocale(code);
}

function isLocale(value: string): value is TLocale {
  return LOCALE_CODES.some((code) => code === value);
}
</script>

<style scoped>
/* The flag stays at text size, like the menu entries. */
.language-switcher-trigger :deep([data-slot='leadingIcon']) {
  width: 1rem;
  height: 1rem;
}
</style>
