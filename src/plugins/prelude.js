// The API a plugin's script gets: `ctx` (passed to runAction and runHook), `console`, and the
// result shapes. Everything reaches M3U Editor through the one host function, `__host`.
(() => {
    const host = globalThis.__host;
    delete globalThis.__host;

    const call = (op, args) => {
        const answer = JSON.parse(host(op, JSON.stringify(args ?? {})));
        if (answer.error !== undefined) {
            throw new Error(answer.error);
        }
        return answer.ok;
    };

    class PluginCancelled extends Error {
        constructor() {
            super('The run was cancelled.');
            this.name = 'PluginCancelled';
        }
    }

    const text = (value) => (typeof value === 'string' ? value : JSON.stringify(value));
    const logger = (level) => (message, context) => call('log', { level, message: text(message), context: context ?? null });

    const response = (answer) => ({
        ...answer,
        json() {
            return JSON.parse(answer.body);
        },
    });
    const request = (options) => response(call('http', options));

    globalThis.console = {
        log: (...parts) => logger('info')(parts.map(text).join(' ')),
        info: (...parts) => logger('info')(parts.map(text).join(' ')),
        warn: (...parts) => logger('warning')(parts.map(text).join(' ')),
        error: (...parts) => logger('error')(parts.map(text).join(' ')),
        debug: (...parts) => logger('debug')(parts.map(text).join(' ')),
    };

    globalThis.__makeContext = (info) =>
        Object.freeze({
            plugin: Object.freeze(info.plugin),
            settings: Object.freeze(info.settings ?? {}),
            dryRun: info.dryRun === true,
            trigger: info.trigger,
            hook: info.hook ?? null,
            user: info.user ? Object.freeze(info.user) : null,

            log: logger('info'),
            info: logger('info'),
            warning: logger('warning'),
            error: logger('error'),
            debug: logger('debug'),

            /** Reports progress (0 to 100) and a message; stops the run if it was cancelled. */
            heartbeat(progress, message) {
                const options = typeof progress === 'object' && progress !== null ? progress : { progress, message };
                if (call('heartbeat', options).cancelled) {
                    throw new PluginCancelled();
                }
            },
            isCancelled: () => call('cancelled', {}),

            success: (summary, data) => ({ success: true, summary: String(summary ?? ''), data: data ?? {} }),
            failure: (summary, data) => ({ success: false, summary: String(summary ?? ''), data: data ?? {} }),

            http: Object.freeze({
                request,
                get: (url, options = {}) => request({ ...options, method: 'GET', url }),
                delete: (url, options = {}) => request({ ...options, method: 'DELETE', url }),
                post: (url, body, options = {}) =>
                    request({ ...options, method: 'POST', url, ...(typeof body === 'string' ? { body } : { json: body ?? null }) }),
                put: (url, body, options = {}) =>
                    request({ ...options, method: 'PUT', url, ...(typeof body === 'string' ? { body } : { json: body ?? null }) }),
                patch: (url, body, options = {}) =>
                    request({ ...options, method: 'PATCH', url, ...(typeof body === 'string' ? { body } : { json: body ?? null }) }),
            }),

            state: Object.freeze({
                /** One JSON document per plugin and run owner. Revision zero means no saved state. */
                read: () => call('state.read', {}),
                /** A stale revision fails. A dry run validates without advancing the revision. */
                replace: (revision, value) => call('state.replace', { revision, value }),
            }),

            /** Entries by key for the run's user, each kept for `ttl` seconds (or until deleted). */
            store: Object.freeze({
                get: (key) => call('store.get', { keys: [key] })[key] ?? null,
                getMany: (keys) => call('store.get', { keys }),
                set: (key, value, options = {}) => call('store.set', { entries: { [key]: value ?? null }, ttl: options.ttl ?? null }),
                setMany: (entries, options = {}) => call('store.set', { entries, ttl: options.ttl ?? null }),
                delete: (keys) => call('store.delete', { keys: [].concat(keys) }),
            }),

            /** Names one running run of the plugin holds at a time, given back when it ends. */
            locks: Object.freeze({
                acquire: (name) => call('locks.acquire', { name }),
                release: (name) => call('locks.release', { name }),
            }),

            /** The plugin's own files, under storage's plugin-data/<plugin id> folder. */
            files: Object.freeze({
                read: (name) => call('files.read', { name }),
                write: (name, contents) => call('files.write', { name, contents: text(contents) }),
                delete: (name) => call('files.delete', { name }),
                readJson(name) {
                    const contents = call('files.read', { name });
                    if (contents === null) {
                        return null;
                    }
                    try {
                        return JSON.parse(contents);
                    } catch {
                        return null;
                    }
                },
            }),

            playlists: Object.freeze({
                list: () => call('playlists.list', {}),
                /** One playlist's merge settings, and whether it's `syncing` or `scrubbing`. */
                get: (id) => call('playlists.get', { id }),
            }),
            customPlaylists: Object.freeze({ list: () => call('customPlaylists.list', {}) }),
            mergedPlaylists: Object.freeze({ list: () => call('mergedPlaylists.list', {}) }),
            groups: Object.freeze({ list: (filter = {}) => call('groups.list', filter) }),
            streamProfiles: Object.freeze({ list: () => call('streamProfiles.list', {}) }),

            channels: Object.freeze({
                /** Page by after_id. Both reads accept health and failovers in with.
                 * With live_policy, 'holds' adds held_by_this_plugin for the calling user. */
                list: (filter = {}) => call('channels.list', filter),
                get: (id, options = {}) => call('channels.get', { ...options, id }),
                update: (id, fields) => call('channels.update', { id, fields }),
                /** Apply a previewed live service only if its inputs still match. */
                planLive: (selection) => call('channels.planLive', { selection }),
                applyLive: (selection, revision) => call('channels.applyLive', { selection, revision }),
                updateMany: (rows) => call('channels.updateMany', { rows }),
                /** The channels this plugin made (marked with its id in their info). */
                listOwned: () => call('channels.listOwned', {}),
                create: (fields) => call('channels.create', fields),
                updateOwned: (id, fields) => call('channels.updateOwned', { id, fields }),
                deleteOwned: (ids) => call('channels.deleteOwned', { ids }),
            }),

            /** The user's guides. A page of one's channels by `after_id`. */
            epgs: Object.freeze({
                list: () => call('epgs.list', {}),
                channels: (epgId, options = {}) => call('epgs.channels', { ...options, epg_id: epgId }),
                /** A page of `{ id, hash, programme }` by `after_id`, up to 500. */
                programmes: (epgId, options = {}) => call('epgs.programmes', { ...options, epg_id: epgId }),
                /** Up to 500 `{ id, hash, changes }`, all made or none (`stale` once one changed). */
                updateProgrammes: (epgId, patches) => call('epgs.updateProgrammes', { epg_id: epgId, patches }),
            }),

            /** The plugin's own EPG (one per user), its channels and its XMLTV file. */
            epg: Object.freeze({
                ensure: (name) => call('epg.ensure', { name }),
                upsertChannel: (channel) => call('epg.upsertChannel', channel),
                deleteChannel: (id) => call('epg.deleteChannel', { id }),
                writeXmltv: (xml, counts = {}) => call('epg.writeXmltv', { xml: text(xml), ...counts }),
                delete: () => call('epg.delete', {}),
            }),

            /** The editor's own jobs. Each answers `{ queued, busy, dry_run }` and runs later. */
            jobs: Object.freeze({
                epgMaps: (playlistId) => call('jobs.epgMaps', { playlist_id: playlistId }),
                runEpgMap: (mapId) => call('jobs.runEpgMap', { map_id: mapId }),
                scrubbers: (playlistId) => call('jobs.scrubbers', { playlist_id: playlistId }),
                runScrubber: (scrubberId) => call('jobs.runScrubber', { scrubber_id: scrubberId }),
                /** Up to 30 explicitly selected live channels, serialized per playlist. */
                probeLive: (playlistId, ids) => call('jobs.probeLive', { playlist_id: playlistId, ids }),
            }),

            /** TMDB with the editor's key: `{ ok, status, data }`. */
            tmdb: Object.freeze({
                info: () => call('tmdb.info', {}),
                get: (path, query = {}) => call('tmdb.get', { path, query }),
            }),

            /** yt-dlp's metadata for a YouTube URL, or null when it couldn't say. */
            youtube: Object.freeze({
                metadata: (url, options = {}) => call('youtube.metadata', { ...options, url }),
            }),
        });

    // A plugin returns ctx.success()/ctx.failure(), an object of that shape, a string (a
    // success's summary) or nothing.
    globalThis.__normalizeResult = (value) => {
        if (value === undefined || value === null) {
            return JSON.stringify({ success: true, summary: 'Done.', data: {} });
        }
        if (typeof value === 'string') {
            return JSON.stringify({ success: true, summary: value, data: {} });
        }
        return JSON.stringify({
            success: value.success !== false,
            summary: String(value.summary ?? value.message ?? ''),
            data: value.data ?? {},
            status: value.status,
        });
    };

    globalThis.__isCancelled = (error) => error instanceof PluginCancelled;
})();
