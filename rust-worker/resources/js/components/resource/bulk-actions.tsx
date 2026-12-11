import { Layers } from 'lucide-react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { __ } from '@/lib/i18n';
import { type Action } from '@/wayfinder/pages';

import { ActionModal } from './action-modal';

/**
 * A table's bulk actions in one dialog, a section per action group (Filament's
 * `BulkModalActionGroup`).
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
    // The groups as sections, then the loose actions as one more
    const loose = actions.filter((action) => action.children.length === 0);
    const sections = [
        ...actions.filter((action) => action.children.length > 0).map((group) => ({ name: group.name, label: group.label, actions: group.children })),
        ...(loose.length > 0 ? [{ name: '_actions', label: 'Actions', actions: loose }] : []),
    ];

    return (
        <ActionModal
            sections={sections}
            title={__('Bulk actions')}
            description={__(':count selected', { count: keys.length })}
            keys={keys}
            onSuccess={onSuccess}
            trigger={(open) => (
                <Button variant="outline" size="sm" onClick={open}>
                    <Layers />
                    {__('Bulk actions')}
                    <Badge variant="secondary" className="h-5 min-w-5 px-1.5 tabular-nums">
                        {keys.length.toLocaleString()}
                    </Badge>
                </Button>
            )}
        />
    );
}
