<?php

use Checkpoint\Checks;

return [

    /*
    |--------------------------------------------------------------------------
    | Enabled Checks
    |--------------------------------------------------------------------------
    |
    | Every default check is listed here and enabled by default. Set any
    | entry to `false` to exclude it from `php artisan checkpoint:scan`.
    |
    | Checks not listed in this map fall back to enabled — so when you
    | upgrade Checkpoint and new checks are added, you keep the protection
    | without re-publishing this file.
    |
    */

    'checks' => [
        Checks\ComposerAuditCheck::class => true,
        Checks\NpmAuditCheck::class => true,
        Checks\EnvironmentCheck::class => true,
        Checks\GitIgnoreCheck::class => true,
        Checks\FilePermissionsCheck::class => true,
        Checks\HardcodedSecretsCheck::class => true,
        Checks\SqlInjectionCheck::class => true,
        Checks\MassAssignmentCheck::class => true,
        Checks\XssCheck::class => true,
        Checks\CsrfCheck::class => true,
        Checks\OpenRedirectCheck::class => true,
        Checks\CommandInjectionCheck::class => true,
        Checks\InsecureDeserializationCheck::class => true,
        Checks\DebugFunctionsCheck::class => true,
        Checks\SensitiveExposureCheck::class => true,
        Checks\SsrfCheck::class => true,
        Checks\TlsVerificationCheck::class => true,
        Checks\CorsConfigCheck::class => true,
        Checks\PackageFreshnessCheck::class => true,
        Checks\SuspiciousVendorAutoloadCheck::class => true,
        Checks\SupplyChainToolingCheck::class => true,
        Checks\PathTraversalCheck::class => true,
        Checks\WeakCryptographyCheck::class => true,
        Checks\InsecureRngCheck::class => true,
        Checks\SessionSecurityCheck::class => true,
        Checks\EolVersionCheck::class => true,
    ],

    /*
    |--------------------------------------------------------------------------
    | Package Freshness (Supply Chain)
    |--------------------------------------------------------------------------
    */

    'package_freshness' => [
        'minimum_age_days' => 3,
        'whitelist' => [
            'andreapollastri/checkpoint',
            // 3.0.55 was the security patch for GHSA-m557-wrgg-6rp4 (SSRF via AIA in X.509 validation)
            'phpseclib/phpseclib',
            // 7.12.1 was the security patch for CVE-2026-55568 (silent HTTPS-proxy downgrade)
            'guzzlehttp/guzzle',
            // updated alongside guzzlehttp/guzzle 7.12.1
            'guzzlehttp/psr7',
            // v3.8.1 was the security patch for GHSA-wv76-v8xg-gx83 (quadratic RESP3 set parsing DoS),
            // v3.8.2 for GHSA-wq5p-q267-q2qv (string options called as functions) and
            // GHSA-694h-p8j6-pw4j (TLS settings dropped on discovered nodes),
            // v3.9.0 for GHSA-76pm-m236-89rf (unread replies on persistent connections leaking across requests)
            'predis/predis',
            // v4.2.5 was the security patch for GHSA-mp5c-9gfw-hcpj (untrusted input printed as code),
            // v4.2.7 for GHSA-gf66-crvh-w4mc (incomplete fix in 4.2.5)
            'nette/php-generator',
            // v4.33.2 was the security patch for GHSA-7g7f-p94m-g5hm and GHSA-pq3h-25qj-3r5g
            // (memory exhaustion reading crafted XLSX and ODS files)
            'openspout/openspout',
            // v5.7.6 was the deliberate upgrade target: fixes an MFA access-control
            // gap (panel access wasn't checked before presenting the MFA challenge,
            // v5.7.5) and hashes cached MFA codes by secret instead of secret+code
            // (v5.7.6). Applies to all filament/* subpackages pulled in together.
            'filament/actions',
            'filament/filament',
            'filament/forms',
            'filament/infolists',
            'filament/notifications',
            'filament/query-builder',
            'filament/schemas',
            'filament/spatie-laravel-settings-plugin',
            'filament/spatie-laravel-tags-plugin',
            'filament/support',
            'filament/tables',
            'filament/widgets',
            // direct filament/* dependencies, bumped alongside the filament/*
            // upgrade above (danharrin is a Filament core maintainer)
            'anourvalar/eloquent-serialize',
            'danharrin/livewire-rate-limiting',
            // same guzzle-family pattern as guzzlehttp/guzzle + psr7 above
            'guzzlehttp/promises',
            // ── Core Laravel ecosystem — trusted first-party packages ────────
            'laravel/framework',
            // v4.4.8 was the security patch for GHSA-mhf7-xp6r-6qrc (Authorize
            // bypass via reordered parameter keys and #[Json] execution order),
            // v4.4.14 for GHSA-cj62-77f8-5j8p (remote code execution via paginated components)
            'livewire/livewire',
            // transitive deps of laravel/framework, bumped alongside it. nesbot/carbon 3.17.0 was
            // the security patch for GHSA-5cvh-686p-h46c and GHSA-3hfg-7jjg-93f8 (quadratic parsing DoS)
            'nesbot/carbon',
            'symfony/http-foundation',
            'symfony/http-kernel',
            'symfony/mime',
            // v8.1.15 was the security patch for CVE-2026-149630 ("{exception}" in
            // exception messages logging the whole exception); diff reviewed in Vet
            'symfony/error-handler',
            // v8.1.11 was the security patch for CVE-2026-118517, CVE-2026-118516
            // and GHSA-hwfg-qwvh-2wfx (sanitizer host bypass, route host matching, YAML DoS)
            'symfony/html-sanitizer',
            'symfony/routing',
            'symfony/yaml',
            // v8.1.12 was the security patch for CVE-2026-133751 and CVE-2026-133755
            // (require_tls bypass and STARTTLS reply injection by a man in the middle)
            'symfony/mailer',
            // ── Well-known, widely-audited ecosystem packages ────────────────
            'league/flysystem',
            'vlucas/phpdotenv',
            // 5.7.0 hardens signer/parser handling and deprecates LooseValidAt
            // (tokens without "exp" never expire, CWE-613); diff reviewed in Vet
            'lcobucci/jwt',
            // 1.2.7 only changes docs and build files (CHANGELOG, Makefile, AGENTS.md); diff reviewed in Vet
            'halaxa/json-machine',
            // dev-main 2132469 only bumps postcss in the package's own package.json; diff reviewed in Vet
            'shuvroroy/filament-spatie-laravel-backup',
            // ── Dev tooling — phpstan, rector, pest ──────────────────────────
            'phpstan/phpdoc-parser',
            'pestphp/pest',
            'rector/rector',
            // dev-only, first-party Laravel tool; 1.30.x needed for Blade formatting support
            'laravel/pint',
            // ── Transitive deps of already-trusted packages above ────────────
            // phpunit/phpunit (via pestphp/pest v5) requires these sebastian/* internals
            'sebastian/cli-parser',
            'sebastian/recursion-context',
            // laravel/framework requires league/commonmark
            'league/commonmark',
            // ── Application-specific packages ────────────────────────────────
            // v2.1.1 was the security patch for GHSA-7x3j-cp2v-qfch (PsqlMetaCommandScanner
            // bypass letting a crafted PostgreSQL dump run OS commands); diff reviewed in Vet
            'wnx/laravel-backup-restore',
            // 4.4.1 was the security patch for GHSA-x2qr-f49m-x39g (SQL injection through the
            // operator, aggregation and sort column arguments); required by filament/support,
            // diff reviewed in Vet
            'kirschbaum-development/eloquent-power-joins',
            // 4.0.6 was the security patch for GHSA-gqww-hx7q-rvqm (SMTP command injection) and
            // GHSA-8fc8-4g95-gg3h (quadratic CPU on long labels), 4.0.5 for GHSA-9h5m-6mj8-8r36;
            // required by laravel/framework and symfony/mailer, diff reviewed in Vet
            'egulias/email-validator',
            // 4.1.7 was the security patch for GHSA-hccp-p4jh-xqp3 (quadratic-time DoS in
            // Strings::toAscii() and webalize()); required by nette/schema and
            // nette/php-generator, diff reviewed in Vet
            'nette/utils',
            'dedoc/scramble',
            'stechstudio/filament-impersonate',
            // dev-master dep — always "fresh", false-positive by design
            'sparkison/m3u-parser',
        ],
    ],

    /*
    |--------------------------------------------------------------------------
    | Suspicious Vendor Autoload
    |--------------------------------------------------------------------------
    |
    | All entries below are well-known, widely-used packages whose use of
    | autoload.files is a documented, legitimate pattern (global helpers,
    | polyfills, testing bootstraps). Each was manually verified against
    | its published source before being added here.
    |
    */

    'suspicious_autoload' => [
        'whitelist' => [
            'blade-ui-kit/blade-icons',
            'danharrin/date-format-converter',
            'evenement/evenement',
            'filament/*',
            'halaxa/json-machine',
            'laravel/ai',
            'laravel/prompts',
            'league/csv',
            'livewire/livewire',
            'mockery/mockery',
            'myclabs/deep-copy',
            'nunomaduro/collision',
            'nunomaduro/termwind',
            'pestphp/*',
            'phpseclib/phpseclib',
            'phpstan/phpstan',
            'phpunit/phpunit',
            'pragmarx/google2fa',
            'psy/psysh',
            'ralouphie/getallheaders',
            'react/promise',
            'react/promise-timer',
            'rector/rector',
            'scrivo/highlight.php',
            'sebastian/global-state',
            'sebastian/type',
            'spatie/invade',
            'spatie/laravel-backup',
            'symfony/clock',
            'symfony/string',
            'symfony/translation',
            'symfony/var-dumper',
            'whichbrowser/parser',
        ],
    ],

    /*
    |--------------------------------------------------------------------------
    | Suppressed Findings
    |--------------------------------------------------------------------------
    |
    | Reviewed false positives. Hashes are content-stable — line-number
    | changes will not invalidate them. Each group is annotated with why
    | the finding was accepted.
    |
    */

    'suppressed' => [
        // ── Hardcoded Secrets ────────────────────────────────────────────────
        // LogoProxyController: 1×1 transparent PNG pixel encoded as base64 —
        // not a credential.
        '3d9d85f224d4',

        // ArrIntegration: 'api_key' => 'encrypted' is a Laravel Eloquent cast
        // declaration, not a hardcoded credential.
        'acca5cf068e1',

        // GenerateTranslations: "{PH{$index}}" is a placeholder token template,
        // not a secret.
        '2a3eaf0a6403',

        // DocumentXtreamApiResponses: 'password' => 'test_pass' is example data
        // in the API docs, mirroring the Xtream panel `user_info` shape. Not a
        // credential.
        '81cff0596bab',

        // public/js/saade/filament-laravel-log — published vendor assets that
        // embed tiny base64 PNG sprites inline in CSS. Not credentials.
        'db4f9de8969c',
        '8acec5404912',
        'e02d6a23b5cc',
        'fe0cf67057e4',
        'd136b27937f1',
        '082124c784c4',
        '0faa287bbae6',
        'ee841f8511f7',
        'c37d08a52506',
        'bf81dd0fb63f',

        // PlaylistUrlService::credentialRoute(): 'm3ucredential'.$key.'token'
        // is an inert placeholder swapped for the rawurlencode()d credential
        // after route() runs. Not a secret.
        '233f9c384b05',

        // ── Command Injection ────────────────────────────────────────────────
        // GitInfoService::getFromGitCommands — $basePath is base_path() which
        // resolves to the server's own deployment directory; no user input
        // ever reaches this variable.
        '1581e67a6553',
        'a7ab544d3f1b',
        'fe1b0d7dc7fe',
        // DvrPostProcessorService::hlsConcat — $cmd is built by passing every
        // argument through escapeshellarg(). $ffmpegPath and $outputPath are
        // server-resolved filesystem paths, not user input.
        '2027df1d5791',

        // ── TLS Verification ─────────────────────────────────────────────────
        // MediaServerProxyController + WebDavMediaService — SSL verification is
        // intentionally disabled so users can connect their own media servers
        // that use self-signed certificates. The risk is accepted and scoped to
        // outbound proxy requests, not inbound auth.
        'e50c830f9941',
        '3e36cbbc9b3a',
        '2f9fad8c842b',
        '392caf687b9b',
        '1cf9f415fe0d',

        // ── SQL Injection — validated before interpolation ───────────────────
        // CopyAttributesToPlaylist::applyMatchConditions — $attribute is
        // interpolated into DB::raw only after an in_array() check against the
        // fixed self::MATCHABLE_COLUMNS allowlist; it can never be an arbitrary
        // string. The match values themselves are passed as bound whereIn params.
        '214e51e4e2c9',

        // SimilaritySearchService: $relevanceSql is assembled only from fixed
        // database-driver templates; search terms use escaped ? bindings.
        'b5bc019c1883',
        // EPG: $cases built from DB-sourced IDs, $bindings are integers — no user input.
        'f66f91132e96',

        // SortService: $direction is always 'ASC'|'DESC' (ternary-validated),
        // $lowerOrderByColumn comes from a match() with explicit safe cases,
        // $expression is a hardcoded SQL literal (never user input),
        // $casesSql/$idsSql are built from existing DB primary keys.
        'bea9748233f2',
        '0e160ed2ed17',
        '7217f20c4807',
        'f83f8307ed0c',
        '954fd8ebc4fa',
        '4069afb88fd9',
        'c050395865e0',
        '61ec81c5d5a2',
        '4491af1db976',
        'a88d30c913e5',
        '5726439e4efd',
        '99a951cf951c',
        // SortService release-date methods: same guarantees as above —
        // $expression is a compile-time SQL constant, $direction is ternary-validated.
        'c932feeb0b60',
        'b5574d564fe2',
        '6f371c5d5ce4',
        '088ee165b1ef',
        '1cc4bbb3b1ef',
        'ffb5113f383e',
        '1f05e353e8f7',
        '361a8a8465de',
        '53e3187b2a5f',
        'a215f7e698e0',
        // SortService bulkSortByRatingExpression(): shared helper used by all four
        // bulkSort{GroupChannels,CategorySeries,PlaylistVod,PlaylistSeries}ByRating
        // methods (consolidated from separate near-duplicate methods, same guarantees
        // as the release-date methods above). $table/$whereSql are hardcoded string
        // literals passed only by SortService's own call sites, never user input;
        // $isNullExprByDriver/$valueExprByDriver are compile-time SQL literals keyed
        // by the PDO driver name; $direction is ternary-validated to 'ASC'|'DESC';
        // group/category/playlist ids are passed as bound ? placeholders.
        '17d06f104bc5',
        '03d5bc0d50c7',
        'e9351da168bc',
        '887429bb5f5a',
        'bd47bbeb172a',
        // Same helper renamed to bulkSortByExpression() and given an optional
        // $joinSqlByDriver (plus bound $joinBindings) for the series "most recent
        // activity" sort. The join SQL comes only from seriesRecentActivityExprs(),
        // built from compile-time literals and a hardcoded $episodeScopeSql passed
        // by SortService's own call sites; category/playlist ids and today's date
        // are bound ? placeholders. The last hash is that sort's fallback-driver
        // selectRaw(), which interpolates the same literal expression.
        'e6ca20c46d15',
        'ca85fe8662a8',
        '47a7230258a5',

        // SortService natural-sort rewrite (issue #1369): same guarantees as the
        // original SortService entries above, just on new lines/hashes.
        // $orderByColumn/$fallbackOrderByColumn come from a match() that throws
        // on anything unrecognized; $direction is ternary-validated; $casesSql/
        // $idsSql are built only from integer channel IDs already in the DB;
        // persistSortColumn's $table/$column are always hardcoded literals at
        // its one call site, never attacker-influenced.
        '8065865cc700',
        '197210f042df',
        '05467e06f0a6',
        // bulkSortGroupChannels' mysql/pgsql/sqlite branches: introducing the
        // Postgres integer->text cast fix (naturalSortKeyExpr()) moved
        // $orderByColumn behind a new $sortKeyExpr variable, changing these
        // 3 hashes. Same $orderByColumn/$direction guarantees as above —
        // $sortKeyExpr is just naturalSortKeyExpr($driver, $orderByColumn),
        // where $driver comes from the PDO attribute, not user input.
        '66a1a4c351d7',
        '6b5bb290e977',
        '4c12ed674220',
        // OTA sub-channel numbers (issue #1604): the group sort-by-channel branches
        // gained $tiebreak, a hardcoded SQL literal chosen by `$column === 'channel'`
        // with the same ternary-validated $direction; the recount statements gained
        // a literal `channel_minor = NULL`. Same guarantees as above, new hashes.
        'f8dbb7ab0f2d',
        '74d70cc2f5d5',
        'fcd1c278e168',
        'aa24a598f9c3',

        // Migration 2026_04_06: one-time data migration building a CASE
        // expression from UUIDs generated in the same migration — no user input.
        '93f78b977cb1',

        // RelationManagers (Channels/Vod/Series): $orderByClause from match(),
        // $direction from ternary — both validated before interpolation.
        'fd8590b02566',
        'c81544f92a1b',
        '61bf949946a8',
        'f11e7e7b98b4',
        '7a78b0b1c5a9',
        'efa75f73069a',
        '507b196dbfbd',
        '48dd79fe5852',
        // ChannelsRelationManager (PR #1298): reformatting the ->select() call
        // to add a COALESCE(channel_custom_playlist.sort, channels.sort)
        // pivot-sort column (fixing a Postgres DISTINCT/ORDER BY mismatch)
        // shifted this same $orderByClause DB::raw() onto a new hash. Column
        // identifiers are hardcoded; no user input reaches either DB::raw().
        '05222ff0ad74',

        // EpgApiController: $coalesce is built exclusively from
        // $grammar->wrap('column.name') calls on hardcoded column identifiers.
        // $dedupeSubquery embeds $idList (integer EPG IDs from DB) and
        // $priorityCase (a CASE built from DB-sourced priority values).
        'c5de08c38c25',
        'f30c37727ff6',
        '5d446de55dab',
        'c4299abfeb14',
        'f0d1015e5307',
        '5f74d01b46a4',
        '016e252167db',
        'd9f093c0212a',

        // PlaylistGenerateController: $orderSubquery is a fully hardcoded SQL
        // string with only ? placeholders — no interpolated user input.
        '8a7c4d000066',
        '21366c44e0ab',
        // PR #1344 (custom playlist alias group order) inserted a block above this call,
        // splitting it out of its previous fluent chain into `$query->orderByRaw(...)` on
        // its own line. Same call, same hardcoded-SQL/bound-placeholder guarantee — the
        // finding text changed enough to produce a new hash.
        'f90188eb168b',

        // VodContentSearchTool: $genreExpr comes from jsonExtract() which
        // interpolates a hardcoded column name ('genre') only; $like comes
        // from likeOperator() which returns 'LIKE'|'ILIKE'. The actual user
        // input $genre is bound via the ? placeholder.
        '3489035c968f',
        // Same call, now wrapped in a closure to fix a NULL-group exclusion bug
        // (issue #1733) - finding text changed enough to produce a new hash.
        '498c2c960be3',

        // ChannelController: $sortOrder was unsanitized — now validated to
        // 'ASC'|'DESC' before use. Hashes left here in case pattern still
        // matches post-fix.
        '57e265dc6af9',
        'db463012a7cf',

        // ChannelResource (#1346 title/name/stream_id sort fix): $direction is
        // Filament's table sort direction, validated to 'asc'|'desc' via
        // ternary immediately before interpolation — same guarantee as the
        // ChannelController fix above.
        'f8a660d33460', // title_custom sortable (used on both the `info` and `title_custom` columns)
        '56d4b412ca84', // stream_id_custom sortable
        '40377b7d003c', // name_custom sortable

        // LibraryGrowthChart dashboard widget: $bucket is
        // "CASE WHEN created_at IS NULL OR created_at < ? THEN 'base' ELSE <expr> END"
        // where <expr> is dateExpr('created_at'), one of three compile-time SQL
        // literals chosen by match() on the PDO driver name. 'created_at' is a
        // hardcoded literal; the only runtime value ($start) is passed as a bound
        // ? placeholder. No request/user input reaches the interpolated SQL.
        '4b62ac19b9b5', // channels query (live/vod split)
        '71f612830296', // series + episodes queries (COUNT(*) per bucket)

        // BenchmarkEpgMapping::explainSlowestQueries (epg:benchmark-mapping
        // --explain, a local CLI-only command): prefixes EXPLAIN to SQL captured
        // from the app's own QueryExecuted events, i.e. statements the query
        // builder already compiled with ? placeholders. Their values are passed
        // back as bindings, never interpolated. No request/user input reaches it.
        '785553ec1889',

        // ── XSS — controlled server-side rendering ───────────────────────────
        // regex-tester.blade.php: {!! !!} renders output from a Livewire
        // component method — content is generated server-side, not from raw
        // user input passed through unescaped.
        'c7a86f0573ef',

        // release-logs.blade.php: markdown rendered from GitHub release notes
        // fetched server-side via authenticated API — not user-supplied HTML.
        'ac51fa6935e0',

        // chat-message.blade.php: {!! $assistantHtml !!} renders CommonMark output
        // from LLM assistant messages. Raw HTML is stripped before conversion via
        // ['html_input' => 'strip'], so only CommonMark-generated HTML is emitted.
        'de53226d18d1',

        // resources/views/vendor/mail/html/{layout,message}.blade.php: stock
        // Laravel mail templates (published unchanged apart from styling).
        // $head/$header/$subcopy/$footer are component slots holding HTML the
        // mail components already rendered; the content that reaches them
        // (mail/alert, mail/post_process, mail/smtp_test) is escaped with {{ }}.
        'bab84a53bda7',
        '93f37a90313f',
        '36900666b825',
        '05404b984556',
        '56a903076fc3',

        // ── Environment (local dev / CI) ─────────────────────────────────────
        // APP_DEBUG=true, APP_ENV=local, SESSION_SECURE_COOKIE off — expected
        // in local development. CI uses .env.example which sets production
        // values; these hashes only appear locally.
        '3ff08f5321c5',
        '788146a4921b',
        '3804ebbc7280',
        // APP_URL=http://localhost — placeholder value in .env.example, not a
        // production deployment concern for the scanner.
        '3ded26cb467c',

        // ── File Permissions (dev/Docker) ────────────────────────────────────
        // .env 644 and storage/ 777 are typical in local Docker volume mounts.
        // Production deployments enforce stricter permissions via Dockerfile.
        'ea9340e54ed3',
        'd3fe1df47182',

        // ── CORS — intentional open config ───────────────────────────────────
        // This app is a self-hosted media server where users embed it in their
        // own setups — open CORS is a deliberate design choice, not an oversight.
        'e0c80beac0be',
        '18dbdb6d60a4',
        'c8691fa9f61e',

        // ── Supply Chain Tooling ─────────────────────────────────────────────
        // safe-chain is installed in CI via the security workflow. The PATH
        // check only passes in interactive shell environments.
        '11237ebcced3',
        'ef474f32494e',
        '2e20e774eab1',
        '32cc17ad5d23',

        // ── Mass Assignment ──────────────────────────────────────────────────
        // All models are managed exclusively through Filament form schemas and
        // explicit service-layer assignments — never via fill($request->all()).
        // Mass assignment protection is enforced at the application layer.
        'ae900ed4ff01', // Category
        '0e21e430d6bb', // ViewerWatchProgress
        '2382f9e79deb', // Series
        'a0f9776dceaa', // Season
        '838959be67dd', // Epg
        '798b636d61ce', // Playlist
        'b0ba83883904', // ChannelFailover
        'a8a194b50e0e', // PluginInstallReview
        'bf8869878e33', // StreamProfile
        'fbfb916f5547', // Group
        '56a98330dbe4', // PluginTableRecord
        '7b55b62f7138', // StrmFileMapping
        '2422d7ed421d', // PlaylistProfile
        '0a5981e46fa5', // PlaylistSyncStatusLog
        'db85a614ca42', // ChannelScrubber
        'e17181f0172a', // MediaServerIntegration
        '68fd07ef77c4', // Plugin
        '5fbde68dd72b', // User
        '94734f1b1613', // PlaylistSyncStatus
        '56dcdbe9f9c9', // PlaylistAlias
        'f91acccd06ed', // SyncRun
        'a18527ac22a0', // ChannelScrubberLogChannel
        '805298169308', // NetworkProgramme
        '16134c7df9e7', // EpisodeFailover
        'c4dbb79a7720', // Episode
        '60a00f1a8537', // SourceCategory
        '5737dfd52a07', // Channel
        '1cf8c3844c88', // MergedPlaylist
        'c15cfac7bbc4', // CustomPlaylist
        '79534ef7c908', // PluginRun
        '7b0b2e06dd89', // EpgMap
        '2a8b0fa33913', // EpgChannel
        '7871e9332661', // NetworkContent
        '22b4c7b18ee3', // PostProcess
        '4e486c3ba991', // PostProcessLog
        '50cac2142fc6', // Network
        '5e1da5b313cd', // Job
        'd1a04e0090af', // PlaylistAuth
        'd995a705bf03', // SourceGroup
        '98239a835f70', // ChannelScrubberLog
        '539a89542c6f', // PluginRunLog
        'd3be545f01af', // PlaylistViewer
        '57a9d634f68a', // Asset
        '40cdd2eeb944', // CustomPlaylistPivot
        'ea53a22fdb1d', // PostProcessPivot
        '11d5a0f3298d', // MergedPlaylistPivot
        'a6558982e4e4', // PlaylistAuthPivot
        'b06385c305da', // AedProfile
        'eadad9842f9e', // TvNotification
        '24408d770873', // ViewerFavorite

        // Experimental branch — new models managed via Filament forms,
        // same rationale as all other models above.
        'e2bd9aa629d2', // DvrSetting
        '6d9744816fe0', // DvrRecording
        '6903bd970c3a', // StreamFileSetting
        '2dce3e94d599', // EpgProgramme
        '16a8d1dc6e60', // DvrRecordingRule

        // Arr integration models — managed via Filament form schemas and explicit
        // service-layer assignments. Model::unguard() is called in AppServiceProvider.
        '0f3dc97aaced', // ArrIntegration
        'f19a8a24ad42', // ArrQueueEvent
        '057e992825e3', // PlaylistRequestSetting
        '9a065d722be9', // QueueMonitor

        '0113919ad8de', // EpgMapCandidate

        '885eae8be59c', // Bouquet
        'a1a5cad70005', // BouquetPlaylistAlias

        // ProviderMigrationPlanRow — ephemeral scratch rows for the "Migrate
        // Provider" preview, written only from fixed internal arrays in
        // MigrateProvider/ProviderMigrationPlanner (never from request input).
        // Same Model::unguard() convention as every model above.
        '102808485cb2', // ProviderMigrationPlanRow

        // AIOStreams match profiles - written only through the user-scoped
        // AioStreamsMatchProfileResource form (user_id set server-side on create).
        // Same Model::unguard() convention as every model above.
        '68cc8f0b9b9a', // AioStreamsMatchProfile

        // ── NPM CVE Audit ────────────────────────────────────────────────────
        // GHSA-fc5q-39xc-vjpf (picomatch <= 4.0.7 ReDoS via single-branch
        // repeated extglobs). Dev/build-time only: reached through vite,
        // laravel-vite-plugin and sass's @parcel/watcher, never shipped to
        // production, and glob patterns are never attacker-controlled.
        // No patched picomatch exists yet (fix PRs open upstream as of
        // 2026-11-18). Remove these once a fixed picomatch is released.
        '1aaf6bf7a389', // @parcel/watcher
        'c2a87121a67e', // fdir
        '5b07dfde6c7e', // laravel-vite-plugin
        'c4f94ad19741', // picomatch
        '42d1222d2ac9', // tinyglobby
        'fc09beb30b93', // vite
        '67bfa2e4a2bb', // vite-plugin-full-reload
    ],

    /*
    |--------------------------------------------------------------------------
    | Excluded Scan Paths
    |--------------------------------------------------------------------------
    */

    'exclude_paths' => [
        'data/',
        'db-dumps/',
    ],

];
