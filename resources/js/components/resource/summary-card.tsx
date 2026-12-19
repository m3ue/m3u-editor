import { ExternalLink } from 'lucide-react';

import { tones } from '@/components/resource/data-table';
import { CopyButton } from '@/components/resource/form-field';
import { icons } from '@/components/resource/icons';
import { Badge } from '@/components/ui/badge';
import { InputGroup, InputGroupAddon, InputGroupInput } from '@/components/ui/input-group';
import { Separator } from '@/components/ui/separator';
import { __ } from '@/lib/i18n';
import { cn } from '@/lib/utils';
import { type SummaryChip, type SummaryFact } from '@/wayfinder/pages';

interface SummaryCardProps {
    image: string | null;
    eyebrow: string | null;
    chips: SummaryChip[];
    body: string | null;
    facts: SummaryFact[];
    copy: SummaryFact | null;
}

/** A title at a glance: its still, where it sits, its chips, its text, then the finer details. */
export function SummaryCard({ image, eyebrow, chips, body, facts, copy }: SummaryCardProps) {
    return (
        <div className="grid gap-5">
            {image && (
                <div className="relative overflow-hidden rounded-xl border bg-muted">
                    <img data-placeholder="episode" src={image} alt="" loading="lazy" className="aspect-video w-full object-cover" />
                    {eyebrow && (
                        <div className="absolute inset-x-0 bottom-0 bg-gradient-to-t from-black/80 via-black/40 to-transparent px-4 pt-10 pb-3">
                            <p className="text-xs font-medium tracking-wide text-white/90 uppercase">{eyebrow}</p>
                        </div>
                    )}
                </div>
            )}
            {!image && eyebrow && <p className="text-xs font-medium tracking-wide text-muted-foreground uppercase">{eyebrow}</p>}

            {chips.length > 0 && (
                <div className="flex flex-wrap gap-2">
                    {chips.map((chip) => {
                        const Icon = chip.icon ? icons[chip.icon] : null;
                        return (
                            <Badge
                                key={chip.label}
                                variant="secondary"
                                className={cn('gap-1.5 rounded-full px-2.5 py-1 font-normal', chip.tone && tones[chip.tone])}
                            >
                                {Icon && <Icon className="size-3.5" />}
                                {chip.label}
                            </Badge>
                        );
                    })}
                </div>
            )}

            {body && <p className="text-sm leading-relaxed text-muted-foreground">{body}</p>}

            {(facts.length > 0 || copy) && <Separator />}

            {facts.length > 0 && (
                <dl className="grid grid-cols-2 gap-x-6 gap-y-3 sm:grid-cols-3">
                    {facts.map((fact) => (
                        <div key={fact.label} className="grid gap-0.5">
                            <dt className="text-xs text-muted-foreground">{__(fact.label)}</dt>
                            <dd className="text-sm font-medium">
                                {fact.url ? (
                                    <a
                                        href={fact.url}
                                        target="_blank"
                                        rel="noreferrer"
                                        className="inline-flex items-center gap-1 underline-offset-4 hover:underline"
                                    >
                                        {fact.value}
                                        <ExternalLink className="size-3 text-muted-foreground" />
                                    </a>
                                ) : (
                                    fact.value
                                )}
                            </dd>
                        </div>
                    ))}
                </dl>
            )}

            {copy && (
                <div className="grid gap-1.5">
                    <span className="text-xs text-muted-foreground">{__(copy.label)}</span>
                    <InputGroup>
                        <InputGroupInput readOnly value={copy.value} className="privacy-sensitive font-mono text-xs" />
                        <InputGroupAddon align="inline-end">
                            <CopyButton text={copy.value} />
                        </InputGroupAddon>
                    </InputGroup>
                </div>
            )}
        </div>
    );
}
