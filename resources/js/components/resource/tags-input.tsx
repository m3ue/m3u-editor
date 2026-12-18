import { X } from 'lucide-react';
import { useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { __ } from '@/lib/i18n';

/**
 * Free text values (Filament's `TagsInput`): each added with Return or Tab, shown as a removable
 * badge, with the field's suggestions offered as the user types.
 */
export function TagsInput({
    id,
    value,
    suggestions,
    placeholder,
    onChange,
}: {
    id: string;
    value: string[];
    suggestions: string[];
    placeholder?: string;
    onChange: (value: string[]) => void;
}) {
    const [draft, setDraft] = useState('');
    const add = () => {
        const tag = draft.trim();
        // Filament keeps each tag once
        if (tag !== '' && !value.includes(tag)) {
            onChange([...value, tag]);
        }
        setDraft('');
    };

    return (
        <div className="flex min-h-9 w-full flex-wrap items-center gap-1 rounded-md border border-input bg-transparent px-2 py-1.5 shadow-xs focus-within:border-ring focus-within:ring-[3px] focus-within:ring-ring/50 dark:bg-input/30">
            {value.map((tag) => (
                <Badge key={tag} variant="secondary" className="gap-1">
                    {tag}
                    <button
                        type="button"
                        aria-label={`${__('Remove')} ${tag}`}
                        className="rounded-sm opacity-70 hover:opacity-100"
                        onClick={() => onChange(value.filter((item) => item !== tag))}
                    >
                        <X className="size-3" />
                    </button>
                </Badge>
            ))}
            <input
                id={id}
                list={suggestions.length > 0 ? `${id}-suggestions` : undefined}
                value={draft}
                placeholder={value.length === 0 ? (placeholder ?? __('New tag')) : undefined}
                className="min-w-24 flex-1 bg-transparent px-1 text-sm outline-none placeholder:text-muted-foreground"
                onChange={(event) => setDraft(event.target.value)}
                onBlur={add}
                onKeyDown={(event) => {
                    if (event.key === 'Enter' || (event.key === 'Tab' && draft.trim() !== '')) {
                        event.preventDefault();
                        add();
                    } else if (event.key === 'Backspace' && draft === '' && value.length > 0) {
                        onChange(value.slice(0, -1));
                    }
                }}
            />
            {suggestions.length > 0 && (
                <datalist id={`${id}-suggestions`}>
                    {suggestions
                        .filter((suggestion) => !value.includes(suggestion))
                        .map((suggestion) => (
                            <option key={suggestion} value={suggestion} />
                        ))}
                </datalist>
            )}
        </div>
    );
}
