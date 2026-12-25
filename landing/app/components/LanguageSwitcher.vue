<template>
  <!-- A disclosure, not a modal popover: the menu opens in place and closes on
       Escape, an outside press or focus moving elsewhere on the page. -->
  <div
    ref="root"
    class="language-switcher"
    @keydown.esc="open && close(true)"
    @focusout="closeWhenFocusLeaves"
  >
    <!-- The flag alone marks the current language; the menu lists the names.
         Disabled until mounted, when the button can open the menu. -->
    <LandingButton
      ref="trigger"
      :icon="activeLanguage.icon"
      :aria-label="activeLanguage.name"
      :title="activeLanguage.name"
      :aria-expanded="open"
      :aria-controls="open ? menuId : undefined"
      color="neutral"
      variant="ghost"
      size="md"
      square
      :disabled="!mounted"
      class="language-switcher-trigger"
      @click="toggle"
    />

    <div
      v-if="open"
      :id="menuId"
      ref="menu"
      class="language-switcher-menu"
    >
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
  </div>
</template>

<script setup lang="ts">
import { defaultDocument, useEventListener, useMounted } from '@vueuse/core';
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
const mounted = useMounted();
const menuId = useId();
const root = useTemplateRef('root');
const trigger = useTemplateRef('trigger');
const menu = useTemplateRef('menu');

const { locale, setLocale } = useTypedI18n();

// Like Reka before it, dismiss on press rather than click: iOS Safari sends no
// click for a tap on plain text.
useEventListener(defaultDocument, 'pointerdown', (event) => {
  if (open.value && event.target instanceof Node && !root.value?.contains(event.target)) {
    close(false);
  }
});

async function toggle() {
  if (open.value) {
    close(false);
    return;
  }
  open.value = true;
  await nextTick();
  menu.value?.querySelector<HTMLElement>('[aria-pressed="true"]')?.focus();
}

function close(restoreFocus: boolean) {
  open.value = false;
  const button = trigger.value?.$el;
  if (restoreFocus && button instanceof HTMLElement) {
    button.focus();
  }
}

// Tabbing past the menu closes it. A press inside can blur to nothing (Safari
// does not focus buttons on click), so only focus that lands elsewhere counts.
function closeWhenFocusLeaves(event: FocusEvent) {
  if (open.value && event.relatedTarget instanceof Node && !root.value?.contains(event.relatedTarget)) {
    close(false);
  }
}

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
  close(true);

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
