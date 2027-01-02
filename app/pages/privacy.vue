<template>
    <main class="privacy-page">
        <article class="privacy-document">
            <header>
                <p class="privacy-brand">EVB Viewer</p>
                <h1>{{ privacyCopy.hero.title }}</h1>
                <p class="privacy-summary">
                    {{ privacyCopy.hero.subtitle }}
                </p>
                <p class="privacy-effective-date">{{ privacyCopy.hero.effectiveDate }}</p>
            </header>

            <section>
                <h2>{{ privacyCopy.documents.heading }}</h2>
                <p>{{ privacyCopy.documents.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.assistant.heading }}</h2>
                <p>{{ privacyCopy.assistant.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.diagnostics.heading }}</h2>
                <p>{{ privacyCopy.diagnostics.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.analytics.heading }}</h2>
                <p>{{ privacyCopy.analytics.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.extension.heading }}</h2>
                <p>{{ privacyCopy.extension.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.settings.heading }}</h2>
                <p>{{ privacyCopy.settings.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.storage.heading }}</h2>
                <p>{{ privacyCopy.storage.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.retention.heading }}</h2>
                <p>{{ privacyCopy.retention.body }}</p>
            </section>

            <section>
                <h2>{{ privacyCopy.contact.heading }}</h2>
                <p>{{ privacyCopy.contact.body }}</p>
            </section>

            <footer class="privacy-footer">
                <NuxtLink
                    class="privacy-back-link"
                    to="/"
                >
                    <AppIcon
                        name="i-ph-arrow-left"
                        aria-hidden="true"
                    />
                    <span>{{ t('about.backToViewer') }}</span>
                </NuxtLink>
            </footer>
        </article>
    </main>
</template>

<script setup lang="ts">
import { PRIVACY_MESSAGES } from '@i18n-core';

const { locale, t } = useTypedI18n();
const runtimeConfig = useRuntimeConfig();
const privacyCopy = computed(() => PRIVACY_MESSAGES[locale.value]);
const landingPrivacyUrl = computed(() => {
    const configured = typeof runtimeConfig.public.landingUrl === 'string' ? runtimeConfig.public.landingUrl.trim() : '';
    try {
        return new URL('/privacy', configured || 'https://evb-viewer.com').toString();
    } catch {
        return 'https://evb-viewer.com/privacy';
    }
});

useHead(() => ({
    title: `${privacyCopy.value.seo.title} | EVB Viewer`,
    meta: [
        {
            name: 'description',
            content: privacyCopy.value.seo.description,
        },
    ],
    link: [
        {
            rel: 'canonical',
            href: landingPrivacyUrl.value,
        },
    ],
}));
</script>

<style scoped>
.privacy-page {
    --app-privacy-document-max-width: 50rem;
    --app-privacy-measure: 42rem;
}

.privacy-page {
    min-height: 100dvh;
    padding: var(--app-privacy-page-padding) var(--app-privacy-inline-padding) var(--app-privacy-responsive-padding);
    background: var(--app-bg);
    color: var(--app-text);
}

.privacy-document {
    width: min(100%, var(--app-privacy-document-max-width));
    margin: 0 auto;
}

.privacy-document header {
    padding-bottom: var(--app-privacy-footer-padding);
    border-bottom: 1px solid var(--app-border);
}

.privacy-brand,
.privacy-effective-date {
    color: var(--app-text-muted);
    font-size: var(--app-text-size-body);
}

.privacy-brand {
    margin: 0 0 var(--app-space-3xl);
    font-weight: var(--app-font-weight-semibold);
    color: var(--app-primary);
}

.privacy-document h1 {
    margin: 0;
    font-family: var(--app-font-display);
    font-weight: normal;
    font-size: var(--app-privacy-title-size);
    text-wrap: balance;
    line-height: 1.1;
}

.privacy-summary {
    max-width: var(--app-privacy-measure);
    margin: var(--app-space-6xl) 0 0;
    color: var(--app-text-muted);
    font-size: var(--app-text-size-title-md);
    line-height: 1.6;
}

.privacy-effective-date {
    margin: var(--app-space-6xl) 0 0;
}

.privacy-document section {
    padding-top: var(--app-privacy-section-margin);
}

.privacy-document h2 {
    margin: 0 0 var(--app-space-lg);
    font-family: var(--app-font-display);
    font-weight: normal;
    font-size: var(--app-text-size-title-lg);
    line-height: var(--app-line-height-text);
}

.privacy-document p {
    margin: 0;
    line-height: 1.75;
}

.privacy-footer {
    display: flex;
    justify-content: flex-start;
    margin-block-start: var(--app-space-12xl);
}

.privacy-back-link {
    display: inline-flex;
    align-items: center;
    gap: var(--app-space-sm);
    color: var(--app-primary);
    text-decoration: underline;
    text-underline-offset: var(--app-space-xs);
}

.privacy-back-link:hover {
    color: var(--app-primary-hover);
}

.privacy-back-link:focus-visible {
    outline: 2px solid var(--app-primary);
    outline-offset: 3px;
    border-radius: var(--app-radius-xs);
}

.privacy-back-link :deep(svg) {
    flex: 0 0 auto;
}

@media (width >= 48rem) {
    .privacy-page {
        padding-top: var(--app-privacy-responsive-padding);
    }

    .privacy-document h1 {
        font-size: var(--app-privacy-title-size-wide);
    }
}
</style>
