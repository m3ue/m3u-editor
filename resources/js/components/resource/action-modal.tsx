import { EllipsisVertical } from 'lucide-react';
import { useState, type ReactNode } from 'react';

import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Action } from '@/wayfinder/pages';

import { ActionDialog, runAction } from './action-button';
import { icons } from './icons';
import { type RowSelection } from './selection';

export type ActionSection = { name: string; label: string; actions: Action[] };

/** A `modal()` group's actions under their `section` headings, in order, the loose ones under "Actions". */
export function sectionsOf(actions: Action[]): ActionSection[] {
    const sections: ActionSection[] = [];
    for (const action of actions) {
        const label = action.section ?? 'Actions';
        const section = sections.find((candidate) => candidate.label === label);
        if (section) {
            section.actions.push(action);
        } else {
            sections.push({ name: label, label, actions: [action] });
        }
    }

    return sections;
}

/**
 * Actions in one dialog, a section each (Filament's `ModalActionGroup`). Picking an action swaps
 * the dialog for the action's own; cancelling that comes back here, and running it closes both.
 */
export function ActionModal({
    sections,
    title,
    description,
    trigger,
    urlOf = (action) => action.url,
    keys,
    selection,
    values,
    disabled = [],
    onSuccess,
}: {
    sections: ActionSection[];
    title: string;
    description?: string;
    /** The button that opens it, given the opener. */
    trigger: (open: () => void) => ReactNode;
    /** Where each action goes (a row's own URL, its `{key}` filled in). */
    urlOf?: (action: Action) => string;
    /** A bulk dialog's rows, posted as `keys`. */
    keys?: string[];
    /** Select all's rows instead, posted as `selection`. */
    selection?: RowSelection;
    values?: Record<string, unknown>;
    /** The actions shown but not usable. */
    disabled?: string[];
    onSuccess?: () => void;
}) {
    const [open, setOpen] = useState(false);
    const [running, setRunning] = useState<Action | null>(null);

    const pick = (action: Action) => {
        setOpen(false);
        runAction(action, urlOf(action), () => setRunning(action), keys, onSuccess, selection);
    };

    return (
        <>
            {trigger(() => setOpen(true))}
            <Dialog open={open} onOpenChange={setOpen}>
                <DialogContent scrollBody className="max-h-[calc(100svh-2rem)] sm:max-w-2xl">
                    <DialogHeader>
                        <DialogTitle>{title}</DialogTitle>
                        {description ? (
                            <DialogDescription>{description}</DialogDescription>
                        ) : (
                            <DialogDescription className="sr-only">{title}</DialogDescription>
                        )}
                    </DialogHeader>
                    <div className={cn('grid gap-4', sections.length > 1 && 'sm:grid-cols-2')}>
                        {sections.map((section) => (
                            <section key={section.name} className="grid content-start gap-1.5 rounded-lg border p-3">
                                <h3 className="px-1 text-xs font-medium tracking-wide text-muted-foreground uppercase">{__(section.label)}</h3>
                                {section.actions.map((action) => {
                                    const Icon = action.icon ? icons[action.icon] : null;
                                    const className = cn(
                                        'h-auto min-h-8 justify-start py-1.5 text-left whitespace-normal',
                                        action.variant === 'destructive' && 'text-destructive hover:text-destructive',
                                    );
                                    const content = (
                                        <>
                                            {Icon && <Icon />}
                                            {__(action.label)}
                                        </>
                                    );
                                    const isDisabled = action.disabled || disabled.includes(action.name);

                                    return action.link && !isDisabled ? (
                                        <Button key={action.name} variant="ghost" size="sm" className={className} asChild>
                                            <a href={urlOf(action)} target="_blank" rel="noopener" onClick={() => setOpen(false)}>
                                                {content}
                                            </a>
                                        </Button>
                                    ) : (
                                        <Button
                                            key={action.name}
                                            variant="ghost"
                                            size="sm"
                                            disabled={isDisabled}
                                            className={className}
                                            onClick={() => pick(action)}
                                        >
                                            {content}
                                        </Button>
                                    );
                                })}
                            </section>
                        ))}
                    </div>
                </DialogContent>
            </Dialog>
            {running && (
                <ActionDialog
                    action={running}
                    url={urlOf(running)}
                    keys={keys}
                    selection={selection}
                    values={values}
                    onClose={() => {
                        setRunning(null);
                        setOpen(true);
                    }}
                    onSuccess={() => {
                        setRunning(null);
                        onSuccess?.();
                    }}
                />
            )}
        </>
    );
}

/** A `modal()` action group's button (a row's, or a record page header's) and its dialog. */
export function GroupModal({
    group,
    actions = group.children,
    urlOf,
    values,
    disabled,
    labeled = false,
}: {
    group: Action;
    /** The group's actions offered (a row's), with their own overrides. */
    actions?: Action[];
    urlOf?: (action: Action) => string;
    values?: Record<string, unknown>;
    disabled?: string[];
    /** A button with its label, not an icon. */
    labeled?: boolean;
}) {
    const Trigger = (group.icon && icons[group.icon]) || EllipsisVertical;
    const label = __(group.label);

    return (
        <ActionModal
            sections={sectionsOf(actions)}
            title={label}
            urlOf={urlOf}
            values={values}
            disabled={disabled}
            trigger={(open) =>
                labeled ? (
                    <Button variant="outline" size="sm" disabled={group.disabled} onClick={open}>
                        <Trigger />
                        {label}
                    </Button>
                ) : (
                    <Tooltip>
                        <TooltipTrigger asChild>
                            <Button variant="ghost" size="icon-sm" aria-label={label} onClick={open}>
                                <Trigger />
                            </Button>
                        </TooltipTrigger>
                        <TooltipContent>{label}</TooltipContent>
                    </Tooltip>
                )
            }
        />
    );
}
