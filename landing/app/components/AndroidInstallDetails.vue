<template>
  <details class="android-install">
    <summary>{{ t('home.installers.android.verify') }}</summary>
    <p>{{ t('docs.unsigned.androidInstall') }}</p>
    <p v-if="certificate">
      {{ t('docs.unsigned.androidVerify', { command: 'apksigner verify --print-certs ' + installer.name }) }}
    </p>
    <div
      v-for="digest in digests"
      :key="digest.id"
    >
      <div class="digest-heading">
        <strong>{{ digest.label }}</strong>
        <LandingButton
          v-if="isSupported"
          color="neutral"
          variant="outline"
          size="xs"
          :label="copied && text === digest.value ? t('home.installers.android.copied') : t('home.installers.android.copy')"
          @click="copy(digest.value)"
        />
      </div>
      <code>{{ digest.value }}</code>
    </div>
    <p>{{ t('docs.unsigned.androidUpdates') }}</p>
  </details>
</template>

<script setup lang="ts">
import type { IReleaseInstaller } from '@releaseSelection';
import { useClipboard } from '@vueuse/core';
import { ANDROID_SIGNING_CERT_SHA256 as certificate } from '~/constants/androidSigningCertificate';

const props = defineProps<{ installer: IReleaseInstaller }>();
const { t } = useTypedI18n();
const { copy, copied, text, isSupported } = useClipboard({ legacy: true });
const digests = computed(() => [
  ...(props.installer.sha256 ? [{ id: 'apk', label: 'APK SHA-256', value: props.installer.sha256 }] : []),
  ...(certificate ? [{ id: 'cert', label: t('home.installers.android.certificate'), value: certificate }] : []),
]);
</script>

<style scoped>
.android-install {
  font-size: 0.875rem;
  overflow-wrap: anywhere;
}

summary {
  cursor: pointer;
  color: var(--landing-accent);
  font-weight: 600;
}

p,
.digest-heading {
  margin-block: 0.625rem;
}

.digest-heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
}

code {
  user-select: all;
}
</style>
