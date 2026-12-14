import { Head } from '@inertiajs/react';

import { EpgViewer } from '@/components/epg-viewer';
import { HeaderActions } from '@/components/resource/action-button';
import { CopyButton } from '@/components/resource/form-field';
import { icons } from '@/components/resource/icons';
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { PageHeader } from '@/layouts/app-layout';
import { __ } from '@/lib/i18n';
import { type PageProps } from '@/wayfinder/pages';

/** A read-only value with a copy button. */
function CopyField({ label, value, secret = false }: { label: string; value: string; secret?: boolean }) {
    return (
        <div className="grid gap-1.5">
            <Label>{label}</Label>
            <div className="flex items-center gap-1">
                <Input readOnly value={value} type={secret ? 'password' : 'text'} className="font-mono text-xs privacy-sensitive" />
                <CopyButton text={value} />
            </div>
        </div>
    );
}

/** A playlist's view page (Sources, Merged and Custom Playlists, and Aliases, which have no counts): its counts, links, Xtream API login and guide. */
export default function Show({ title, actions, stats, links, xtream, viewer }: PageProps<'playlists/Show'>) {
    return (
        <>
            <Head title={title} />
            <PageHeader title={title} actions={<HeaderActions actions={actions} />} />
            <div className="grid gap-4 p-4">
                <Tabs defaultValue={stats.length > 0 ? 'details' : 'links'}>
                    <TabsList className="self-center">
                        {stats.length > 0 && <TabsTrigger value="details">{__('Details')}</TabsTrigger>}
                        <TabsTrigger value="links">{__('Links')}</TabsTrigger>
                        {xtream && <TabsTrigger value="xtream">{__('Xtream API')}</TabsTrigger>}
                    </TabsList>
                    <TabsContent value="details">
                        <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
                            {stats.map((stat) => {
                                const Icon = icons[stat.icon];
                                return (
                                    <Card key={stat.label}>
                                        <CardHeader>
                                            <CardDescription>{stat.label}</CardDescription>
                                            <CardTitle className="text-3xl tabular-nums">{Number(stat.value).toLocaleString()}</CardTitle>
                                            <CardDescription className="flex items-center gap-2">
                                                <Icon className="size-4" />
                                                {stat.description}
                                            </CardDescription>
                                        </CardHeader>
                                    </Card>
                                );
                            })}
                        </div>
                    </TabsContent>
                    <TabsContent value="links">
                        <Card>
                            <CardContent className="grid gap-4 md:grid-cols-2">
                                {links.map((link) => (
                                    <CopyField key={link.label} label={link.label} value={link.url} />
                                ))}
                            </CardContent>
                        </Card>
                    </TabsContent>
                    {xtream && (
                        <TabsContent value="xtream">
                            <Card>
                                <CardContent className="grid gap-4 md:grid-cols-3">
                                    <CopyField label={__('URL')} value={xtream.url} />
                                    <CopyField label={__('Username')} value={xtream.username} />
                                    <CopyField label={__('Password')} value={xtream.password} secret />
                                </CardContent>
                            </Card>
                        </TabsContent>
                    )}
                </Tabs>
                <EpgViewer viewer={viewer} />
            </div>
        </>
    );
}
