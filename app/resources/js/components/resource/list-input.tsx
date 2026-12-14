import { ArrowDown, ArrowUp, GripVertical, Plus, Trash2 } from 'lucide-react';
import { useState } from 'react';

import { Button } from '@/components/ui/button';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from '@/components/ui/input-group';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type FieldAction } from '@/wayfinder/pages';

import { FieldActionButton } from './field-action-button';

/**
 * A list of text values (Filament's `simple()` repeater): add, remove and reorder them (by
 * dragging an item's handle, or with its arrows), at most `maxItems`, with an optional action
 * on each.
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
        if (from === to) {
            return;
        }
        const next = [...value];
        const [moved] = next.splice(from, 1);
        next.splice(to, 0, moved);
        onChange(next);
    };
    // Only a row whose handle is held drags, so its text can still be selected
    const [armed, setArmed] = useState<number | null>(null);
    const [dragging, setDragging] = useState<number | null>(null);
    const [over, setOver] = useState<number | null>(null);
    const endDrag = () => {
        setArmed(null);
        setDragging(null);
        setOver(null);
    };
    const full = maxItems !== null && value.length >= maxItems;

    return (
        <div id={id} className="grid gap-2">
            {value.map((item, index) => (
                <div
                    key={index}
                    draggable={armed === index}
                    onDragStart={(event) => {
                        event.dataTransfer.effectAllowed = 'move';
                        event.dataTransfer.setData('text/plain', String(index));
                        setDragging(index);
                    }}
                    onDragOver={(event) => {
                        if (dragging === null) {
                            return;
                        }
                        event.preventDefault();
                        event.dataTransfer.dropEffect = 'move';
                        setOver(index);
                    }}
                    onDrop={(event) => {
                        event.preventDefault();
                        if (dragging !== null) {
                            move(dragging, index);
                        }
                        endDrag();
                    }}
                    onDragEnd={endDrag}
                    className={cn(
                        'rounded-md',
                        dragging === index && 'opacity-50',
                        over === index && dragging !== index && 'ring-2 ring-primary',
                    )}
                >
                    <InputGroup>
                        <InputGroupAddon align="inline-start">
                            <InputGroupButton
                                size="icon-xs"
                                className="cursor-grab active:cursor-grabbing"
                                aria-label={__('Drag to reorder')}
                                onPointerDown={() => setArmed(index)}
                                onPointerUp={() => dragging === null && setArmed(null)}
                            >
                                <GripVertical />
                            </InputGroupButton>
                        </InputGroupAddon>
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
                </div>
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
