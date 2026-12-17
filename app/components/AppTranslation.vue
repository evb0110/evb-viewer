<template>
    <TranslationParts />
</template>

<script setup lang="ts">
import { Fragment, h } from 'vue';
import type { TTranslationKey } from '@i18n-app';
import { splitMessageTemplate } from '@i18n-core';
import { appLocaleRuntime } from '@app/utils/appLocaleRuntime';

// Renders a translated message whose `{name}` placeholders are filled by the
// matching named slots, so markup can sit inside localized word order.
const props = defineProps<{ keypath: TTranslationKey }>();
const slots = useSlots();

const TranslationParts = () =>
    h(
        Fragment,
        splitMessageTemplate(appLocaleRuntime.translate(props.keypath)).map((part) =>
            part.kind === 'placeholder' ? (slots[part.name]?.() ?? part.text) : part.text,
        ),
    );
</script>
