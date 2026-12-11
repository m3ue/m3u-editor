import GroupsIndex from '@/pages/groups/Index';
import { type PageProps } from '@/wayfinder/pages';

export default function Index(props: PageProps<'vod-groups/Index'>) {
    return <GroupsIndex {...props} title="VOD Groups" />;
}
