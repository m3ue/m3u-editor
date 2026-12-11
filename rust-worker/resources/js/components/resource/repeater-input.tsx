import { ChevronDown, Plus, Trash2 } from 'lucide-react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { Card, CardAction, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Spinner } from '@/components/ui/spinner';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type FieldAction, type Field as FieldDefinition } from '@/wayfinder/pages';

import { type FieldValue, FormField, isVisible } from './form-field';
import { icons } from './icons';

/** A repeater's record: its fields' values (and its `id` once saved). */
export type RepeaterItem = Record<string, string | number | boolean | null>;

const gridColumns: Record<number, string> = {
    1: 'grid-cols-1',
    2: 'grid-cols-1 md:grid-cols-2',
    3: 'grid-cols-1 md:grid-cols-3',
    4: 'grid-cols-1 md:grid-cols-4',
};

function span(field: FieldDefinition): string | undefined {
    if (field.column_span === 'full') {
        return 'col-span-full';
    }
    if (field.column_span === 'one') {
        return undefined;
    }
    return { 2: 'md:col-span-2', 3: 'md:col-span-3', 4: 'md:col-span-4' }[field.column_span.columns];
}

/** A card field's value as its input edits it (a number as text). */
function editable(value: unknown): FieldValue {
    if (value === undefined) {
        return null;
    }
    return typeof value === 'number' ? String(value) : (value as FieldValue);
}

/**
 * A list of records (Filament's relationship repeater): each a collapsible card of fields,
 * titled by its first filled `item_label` field, with an optional action and a remove button.
 * The cards' fields may follow the form's fields (`context`) as well as their own card's.
 */
export function RepeaterInput({
    id,
    name,
    value,
    fields,
    columns,
    addLabel,
    itemLabel,
    newItemLabel,
    itemDefaults,
    itemAction,
    context,
    errors,
    running,
    onAction,
    onChange,
}: {
    id: string;
    /** The repeater's field, which its cards' fields and errors are named under. */
    name: string;
    value: RepeaterItem[];
    fields: FieldDefinition[];
    columns: number;
    addLabel: string;
    itemLabel: string[];
    newItemLabel: string;
    itemDefaults: Record<string, unknown>;
    itemAction: FieldAction | null;
    context: Record<string, unknown>;
    /** The form's errors, by path (`profiles.2.username`). */
    errors: Record<string, string | undefined>;
    running?: string | null;
    onAction?: (action: FieldAction, value?: unknown, index?: number) => void;
    onChange: (value: RepeaterItem[]) => void;
}) {
    const [collapsed, setCollapsed] = useState<Record<number, boolean>>({});
    const set = (index: number, name: string, field: FieldValue) =>
        onChange(value.map((item, at) => (at === index ? { ...item, [name]: field as RepeaterItem[string] } : item)));
    const remove = (index: number) => {
        onChange(value.filter((_, at) => at !== index));
        setCollapsed({});
    };
    const title = (item: RepeaterItem) => {
        const named = itemLabel.map((name) => item[name]).find((label) => typeof label === 'string' && label.trim());
        return typeof named === 'string' ? named : __(newItemLabel);
    };

    return (
        <div id={id} className="grid gap-3">
            {value.map((item, index) => {
                const scope = { ...context, ...item };
                const open = !collapsed[index];
                const ActionIcon = itemAction?.icon ? icons[itemAction.icon] : null;
                const showAction = itemAction && onAction && isVisible(itemAction, context);
                return (
                    <Collapsible
                        key={index}
                        open={open}
                        onOpenChange={(next) => setCollapsed({ ...collapsed, [index]: !next })}
                    >
                        <Card className="gap-0 py-0">
                            <CardHeader className="flex items-center gap-2 py-3">
                                <CollapsibleTrigger asChild>
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="icon-sm"
                                        aria-label={open ? __('Collapse') : __('Expand')}
                                    >
                                        <ChevronDown className={cn('transition-transform', !open && '-rotate-90')} />
                                    </Button>
                                </CollapsibleTrigger>
                                <CardTitle className="truncate text-sm">{title(item)}</CardTitle>
                                <CardAction className="flex items-center gap-1">
                                    {showAction && (
                                        <Button
                                            type="button"
                                            variant="outline"
                                            size="sm"
                                            title={__(itemAction.tooltip ?? itemAction.label)}
                                            disabled={running === `${itemAction.name}:${index}`}
                                            onClick={() => onAction(itemAction, item, index)}
                                        >
                                            {running === `${itemAction.name}:${index}` ? (
                                                <Spinner />
                                            ) : (
                                                ActionIcon && <ActionIcon />
                                            )}
                                            {__(itemAction.label)}
                                        </Button>
                                    )}
                                    <Button
                                        type="button"
                                        variant="ghost"
                                        size="icon-sm"
                                        aria-label={__('Remove')}
                                        onClick={() => remove(index)}
                                    >
                                        <Trash2 />
                                    </Button>
                                </CardAction>
                            </CardHeader>
                            <CollapsibleContent>
                                <CardContent className="pb-4">
                                    <div className={cn('grid items-start gap-4', gridColumns[columns])}>
                                        {fields
                                            .filter((field) => isVisible(field, scope))
                                            .map((field) => (
                                                <div key={field.name} className={span(field)}>
                                                    <FormField
                                                        field={{ ...field, name: `${name}.${index}.${field.name}` }}
                                                        value={editable(item[field.name])}
                                                        error={errors[`${name}.${index}.${field.name}`]}
                                                        onChange={(next) => set(index, field.name, next)}
                                                    />
                                                </div>
                                            ))}
                                    </div>
                                </CardContent>
                            </CollapsibleContent>
                        </Card>
                    </Collapsible>
                );
            })}
            <div>
                <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    onClick={() => onChange([...value, { ...(itemDefaults as RepeaterItem) }])}
                >
                    <Plus />
                    {__(addLabel)}
                </Button>
            </div>
        </div>
    );
}
