import { pickLanguage, SUPPORTED_LANGUAGES } from '@gui/utils/languages';
import i18n from 'i18next';
import { initReactI18next } from 'react-i18next';
import { applyScreenFonts, readPref, writePref } from './prefs';
import type { Module, WebApi } from './types';

// web: 이 화면의 글, common: GUI 브리지(createApi)가 만드는 오류 문구,
// gui: 앱과 같은 화면(예약·사바쨩 설정·점검 등)은 앱 문구를 그대로 쓴다 (코드에서는 `tg('키')`)
type Catalog = Record<string, Record<string, unknown>>;
declare const __WEB_CATALOGS__: Record<string, string>;

async function bundles(lang: string): Promise<Catalog> {
    if (import.meta.env.DEV) return devBundles(lang);
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 10_000);
    try {
        const response = await fetch(import.meta.env.BASE_URL + __WEB_CATALOGS__[lang], {
            signal: controller.signal,
        });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const data = await response.json();
        if (!data?.web?.app_name || !data.common || !data.gui) throw new Error('Invalid locale');
        return data;
    } finally {
        clearTimeout(timeout);
    }
}

// 개발·테스트에서만 원본을 읽는다. 배포 빌드에 번역을 JS로 중복해서 싣지 않는다.
async function devBundles(lang: string): Promise<Catalog> {
    const files = import.meta.glob<Record<string, unknown>>(
        ['@locales/*/web.json', '@locales/*/common.json', '@locales/*/gui.json'],
        {
            import: 'default',
        },
    );
    const entries = Object.entries(files).filter(([k]) => k.includes(`/${lang}/`));
    return Object.fromEntries(
        await Promise.all(
            entries.map(async ([key, load]) => {
                const ns = key.slice(key.lastIndexOf('/') + 1, -'.json'.length);
                return [ns, await load()];
            }),
        ),
    );
}

/** 이 브라우저에서 고른 언어, 없으면 브라우저 언어 */
export const startLanguage = () => {
    const saved = readPref('language');
    return saved && SUPPORTED_LANGUAGES.includes(saved) ? saved : pickLanguage(globalThis.navigator?.languages ?? []);
};

export async function initI18n(language = startLanguage()) {
    const languages = [...new Set([language, 'en'])];
    const results = await Promise.allSettled(languages.map(bundles));
    const resources: Record<string, Catalog> = {};
    results.forEach((result, i) => {
        if (result.status === 'fulfilled') resources[languages[i]] = result.value;
    });
    if (!resources[language]) language = 'en';
    if (!resources[language]) throw new Error('No locale available');
    await i18n.use(initReactI18next).init({
        lng: language,
        fallbackLng: 'en',
        resources,
        ns: ['web', 'common', 'gui'],
        defaultNS: 'web',
        interpolation: { escapeValue: false },
        // 모듈 locales를 나중에 붙여도 번역된 이름으로 다시 그린다 (registerModuleLocales)
        react: { bindI18nStore: 'added' },
    });
    document.documentElement.lang = language;
    document.title = i18n.t('app_name');
    applyScreenFonts(undefined, language);
    return i18n;
}

let selection = 0;

/** 이 화면의 언어를 바꾸고 이 브라우저에 기억한다. 늦게 온 이전 선택은 적용하지 않는다. */
export async function setLanguage(language: string) {
    if (!SUPPORTED_LANGUAGES.includes(language)) return;
    const current = ++selection;
    if (!i18n.hasResourceBundle(language, 'web')) {
        const loaded = await bundles(language).catch((error: unknown) => {
            if (selection === current) throw error;
            return null;
        });
        if (!loaded || selection !== current) return;
        for (const [ns, data] of Object.entries(loaded)) {
            i18n.addResourceBundle(language, ns, data, true, true);
        }
    }
    await i18n.changeLanguage(language);
    if (selection !== current) return;
    writePref('language', language);
    document.documentElement.lang = language;
    document.title = i18n.t('app_name');
    applyScreenFonts(undefined, language);
}

export default i18n;

const moduleLocalesLoaded = new Set();

/** 모듈 locales(`mod_<이름>`)를 붙인다: 게임 이름·설정 이름·선택지·약관 (GUI useServerStore와 같다).
 * 모듈 판마다 한 번이고, 받지 못한 모듈은 다음 목록 때 다시 받는다. 붙이면 화면이 다시 그려진다(`bindI18nStore`) */
export async function registerModuleLocales(
    api: Pick<WebApi, 'moduleGetLocales'>,
    modules: Pick<Module, 'name' | 'version'>[],
) {
    const pending = (modules || []).filter((m) => !moduleLocalesLoaded.has(`${m.name}@${m.version || ''}`));
    await Promise.all(
        pending.map(async (m) => {
            const all = await api.moduleGetLocales?.(m.name);
            const entries = Object.entries(all || {}).filter(([, data]) => data && typeof data === 'object');
            if (entries.length === 0) return;
            for (const [lang, data] of entries) i18n.addResourceBundle(lang, `mod_${m.name}`, data, true, true);
            moduleLocalesLoaded.add(`${m.name}@${m.version || ''}`);
        }),
    );
}
