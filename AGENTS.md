# M3U Editor

The app is in `rust-worker/` (Laravel for Rust, with an Inertia, React and shadcn/ui frontend). Read `rust-worker/AGENTS.md` for its layout, commands and conventions, and `docs/local-development.md` to run and test it.

This folder holds what the app reads besides its own code (`.env`, `lang/*.json`, `public/`, `storage/`, `config/dev.php`), the container (`Dockerfile`, `start-container`, `docker/`), the compose files, `tools/` and `docs/`.

- PRs target `dev`.
- No em or en dashes anywhere. Use American English, and call the product "M3U Editor".
- New user-facing strings go in every `lang/*.json`; then run `m3ue-worker lang:merge-conflicts` (from `rust-worker/`, `target/fastdev/m3ue-worker lang:merge-conflicts`).
