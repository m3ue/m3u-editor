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

/**
 * `trans_choice($key, $count, $replace)`: the line's `|`-separated form for `count` (an explicit
 * `{n}` or `[a,b]` range first, else singular for one and plural otherwise), with `:count` added.
 */
export function trans_choice(key: string, count: number, replace: Record<string, string | number> = {}): string {
    const segments = (lines[key] ?? key).split('|');
    let picked: string | undefined;
    for (const segment of segments) {
        const exact = segment.match(/^\s*\{(\d+)\}\s*/);
        const range = segment.match(/^\s*\[(\d+|\*),\s*(\d+|\*)\]\s*/);
        if (exact && Number(exact[1]) === count) {
            picked = segment.slice(exact[0].length);
        } else if (range && (range[1] === '*' || count >= Number(range[1])) && (range[2] === '*' || count <= Number(range[2]))) {
            picked = segment.slice(range[0].length);
        }
        if (picked !== undefined) {
            break;
        }
    }
    if (picked === undefined) {
        const plain = segments.map((segment) => segment.replace(/^\s*(\{\d+\}|\[(\d+|\*),\s*(\d+|\*)\])\s*/, ''));
        picked = plain[count === 1 ? 0 : Math.min(1, plain.length - 1)];
    }
    let line = picked;
    for (const [name, value] of Object.entries({ ...replace, count }).sort(([a], [b]) => b.length - a.length)) {
        line = line.replaceAll(`:${name}`, String(value));
    }
    return line;
}
