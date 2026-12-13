import { Head } from '@inertiajs/react';

import { Filmography } from '@/pages/actor-filmography/Index';
import { type PageProps } from '@/wayfinder/pages';

/** Actor Filmography (`GuestActorFilmography`): the actor's credits the playlist has. */
export default function ActorFilmography({ title, name, person, filmography }: PageProps<'guest/ActorFilmography'>) {
    return (
        <>
            <Head title={title} />
            <Filmography name={name} person={person} filmography={filmography} />
        </>
    );
}
