import { useEffect, useState } from 'react';

import { type Choice, type Field as FieldDefinition } from '@/wayfinder/pages';

/**
 * A select's options from its `options_from` route (Filament's `options(fn (Get $get))` with a
 * lookup), fetched again whenever a field it follows changes; null for a field without one.
 */
export function useRemoteOptions(field: FieldDefinition, data: Record<string, unknown>): Choice[] | null {
    const source = field.options_from;
    const [options, setOptions] = useState<Choice[]>([]);
    const query = new URLSearchParams();
    for (const name of source?.sends ?? []) {
        const value = data[name];
        if (value !== undefined && value !== null && value !== '') {
            query.append(name, String(value));
        }
    }
    // A route may carry its own query (an edit form's fixed playlist), so join onto it
    const separator = source?.url.includes('?') ? '&' : '?';
    const url = source ? (query.size > 0 ? `${source.url}${separator}${query}` : source.url) : null;

    useEffect(() => {
        if (url === null) {
            return;
        }
        let current = true;
        fetch(url, { headers: { Accept: 'application/json' } })
            .then((response) => (response.ok ? (response.json() as Promise<Choice[]>) : []))
            .then((found) => current && setOptions(found))
            .catch(() => current && setOptions([]));
        return () => {
            current = false;
        };
    }, [url]);

    return source ? options : null;
}
