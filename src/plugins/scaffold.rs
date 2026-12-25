//! A new plugin's starter files (`PluginScaffoldService`), for Create Plugin: a manifest and a
//! script that run as they are, a README of what the plugin may use, and, when picked, a GitHub
//! workflow that publishes releases the editor can install and notes for AI coding tools.

use std::io::Write;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::manifest::{API_VERSION, HOOKS, PERMISSIONS};

/// The capabilities a new plugin may pick. A schedule adds `scheduled`.
pub const CAPABILITIES: &[(&str, &str)] = &[
    ("channel_processor", "Reads or changes channels"),
    ("epg_processor", "Reads or changes EPG data and mapping"),
    ("epg_cache_enrichment", "Adds to the programmes in the user's guides"),
    ("stream_analysis", "Checks streams and their health"),
];

/// The permissions its other choices add by themselves, or that this host doesn't have.
const IMPLIED: &[&str] = &["queue_jobs", "hook_subscriptions", "scheduled_runs"];
const UNSUPPORTED: &[&str] = &["schema_manage", "api_endpoints"];

/// The permissions a new plugin may pick, with what each allows.
pub fn permissions() -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    PERMISSIONS
        .iter()
        .filter(|(name, _)| !IMPLIED.contains(name) && !UNSUPPORTED.contains(name))
}

/// What the new plugin is.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Blueprint {
    pub id: String,
    pub name: String,
    pub description: String,
    /// `owner/repo`, where its updates come from.
    pub repository: Option<String>,
    pub capabilities: Vec<String>,
    pub hooks: Vec<String>,
    pub permissions: Vec<String>,
    /// The cron its scheduled action starts with.
    pub schedule: Option<String>,
    pub release_workflow: bool,
    pub ai_notes: bool,
}

/// Calls a permission opens, as the README and the AI notes list them.
const CALLS: &[(&str, &[&str])] = &[
    (
        "db_read",
        &[
            "ctx.playlists.list()",
            "ctx.playlists.get(id)",
            "ctx.channels.list({ playlist_id, after_id, limit })",
            "ctx.channels.get(id)",
            "ctx.groups.list({ playlist_id })",
            "ctx.customPlaylists.list()",
            "ctx.mergedPlaylists.list()",
            "ctx.streamProfiles.list()",
            "ctx.epgs.list()",
            "ctx.epgs.channels(epgId, { after_id, limit })",
            "ctx.epgs.programmes(epgId, { after_id, limit, channel_ids })",
        ],
    ),
    (
        "db_write",
        &[
            "ctx.channels.update(id, fields)",
            "ctx.channels.updateMany(rows)",
            "ctx.epgs.updateProgrammes(epgId, [{ id, hash, changes }])",
            "ctx.channels.create(fields)",
            "ctx.epg.ensure(name)",
        ],
    ),
    (
        "plugin_state",
        &[
            "ctx.state.read()",
            "ctx.state.replace(revision, value)",
            "ctx.store.get(key)",
            "ctx.store.set(key, value, { ttl })",
            "ctx.store.getMany(keys)",
            "ctx.store.setMany(entries, { ttl })",
            "ctx.store.delete(keys)",
        ],
    ),
    ("filesystem_read", &["ctx.files.read(name)", "ctx.files.readJson(name)"]),
    (
        "filesystem_write",
        &["ctx.files.write(name, contents)", "ctx.files.delete(name)"],
    ),
    (
        "network_egress",
        &["ctx.http.get(url, options)", "ctx.http.post(url, body, options)"],
    ),
    (
        "playlist_jobs",
        &[
            "ctx.jobs.epgMaps(playlistId)",
            "ctx.jobs.runEpgMap(mapId)",
            "ctx.jobs.scrubbers(playlistId)",
            "ctx.jobs.runScrubber(scrubberId)",
            "ctx.jobs.probeLive(playlistId, channelIds)",
        ],
    ),
    ("tmdb", &["ctx.tmdb.info()", "ctx.tmdb.get('/search/movie', { query })"]),
    ("yt_dlp", &["ctx.youtube.metadata(url)"]),
];

impl Blueprint {
    /// The picked permissions with those its hooks and schedule need, in the manifest's order.
    fn all_permissions(&self) -> Vec<&'static str> {
        let needs = |name: &str| match name {
            "queue_jobs" => true,
            "hook_subscriptions" => !self.hooks.is_empty(),
            "scheduled_runs" => self.schedule.is_some(),
            // The editor's own jobs take reading, writing and requests too
            "db_read" | "db_write" | "network_egress" => self
                .permissions
                .iter()
                .any(|held| held == name || held == "playlist_jobs"),
            _ => self.permissions.iter().any(|held| held == name),
        };
        PERMISSIONS
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| !UNSUPPORTED.contains(name) && needs(name))
            .collect()
    }

    /// The files by path, in the order to read them.
    pub fn files(&self) -> Vec<(String, String)> {
        let mut files = vec![
            ("plugin.json".to_owned(), self.manifest()),
            ("plugin.js".to_owned(), self.script()),
            ("README.md".to_owned(), self.readme()),
        ];
        if self.release_workflow {
            files.push((".github/workflows/release.yml".to_owned(), self.workflow()));
        }
        if self.ai_notes {
            files.push(("AGENTS.md".to_owned(), self.ai_guide()));
        }
        files
    }

    /// The files as a zip the editor installs, under a folder of the plugin's id.
    pub fn zip(&self) -> laravel::Result<Vec<u8>> {
        let failed = |error: zip::result::ZipError| laravel::Error::msg(error.to_string());
        let mut buffer = std::io::Cursor::new(Vec::new());
        let mut zip = zip::ZipWriter::new(&mut buffer);
        for (path, contents) in self.files() {
            zip.start_file(
                format!("{}/{path}", self.id),
                zip::write::SimpleFileOptions::default().unix_permissions(0o644),
            )
            .map_err(failed)?;
            zip.write_all(contents.as_bytes())?;
        }
        zip.finish().map_err(failed)?;
        Ok(buffer.into_inner())
    }

    fn manifest(&self) -> String {
        let mut capabilities = self.capabilities.clone();
        let mut actions = vec![json!({"id": "health_check", "label": "Health Check"})];
        let mut settings = Vec::new();
        let mut schedules = Vec::new();
        if let Some(cron) = &self.schedule {
            capabilities.push("scheduled".to_owned());
            actions.push(json!({"id": "scheduled_run", "label": "Run Now"}));
            settings.push(json!({
                "id": "schedule_enabled", "label": "Run on a schedule", "type": "boolean", "default": false,
            }));
            settings.push(json!({"id": "schedule_cron", "label": "Schedule", "type": "cron", "default": cron}));
            schedules.push(json!({
                "action": "scheduled_run", "enabled_setting": "schedule_enabled", "cron_setting": "schedule_cron",
            }));
        }
        let mut fields = vec![
            ("id", json!(self.id)),
            ("name", json!(self.name)),
            ("version", json!("0.1.0")),
            ("api_version", json!(API_VERSION)),
            ("description", json!(self.description)),
            ("entrypoint", json!("plugin.js")),
        ];
        if let Some(repository) = &self.repository {
            fields.push(("repository", json!(repository)));
        }
        fields.extend([
            ("capabilities", json!(capabilities)),
            ("hooks", json!(self.hooks)),
            ("permissions", json!(self.all_permissions())),
            ("settings", json!(settings)),
            ("actions", json!(actions)),
        ]);
        if !schedules.is_empty() {
            fields.push(("schedules", json!(schedules)));
        }
        // In reading order, which a JSON object here doesn't keep
        let lines: Vec<String> = fields
            .iter()
            .map(|(key, value)| {
                let pretty = serde_json::to_string_pretty(value).unwrap_or_default();
                format!("  \"{key}\": {}", pretty.replace('\n', "\n  "))
            })
            .collect();
        format!("{{\n{}\n}}\n", lines.join(",\n"))
    }

    fn script(&self) -> String {
        let health = if self.all_permissions().contains(&"db_read") {
            "    const playlists = ctx.playlists.list();\n    return ctx.success(`Ready, with ${playlists.length} playlist(s).`);"
        } else {
            "    return ctx.success('Ready.');"
        };
        let mut script = format!(
            "// Runs in M3U Editor. Everything the plugin can reach is on `ctx` (see README.md).\n\n\
             /** Runs one of the manifest's actions. `input` holds the values of its fields. */\n\
             export function runAction(action, input, ctx) {{\n    switch (action) {{\n        \
             case 'health_check':\n            return healthCheck(ctx);\n{scheduled}        \
             default:\n            return ctx.failure(`Unknown action [${{action}}].`);\n    }}\n}}\n\n",
            scheduled = if self.schedule.is_some() {
                "        case 'scheduled_run':\n            return scheduledRun(ctx);\n"
            } else {
                ""
            },
        );
        if !self.hooks.is_empty() {
            script.push_str(
                "/** Runs for each hook the manifest lists. While `ctx.dryRun` is on, writes are only checked. */\n\
                 export function runHook(hook, payload, ctx) {\n    switch (hook) {\n",
            );
            for hook in &self.hooks {
                let when = HOOKS
                    .iter()
                    .find(|(name, _)| name == hook)
                    .map_or("", |(_, description)| *description);
                script.push_str(&format!(
                    "        // {when}\n        case '{hook}':\n            ctx.info('{hook}', payload);\n            return ctx.success('Handled {hook}.');\n"
                ));
            }
            script.push_str(
                "        default:\n            return ctx.success(`Nothing to do for [${hook}].`);\n    }\n}\n\n",
            );
        }
        script.push_str(&format!("function healthCheck(ctx) {{\n{health}\n}}\n"));
        if self.schedule.is_some() {
            script.push_str(
                "\nfunction scheduledRun(ctx) {\n    // Never two of these at once\n    if (!ctx.locks.acquire('scheduled_run')) {\n        return ctx.success('Already running.');\n    }\n    ctx.heartbeat(0, 'Starting');\n    return ctx.success('Done.');\n}\n",
            );
        }
        script
    }

    /// The `ctx` calls the plugin's permissions open.
    fn calls(&self) -> String {
        let permissions = self.all_permissions();
        let mut lines = vec![
            "- Always: `ctx.settings`, `ctx.log(message, context)`, `ctx.heartbeat(progress, message)`, `ctx.locks.acquire(name)`, `ctx.success(summary, data)`, `ctx.failure(summary, data)`".to_owned(),
        ];
        for (permission, calls) in CALLS {
            if permissions.contains(permission) {
                lines.push(format!("- `{permission}`: `{}`", calls.join("`, `")));
            }
        }
        lines.join("\n")
    }

    fn readme(&self) -> String {
        let release = if self.release_workflow {
            format!(
                "\n## Releasing\n\n1. Raise `version` in `plugin.json` and commit it.\n2. Push a tag of the same version: `git tag v0.1.0 && git push origin v0.1.0`.\n\nThe workflow in `.github/workflows/release.yml` publishes `{id}-v0.1.0.zip` with its checksum. M3U Editor installs it from **Plugins > Installs** with your repository's `owner/repo`, and offers newer releases as updates.\n",
                id = self.id
            )
        } else {
            String::new()
        };
        format!(
            "# {name}\n\n{description}\n\nA plugin for [M3U Editor](https://github.com/m3ue/m3u-editor), for plugin API {API_VERSION}.\n\n\
             ## Trying it\n\n1. In M3U Editor, open **Plugins > Installs** and upload the zip.\n2. Review what it may do, then install it.\n3. Enable it and run **Health Check**.\n\n\
             ## Files\n\n- `plugin.json`: what the plugin is, asks for and adds.\n- `plugin.js`: its code, one file with no imports.\n\n\
             ## What it can use\n\nEach call needs the permission it's listed under in `plugin.json`:\n\n{calls}\n{release}",
            name = self.name,
            description = self.description,
            calls = self.calls(),
        )
    }

    fn workflow(&self) -> String {
        // The plugin's id is lowercase letters, digits, `-` and `_`, so it's safe in a script
        format!(
            r#"name: Release

on:
  push:
    tags: ['v*']

permissions:
  contents: write

jobs:
  release:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Check the tag matches plugin.json
        run: test "v$(jq -r .version plugin.json)" = "$GITHUB_REF_NAME"
      - name: Package
        run: |
          zip -r "{id}-$GITHUB_REF_NAME.zip" . -x '.git/*' '.github/*'
          sha256sum "{id}-$GITHUB_REF_NAME.zip" > "{id}-$GITHUB_REF_NAME.zip.sha256"
      - name: Publish
        env:
          GH_TOKEN: ${{{{ github.token }}}}
        run: |
          gh release create "$GITHUB_REF_NAME" --generate-notes \
            "{id}-$GITHUB_REF_NAME.zip" "{id}-$GITHUB_REF_NAME.zip.sha256"
"#,
            id = self.id
        )
    }

    fn ai_guide(&self) -> String {
        format!(
            "# {name}\n\nAn M3U Editor plugin: JavaScript run by the editor on QuickJS, for plugin API {API_VERSION}.\n\n\
             ## Rules\n\n\
             - `plugin.js` is one ES module exporting `runAction(action, input, ctx)`{hooks}. It can't import other files or packages, and has no `fetch`, timers, Node or browser APIs.\n\
             - Every `ctx` call is synchronous and throws an `Error` when it fails. Don't use `await`.\n\
             - Return `ctx.success(summary, data)` or `ctx.failure(summary, data)`.\n\
             - A call needs its permission in `plugin.json`. Ask for no more than the code uses.\n\
             - Page through long lists with `after_id` (the last row's `id`) instead of reading everything at once.\n\
             - Call `ctx.heartbeat(progress, message)` in long loops: it shows progress and stops a cancelled run. A run may take 30 minutes.\n\
             - A new action, setting, hook or schedule goes in `plugin.json` first.\n\
             - Raise `version` in `plugin.json` with each release.\n\n\
             ## Calls this plugin may make\n\n{calls}\n\n\
             The full reference is on the M3U Editor docs site, under Extensions > Developing Plugins.\n",
            name = self.name,
            hooks = if self.hooks.is_empty() {
                ""
            } else {
                " and `runHook(hook, payload, ctx)`"
            },
            calls = self.calls(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn checked(blueprint: &Blueprint) -> super::super::manifest::Checked {
        let folder = tempfile::tempdir().unwrap();
        for (path, contents) in blueprint.files() {
            let path = folder.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        super::super::manifest::check(folder.path())
    }

    #[test]
    fn every_choice_makes_a_valid_manifest() {
        let plain = Blueprint {
            id: "my-plugin".into(),
            name: "My \"Plugin\"".into(),
            ..Blueprint::default()
        };
        assert_eq!(checked(&plain).errors, Vec::<String>::new());

        let full = Blueprint {
            description: "Line one\nLine two".into(),
            repository: Some("owner/repo".into()),
            capabilities: CAPABILITIES.iter().map(|(name, _)| (*name).to_owned()).collect(),
            hooks: HOOKS.iter().map(|(name, _)| (*name).to_owned()).collect(),
            permissions: permissions().map(|(name, _)| (*name).to_owned()).collect(),
            schedule: Some("0 3 * * *".into()),
            release_workflow: true,
            ai_notes: true,
            ..plain
        };
        let checked = checked(&full);
        assert_eq!(checked.errors, Vec::<String>::new());
        assert_eq!(checked.data["repository"], Value::from("owner/repo"));
        assert_eq!(full.files().len(), 5);
    }

    #[test]
    fn the_calls_name_real_permissions() {
        for (permission, _) in CALLS {
            assert!(PERMISSIONS.iter().any(|(name, _)| name == permission), "{permission}");
        }
    }
}
