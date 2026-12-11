import { Layers } from 'lucide-react';
import { useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type Action } from '@/wayfinder/pages';

import { ActionDialog, runAction } from './action-button';
import { icons } from './icons';

/**
 * A table's bulk actions in one dialog, a section per action group (Filament's
 * `BulkModalActionGroup`). Picking an action swaps the dialog for the action's own; cancelling
 * that comes back here, and running it closes both.
 */
export function BulkActions({
    actions,
    keys,
    onSuccess,
}: {
    actions: Action[];
    /** The selected rows, posted as `keys`. */
    keys: string[];
    /** After an action succeeds (the selection clears). */
    onSuccess: () => void;
}) {
    const [open, setOpen] = useState(false);
    const [running, setRunning] = useState<Action | null>(null);

    // The groups as sections, then the loose actions as one more
    const loose = actions.filter((action) => action.children.length === 0);
    const sections = [
        ...actions.filter((action) => action.children.length > 0).map((group) => ({ name: group.name, label: group.label, actions: group.children })),
        ...(loose.length > 0 ? [{ name: '_actions', label: 'Actions', actions: loose }] : []),
    ];

    const pick = (action: Action) => {
        setOpen(false);
        runAction(action, action.url, () => setRunning(action), keys, onSuccess);
    };

    return (
        <>
            <Button variant="outline" size="sm" onClick={() => setOpen(true)}>
                <Layers />
                {__('Bulk actions')}
                <Badge variant="secondary" className="h-5 min-w-5 px-1.5 tabular-nums">
                    {keys.length.toLocaleString()}
                </Badge>
            </Button>
            <Dialog open={open} onOpenChange={setOpen}>
                <DialogContent className="max-h-[calc(100svh-2rem)] overflow-y-auto sm:max-w-2xl">
                    <DialogHeader>
                        <DialogTitle>{__('Bulk actions')}</DialogTitle>
                        <DialogDescription>{__(':count selected', { count: keys.length })}</DialogDescription>
                    </DialogHeader>
                    <div className={cn('grid gap-4', sections.length > 1 && 'sm:grid-cols-2')}>
                        {sections.map((section) => (
                            <section key={section.name} className="grid content-start gap-1.5 rounded-lg border p-3">
                                <h3 className="px-1 text-xs font-medium tracking-wide text-muted-foreground uppercase">{__(section.label)}</h3>
                                {section.actions.map((action) => {
                                    const Icon = action.icon ? icons[action.icon] : null;
                                    return (
                                        <Button
                                            key={action.name}
                                            variant="ghost"
                                            size="sm"
                                            disabled={action.disabled}
                                            className={cn(
                                                'h-auto min-h-8 justify-start py-1.5 text-left whitespace-normal',
                                                action.variant === 'destructive' && 'text-destructive hover:text-destructive',
                                            )}
                                            onClick={() => pick(action)}
                                        >
                                            {Icon && <Icon />}
                                            {__(action.label)}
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
                    url={running.url}
                    keys={keys}
                    onClose={() => {
                        setRunning(null);
                        setOpen(true);
                    }}
                    onSuccess={() => {
                        setRunning(null);
                        onSuccess();
                    }}
                />
            )}
        </>
    );
}
