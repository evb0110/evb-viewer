<template>
  <div
    class="installer-row"
    :class="{ 'installer-row-recommended': recommended }"
  >
    <a
      class="installer-item"
      :class="{ 'installer-item-recommended': recommended }"
      v-bind="$attrs"
    >
      <div class="installer-item-info">
        <div class="installer-item-header">
          <span class="installer-item-variant">{{ title }}</span>
          <span
            v-if="recommended"
            class="installer-badge"
          >
            {{ t('home.installers.recommended') }}
          </span>
        </div>
        <span class="installer-item-detail">{{ detail }}</span>
        <span class="installer-item-meta">{{ meta }}</span>
      </div>
      <span class="installer-item-chip">
        <AppIcon
          :name="icon"
          class="installer-item-icon"
        />
      </span>
    </a>
    <slot name="mirror" />
  </div>
</template>

<script setup lang="ts">
defineOptions({ inheritAttrs: false });
defineProps<{
  title: string;
  detail: string;
  meta: string;
  icon: string;
  recommended?: boolean;
}>();
const { t } = useTypedI18n();
</script>
