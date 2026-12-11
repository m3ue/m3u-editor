import { ArrowDown, ArrowUp, Plus, Trash2 } from 'lucide-react';

import { Button } from '@/components/ui/button';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from '@/components/ui/input-group';
import { __ } from '@/lib/i18n';
import { type FieldAction } from '@/wayfinder/pages';

import { FieldActionButton } from './field-action-button';

/**
 * A list of text values (Filament's `simple()` repeater): add, remove and reorder them, at
 * most `maxItems`, with an optional action on each.
 */
export function ListInput({
    id,
    value,
    placeholder,
    maxItems,
    addLabel,
    itemAction,
    running,
    onAction,
    onChange,
}: {
    id: string;
    value: string[];
    placeholder?: string;
    maxItems: number | null;
    addLabel: string;
    itemAction: FieldAction | null;
    running?: string | null;
    onAction?: (action: FieldAction, value?: string, index?: number) => void;
    onChange: (value: string[]) => void;
}) {
    const set = (index: number, item: string) => onChange(value.map((current, at) => (at === index ? item : current)));
    const move = (from: number, to: number) => {
        const next = [...value];
        [next[from], next[to]] = [next[to], next[from]];
        onChange(next);
    };
    const full = maxItems !== null && value.length >= maxItems;

    return (
        <div id={id} className="grid gap-2">
            {value.map((item, index) => (
                <InputGroup key={index}>
                    <InputGroupInput
                        value={item}
                        placeholder={placeholder}
                        aria-label={`${__(addLabel)} ${index + 1}`}
                        onChange={(event) => set(index, event.target.value)}
                    />
                    <InputGroupAddon align="inline-end">
                        {itemAction && onAction && (
                            <FieldActionButton
                                action={itemAction}
                                running={running === `${itemAction.name}:${index}`}
                                onRun={() => onAction(itemAction, item, index)}
                            />
                        )}
                        <InputGroupButton
                            size="icon-xs"
                            aria-label={__('Move up')}
                            disabled={index === 0}
                            onClick={() => move(index, index - 1)}
                        >
                            <ArrowUp />
                        </InputGroupButton>
                        <InputGroupButton
                            size="icon-xs"
                            aria-label={__('Move down')}
                            disabled={index === value.length - 1}
                            onClick={() => move(index, index + 1)}
                        >
                            <ArrowDown />
                        </InputGroupButton>
                        <InputGroupButton
                            size="icon-xs"
                            aria-label={__('Remove')}
                            onClick={() => onChange(value.filter((_, at) => at !== index))}
                        >
                            <Trash2 />
                        </InputGroupButton>
                    </InputGroupAddon>
                </InputGroup>
            ))}
            <div>
                <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={full}
                    onClick={() => onChange([...value, ''])}
                >
                    <Plus />
                    {__(addLabel)}
                </Button>
            </div>
        </div>
    );
}
