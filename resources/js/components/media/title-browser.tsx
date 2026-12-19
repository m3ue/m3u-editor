import { ChevronDown, Film, LoaderCircle, Star, Tv } from 'lucide-react';
import { type ReactNode, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from '@/components/ui/collapsible';
import { Sheet, SheetContent, SheetDescription, SheetTitle } from '@/components/ui/sheet';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';

/**
 * The poster cards, grids and collapsible sections the title browsers share (the AIOStreams
 * catalog and Request Content), so they look alike and change together.
 */
export interface TitleCardProps {
    title: string;
    year?: string | number | null;
    poster?: string | null;
    /** Draws a TV icon and the Series badge rather than the Movie ones. */
    series?: boolean;
    rating?: string | number | null;
    description?: string | null;
    /** More badges, below the type badge (in the library, downloaded). */
    badges?: ReactNode;
    /** A control in the top right corner, such as a selection checkbox. */
    corner?: ReactNode;
    selected?: boolean;
    /** Shows a spinner over the poster while the card's action runs. */
    busy?: boolean;
    disabled?: boolean;
    onOpen: () => void;
}

export function TitleCard({ title, year, poster, series, rating, description, badges, corner, selected, busy, disabled, onOpen }: TitleCardProps) {
    return (
        <div
            role="button"
            tabIndex={0}
            aria-disabled={disabled}
            onClick={() => !disabled && onOpen()}
            onKeyDown={(event) => event.key === 'Enter' && !disabled && onOpen()}
            className={cn(
                'group relative cursor-pointer overflow-hidden rounded-lg bg-muted shadow-sm transition-shadow outline-none hover:shadow-xl focus-visible:ring-2 focus-visible:ring-ring',
                selected && 'ring-4 ring-primary',
                disabled && 'cursor-wait',
            )}
        >
            <div className="relative aspect-[2/3]">
                {corner ? <div className="absolute top-1 right-1 z-10">{corner}</div> : null}
                {poster ? (
                    <img data-placeholder="poster" src={poster} alt={title} className="size-full object-cover" loading="lazy" />
                ) : (
                    <div className="flex size-full items-center justify-center">
                        {series ? <Tv className="size-10 text-muted-foreground" /> : <Film className="size-10 text-muted-foreground" />}
                    </div>
                )}
                <div className="absolute top-2 left-2 flex flex-col items-start gap-1">
                    <span className="rounded bg-black/60 px-1.5 py-0.5 text-xs font-semibold text-white">{series ? __('Series') : __('Movie')}</span>
                    {badges}
                </div>
                {rating ? (
                    <span className="absolute right-2 bottom-2 flex items-center gap-0.5 rounded bg-black/70 px-1.5 py-0.5 text-xs font-semibold text-yellow-400">
                        <Star className="size-3 fill-current" />
                        {rating}
                    </span>
                ) : null}
                <div className="absolute inset-0 flex flex-col justify-end gap-1 bg-gradient-to-t from-black/95 via-black/65 to-black/20 p-3 opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100">
                    <h3 className="line-clamp-2 text-sm leading-tight font-semibold text-white">
                        {title}
                        {year ? <span className="font-normal text-white/60"> ({year})</span> : null}
                    </h3>
                    {description ? <p className="line-clamp-2 text-xs text-white/55">{description}</p> : null}
                </div>
                {busy ? (
                    <div className="absolute inset-0 z-20 flex items-center justify-center bg-black/50">
                        <LoaderCircle className="size-6 animate-spin text-white" />
                    </div>
                ) : null}
            </div>
        </div>
    );
}

/** A badge on a card's poster (in the library, downloaded). */
export function TitleCardBadge({ children }: { children: ReactNode }) {
    return <span className="rounded bg-primary px-1.5 py-0.5 text-xs font-semibold text-primary-foreground">{children}</span>;
}

/** Cards in a responsive grid. */
export function TitleGrid({ children }: { children: ReactNode }) {
    return <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5">{children}</div>;
}

/** A section that collapses, with a count beside its heading (Filament's collapsible section). */
export function TitleSection({ title, icon, count, children }: { title: string; icon: ReactNode; count?: number; children: ReactNode }) {
    const [open, setOpen] = useState(true);
    return (
        <Collapsible open={open} onOpenChange={setOpen} asChild>
            <Card className="gap-3 py-3">
                <CardHeader className="px-4">
                    <CollapsibleTrigger className="flex w-full items-center gap-2 text-left">
                        <span className="text-muted-foreground [&_svg]:size-5">{icon}</span>
                        <CardTitle className="text-base">{title}</CardTitle>
                        {count !== undefined && count > 0 && <Badge variant="secondary">{count}</Badge>}
                        <ChevronDown className={cn('ml-auto size-4 transition-transform', !open && '-rotate-90')} />
                    </CollapsibleTrigger>
                </CardHeader>
                <CollapsibleContent>
                    <CardContent className="px-4">{children}</CardContent>
                </CollapsibleContent>
            </Card>
        </Collapsible>
    );
}

/** What a title's detail sheet shows above its own sections. */
export interface TitleDetail {
    title: string;
    year?: string | number | null;
    description?: string | null;
    poster?: string | null;
    backdrop?: string | null;
    series?: boolean;
    rating?: { value: string | number; source: string } | null;
    /** Lines beside the poster (genres, runtime, director). */
    facts?: ReactNode;
}

/**
 * A title's detail sheet: its backdrop and title, poster, rating and facts, and plot, then the
 * browser's own sections (`children`) and a footer of actions.
 */
export function TitleDetailSheet({
    open,
    onClose,
    loading,
    detail,
    children,
    footer,
}: {
    open: boolean;
    onClose: () => void;
    loading?: boolean;
    detail: TitleDetail | null;
    children?: ReactNode;
    footer?: ReactNode;
}) {
    return (
        <Sheet open={open} onOpenChange={(open) => !open && onClose()}>
            <SheetContent className="w-full gap-0 overflow-hidden p-0 sm:max-w-2xl">
                <SheetTitle className="sr-only">{detail?.title ?? __('Details')}</SheetTitle>
                <SheetDescription className="sr-only">{detail?.description ?? ''}</SheetDescription>
                {loading || !detail ? (
                    <div className="flex flex-1 items-center justify-center">
                        <LoaderCircle className="size-5 animate-spin text-primary" />
                    </div>
                ) : (
                    <>
                        {detail.backdrop ? (
                            <div className="relative h-44 shrink-0 overflow-hidden">
                                <img data-placeholder="none" src={detail.backdrop} alt="" className="size-full object-cover" />
                                <div className="absolute inset-0 bg-gradient-to-t from-gray-900 via-gray-900/60 to-gray-900/10" />
                                <div className="absolute inset-x-0 bottom-0 px-4 pr-12 pb-3">
                                    <h2 className="line-clamp-2 text-base leading-snug font-bold text-white">{detail.title}</h2>
                                    {detail.year ? <span className="text-xs text-white/60">{detail.year}</span> : null}
                                </div>
                            </div>
                        ) : (
                            <div className="shrink-0 border-b px-4 py-3 pr-12">
                                <h2 className="truncate text-base font-semibold">
                                    {detail.title}
                                    {detail.year ? <span className="font-normal text-muted-foreground"> ({detail.year})</span> : null}
                                </h2>
                            </div>
                        )}

                        <div className="flex-1 overflow-y-auto">
                            <div className="flex gap-3 p-4">
                                {detail.poster ? (
                                    <img
                                        data-placeholder="poster"
                                        src={detail.poster}
                                        alt={detail.title}
                                        className="w-24 shrink-0 self-start rounded-md object-cover shadow-lg"
                                    />
                                ) : (
                                    <div className="flex aspect-[2/3] w-24 shrink-0 items-center justify-center self-start rounded-md bg-muted">
                                        {detail.series ? (
                                            <Tv className="size-8 text-muted-foreground" />
                                        ) : (
                                            <Film className="size-8 text-muted-foreground" />
                                        )}
                                    </div>
                                )}
                                <div className="min-w-0 flex-1 space-y-1.5 pt-0.5">
                                    {detail.rating ? (
                                        <div className="flex items-center gap-1.5">
                                            <Star className="size-4 shrink-0 fill-yellow-400 text-yellow-400" />
                                            <span className="text-sm font-bold">{detail.rating.value}</span>
                                            <span className="text-xs font-semibold tracking-wide text-muted-foreground uppercase">
                                                {detail.rating.source}
                                            </span>
                                        </div>
                                    ) : null}
                                    {detail.facts}
                                </div>
                            </div>

                            {detail.description ? (
                                <p className="-mt-1 px-4 pb-4 text-sm leading-relaxed text-muted-foreground">{detail.description}</p>
                            ) : null}

                            {children ? <div className="space-y-4 px-4 pb-4">{children}</div> : null}
                        </div>

                        {footer ? <div className="shrink-0 border-t bg-muted/40 px-4 py-3">{footer}</div> : null}
                    </>
                )}
            </SheetContent>
        </Sheet>
    );
}
