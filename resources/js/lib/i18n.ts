/**
 * Translations from the editor's lang/{locale}.json, whose keys are the English strings, so
 * English needs no file. `__()` replaces `:name` placeholders as Laravel's `__()` does. A plural's
 * entry is an object of its forms (`one`, `other`, `=0`), as the framework's `lang::choice!`
 * reads it.
 */
let lines: Record<string, string | Record<string, string>> = {};
let plurals = new Intl.PluralRules('en');

export async function loadTranslations(locale: string, version: string): Promise<void> {
    if (locale === 'en') {
        return;
    }
    plurals = new Intl.PluralRules(locale.replace('_', '-'));
    const response = await fetch(`/lang/${encodeURIComponent(locale)}.json?v=${encodeURIComponent(version)}`);
    if (response.ok) {
        lines = (await response.json()) as Record<string, string | Record<string, string>>;
    }
}

function replacePlaceholders(line: string, replace: Record<string, string | number>): string {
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

export function __(key: string, replace: Record<string, string | number> = {}): string {
    const line = lines[key];
    return replacePlaceholders(typeof line === 'string' ? line : key, replace);
}

/**
 * `lang::choice!`: `count`'s form of the English `singular` and `plural`, translated by the
 * plural's entry (its form for that exact number, then for the count's plural category in the
 * locale, then `other`), with `:count` added unless `replace` formats its own.
 */
export function trans_choice(count: number, singular: string, plural: string, replace: Record<string, string | number> = {}): string {
    const line = lines[plural];
    let text: string;
    if (line === undefined) {
        text = count === 1 ? singular : plural;
    } else if (typeof line === 'string') {
        text = line;
    } else {
        text = line[`=${count}`] ?? line[plurals.select(count)] ?? line.other ?? plural;
    }
    return replacePlaceholders(text, { count, ...replace });
}
