import { ImageIcon, Search, Upload } from 'lucide-react';
import { useEffect, useState } from 'react';
import { toast } from 'sonner';

import { search as searchRoute, upload as uploadRoute } from '@/actions/app/http/handlers/ui/resource/asset_picker';
import { FileUpload } from '@/components/file-upload';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Field, FieldError, FieldLabel } from '@/components/ui/field';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from '@/components/ui/input-group';
import { Spinner } from '@/components/ui/spinner';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { xsrfToken } from '@/lib/http';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type AssetPicker as AssetPickerDefinition } from '@/wayfinder/pages';

type Asset = { name: string; url: string; thumbnail: string };

/**
 * A media URL field's Upload and Browse Library buttons (`Field::asset_picker`, Filament's
 * `AssetPickerAction`): an image uploaded into the asset library, or one picked from it, whose
 * URL fills the field.
 */
export function AssetPicker({ picker, onPick }: { picker: AssetPickerDefinition; onPick: (url: string) => void }) {
    const [open, setOpen] = useState<'upload' | 'browse' | null>(null);
    const close = () => setOpen(null);
    return (
        <>
            <PickerButton label="Upload" icon={<Upload />} onClick={() => setOpen('upload')} />
            <PickerButton label="Browse Library" icon={<ImageIcon />} onClick={() => setOpen('browse')} />
            <Dialog open={open === 'upload'} onOpenChange={(next) => !next && close()}>
                {open === 'upload' && <UploadDialog accept={picker.accept} onClose={close} onPick={onPick} />}
            </Dialog>
            <Dialog open={open === 'browse'} onOpenChange={(next) => !next && close()}>
                {open === 'browse' && <BrowseDialog onClose={close} onPick={onPick} />}
            </Dialog>
        </>
    );
}

function PickerButton({ label, icon, onClick }: { label: string; icon: React.ReactNode; onClick: () => void }) {
    return (
        <Tooltip>
            <TooltipTrigger asChild>
                <InputGroupButton size="icon-xs" aria-label={__(label)} onClick={onClick}>
                    {icon}
                </InputGroupButton>
            </TooltipTrigger>
            <TooltipContent>{__(label)}</TooltipContent>
        </Tooltip>
    );
}

/** Upload: the picked image posted to the library, its URL into the field. */
function UploadDialog({ accept, onClose, onPick }: { accept: string[]; onClose: () => void; onPick: (url: string) => void }) {
    const [file, setFile] = useState<File | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [saving, setSaving] = useState(false);

    // Buttons rather than a form: the dialog sits inside the record's form, which a submit would reach
    const submit = async () => {
        if (!file) {
            setError(__('The :attribute field is required.').replace(':attribute', __('Logo image')));
            return;
        }
        setSaving(true);
        try {
            const body = new FormData();
            body.append('logo_file', file);
            const response = await fetch(uploadRoute.url(), {
                method: 'POST',
                body,
                credentials: 'same-origin',
                headers: { Accept: 'application/json', 'X-Requested-With': 'XMLHttpRequest', 'X-XSRF-TOKEN': xsrfToken() },
            });
            const answer = await response.json().catch(() => ({}));
            if (response.status === 422) {
                setError((answer.errors?.logo_file ?? [answer.message])[0] ?? null);
                return;
            }
            if (!response.ok) {
                toast.error(__('Something went wrong.'));
                return;
            }
            onPick((answer as { url: string }).url);
            onClose();
        } finally {
            setSaving(false);
        }
    };

    return (
        <DialogContent>
            <DialogHeader>
                <DialogTitle>{__('Upload')}</DialogTitle>
            </DialogHeader>
            <Field data-invalid={error ? true : undefined}>
                <FieldLabel>
                    {__('Logo image')}
                    <span className="text-destructive">*</span>
                </FieldLabel>
                <FileUpload
                    accept={accept}
                    required
                    value={file}
                    onChange={(picked) => {
                        setFile(picked);
                        setError(null);
                    }}
                />
                {error && <FieldError>{error}</FieldError>}
            </Field>
            <DialogFooter>
                <Button type="button" variant="outline" onClick={onClose}>
                    {__('Cancel')}
                </Button>
                <Button type="button" disabled={saving} onClick={submit}>
                    {saving && <Spinner />}
                    {__('Submit')}
                </Button>
            </DialogFooter>
        </DialogContent>
    );
}

/** Browse Library: the library's images as tiles, searched by name, the picked one's URL into the field. */
function BrowseDialog({ onClose, onPick }: { onClose: () => void; onPick: (url: string) => void }) {
    const [search, setSearch] = useState('');
    const [assets, setAssets] = useState<Asset[] | null>(null);
    const [picked, setPicked] = useState<string | null>(null);

    // A short pause after typing, so each letter isn't a request
    useEffect(() => {
        const controller = new AbortController();
        const timer = window.setTimeout(() => {
            fetch(searchRoute.url({ query: { search } }), {
                headers: { Accept: 'application/json' },
                credentials: 'same-origin',
                signal: controller.signal,
            })
                .then((response) => (response.ok ? response.json() : []))
                .then((found: Asset[]) => setAssets(found))
                .catch(() => undefined);
        }, 250);
        return () => {
            window.clearTimeout(timer);
            controller.abort();
        };
    }, [search]);

    return (
        <DialogContent className="sm:max-w-2xl">
            <DialogHeader>
                <DialogTitle>{__('Browse Library')}</DialogTitle>
            </DialogHeader>
            <InputGroup>
                <InputGroupAddon>
                    <Search />
                </InputGroupAddon>
                <InputGroupInput
                    value={search}
                    placeholder={__('Search by filename...')}
                    aria-label={__('Select image')}
                    onChange={(event) => setSearch(event.target.value)}
                />
            </InputGroup>
            <div className="max-h-96 min-h-40 overflow-y-auto">
                {assets === null ? (
                    <div className="flex justify-center py-10">
                        <Spinner />
                    </div>
                ) : assets.length === 0 ? (
                    <p className="py-10 text-center text-sm text-muted-foreground">{__('No images found.')}</p>
                ) : (
                    <div role="listbox" aria-label={__('Select image')} className="grid grid-cols-3 gap-2 p-1 sm:grid-cols-4">
                        {assets.map((asset) => {
                            const selected = picked === asset.url;
                            return (
                                <button
                                    key={asset.url}
                                    type="button"
                                    role="option"
                                    aria-selected={selected}
                                    title={asset.name}
                                    onClick={() => setPicked(asset.url)}
                                    onDoubleClick={() => {
                                        onPick(asset.url);
                                        onClose();
                                    }}
                                    className={cn(
                                        'group grid gap-1.5 rounded-lg border p-1.5 text-left transition-colors hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none',
                                        selected && 'border-primary ring-2 ring-primary',
                                    )}
                                >
                                    <span className="flex aspect-square items-center justify-center overflow-hidden rounded-md bg-muted">
                                        <img src={asset.thumbnail} alt="" loading="lazy" className="size-full object-contain" />
                                    </span>
                                    <span className="truncate text-xs text-muted-foreground group-aria-selected:text-foreground">{asset.name}</span>
                                </button>
                            );
                        })}
                    </div>
                )}
            </div>
            <DialogFooter>
                <Button type="button" variant="outline" onClick={onClose}>
                    {__('Cancel')}
                </Button>
                <Button
                    type="button"
                    disabled={!picked}
                    onClick={() => {
                        if (picked) {
                            onPick(picked);
                        }
                        onClose();
                    }}
                >
                    {__('Use this image')}
                </Button>
            </DialogFooter>
        </DialogContent>
    );
}
