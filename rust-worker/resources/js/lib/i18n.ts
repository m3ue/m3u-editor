/**
 * Translations from the editor's lang/{locale}.json, whose keys are the English strings, so
 * English needs no file. `__()` replaces `:name` placeholders as Laravel's `__()` does.
 */
let lines: Record<string, string> = {};

export async function loadTranslations(locale: string, version: string): Promise<void> {
    if (locale === 'en') {
        return;
    }
    const response = await fetch(`/lang/${encodeURIComponent(locale)}.json?v=${encodeURIComponent(version)}`);
    if (response.ok) {
        lines = (await response.json()) as Record<string, string>;
    }
}

export function __(key: string, replace: Record<string, string | number> = {}): string {
    let line = lines[key] ?? key;
    // Longest names first, so `:count` doesn't eat `:counted`
    for (const name of Object.keys(replace).sort((a, b) => b.length - a.length)) {
        const value = String(replace[name]);
        line = line
            .replaceAll(`:${name.toUpperCase()}`, value.toUpperCase())
            .replaceAll(`:${name.charAt(0).toUpperCase()}${name.slice(1)}`, value.charAt(0).toUpperCase() + value.slice(1))
            .replaceAll(`:${name}`, value);
    }
    return line;
}
