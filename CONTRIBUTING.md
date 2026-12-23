# Contributing to Barycenter

Thanks for helping improve Barycenter. This is a free, open-source community project. Please keep contributions generic: no personal names, private hosts, API keys, chat logs, or machine-specific paths.

## Local development

Requirements:

- Rust stable
- Tauri v2 system libraries for your OS
- Node.js for `node --check`

```bash
cargo install tauri-cli --locked
cd src-tauri
cargo tauri dev
```

The UI is static HTML/CSS/JS in `ui/`. There is no separate frontend build step.

## Testing

From the repository root:

```bash
node --check ui/app.js
node --check ui/pet.js
```

From `src-tauri/`:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Please run these before opening a pull request.

## Submitting a skill

Skills are Markdown files with YAML-style frontmatter. See [community-skills/README.md](community-skills/README.md) for the format.

1. Add your skill under `community-skills/` using a short kebab-case filename.
2. Keep the file under 16 KB.
3. Use generic instructions and public tool names only.
4. Open a pull request that describes when the skill should trigger.

You can also create a skill in the app from **Agent Hub → Skills**, then copy the Markdown into `community-skills/` for review.

## Reporting bugs

Use **Personality & Models → Community & Feedback → Report a Bug**, or open a GitHub issue with the bug report template.

Include:

- OS and app version
- Provider type (`ollama`, `openai_api`, or `custom_openai`)
- Steps to reproduce
- What you expected and what happened

Do **not** paste API keys, tokens, chat transcripts, usernames, file paths, IP addresses, or email addresses. If you need logs, use **Copy Sanitized Diagnostics** and review the text before sharing.

## Feature requests

Use **Request a Feature** in Settings, or open an issue with the feature request template. Describe the problem, the proposed behavior, and any alternatives you considered.

## Pull requests

- Keep changes focused
- Add or update tests for Rust behavior
- Do not commit secrets, local config, or `barycenter-ui.log`
- Match the existing public provider and privacy model: local-first, no telemetry
