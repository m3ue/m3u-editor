# Security Policy

M3U Editor holds provider logins, playlists, guide data, and watch history, and often runs reachable from the internet. We take security reports seriously and treat them as our top priority.

## Reporting a vulnerability

**Please don't report security problems in public issues, discussions, or public Discord channels.**

Report them privately through GitHub:

1. Go to the [Security tab](https://github.com/m3ue/m3u-editor/security) of this repository.
2. Click **Report a vulnerability**.
3. Fill in the form. Only the maintainers can see it.

Or send a direct message to **shparkison** on [Discord](https://discord.gg/rS3abJ5dz7). Please don't post it in a channel, even to ask who to talk to.

Please include:

- what the problem is and what an attacker could do with it,
- the version you tested (shown under **Tools → System Health**) and how you run it (Docker all-in-one, separate proxy, etc.),
- steps to reproduce on the latest release, or a working proof of concept,
- whether it needs a logged-in user, and if so what permissions.

Please send one report per underlying cause. If the same mistake shows up in several places, list them together in one report rather than opening one for each.

If the problem is in M3U Proxy (including the proxy embedded in M3U Editor), you can report it here or on the [M3U Proxy repository](https://github.com/m3ue/m3u-proxy/security).

## What happens next

- We read every report, and reply to the ones that are in scope and that we can reproduce, usually within a week.
- We decide how severe a problem is, how it's fixed, and whether reports are handled together. We may close a report that's out of scope, a duplicate, or already fixed without a detailed reply.
- Serious problems get a fix and a release as quickly as we can, usually within days, not weeks.
- Once a fixed release is out, we publish a [GitHub security advisory](https://github.com/m3ue/m3u-editor/security/advisories) and explain what to update and why in the release notes and on the [blog](https://m3ue.sparkison.dev/blog).
- We'll credit you in the advisory, unless you'd rather we didn't.

Please give us a reasonable chance to release a fix before you disclose the problem publicly.

## Supported versions

Security fixes go into the next release. We don't backport fixes to older versions, so please keep up to date.

| Version | Supported |
| ------- | --------- |
| Latest release | ✅ |
| Older releases | ❌ |

## Who is trusted with what

M3U Editor is built around these roles, and a vulnerability is something that lets one of them do more than this:

- **The operator**, who runs the server and sets its environment variables, is fully trusted.
- **Administrators** are fully trusted. They can install plugins, run post-processing scripts, restore backups, and reach servers on the local network, all by design.
- **Other users** may only reach their own data and the features an administrator has given them.
- **Guests** (playlist logins, aliases, and devices) may only reach what their playlist serves, and only change what belongs to them.
- **Anyone with no login** may only reach the sign-in pages and what is public by design (see below).
- **Content from providers, guides, and media servers** isn't trusted. It must not be able to run scripts, reach files, or act as a user.

## Scope

In scope:

- M3U Editor itself, including its web app, APIs, and generated playlist, EPG, and Xtream endpoints
- the official Docker images, including the bundled M3U Proxy, PostgreSQL, Redis, and nginx configuration
- the official first-party plugins

Examples of what we treat as a vulnerability:

- a user or guest reading or changing something that belongs to someone else, or that their login isn't given
- signing in, or getting past two-factor authentication, without the right credentials
- someone who isn't an administrator running commands, reading or writing files on the server, or making it send requests to private addresses that an administrator hasn't allowed
- a script running on M3U Editor's own address from content someone else controls
- provider logins, tokens, or passwords shown to someone who shouldn't see them

Out of scope:

- anything that needs an administrator account or access to the server
- setups that ignore the documented security steps, such as a missing or weak proxy token, or that run in local development mode
- vulnerabilities in your IPTV provider, media server, or other third-party services
- third-party plugins, which should be reported to their authors
- denial of service, including flooding requests, very large files, and using up a provider's or guide service's limits
- output from a scanner or an AI tool that hasn't been checked against a running copy of the latest release
- missing headers, version numbers, outdated dependencies, and other hardening suggestions, without a way to exploit them in M3U Editor
- problems that need the victim's device, browser, or network to be compromised already

These work as intended, and aren't vulnerabilities:

- **Playlist, guide, and HDHomeRun addresses are secrets.** Players can't sign in, so anyone who has one of these addresses can open it. Share them the way you would a password. Assigning a Playlist Auth adds a login to the playlist's address, but its guide's stays open.
- **Signed links work without a login**, for the one file or stream they were made for.
- **The logo proxy is public**, as is the logo repository once an administrator turns it on. Both only serve images.
- **Provider logins appear in the original stream addresses** when a playlist doesn't use the proxy, because the player connects to the provider directly.

If you've found something that isn't listed here and you can show what an attacker gains from it, please report it.
