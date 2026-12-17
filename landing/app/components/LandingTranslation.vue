<template>
  <TranslationParts />
</template>

<script setup lang="ts">
import { h } from 'vue';
import type { TTranslationKey } from '~/i18n/locales';
import { splitMessageTemplate } from '~/i18n/core';

// Renders a translated message whose `{name}` placeholders are filled by the
// matching named slots, so markup can sit inside localized word order.
const props = defineProps<{
  keypath: TTranslationKey;
  tag: string;
}>();
const slots = useSlots();
const { t } = useTypedI18n();

const TranslationParts = () =>
  h(
    props.tag,
    splitMessageTemplate(t(props.keypath)).map((part) => (part.kind === 'placeholder' ? (slots[part.name]?.() ?? part.text) : part.text)),
  );
</script>
