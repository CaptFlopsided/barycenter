# Community skills

Anyone can contribute a skill to Barycenter by opening a pull request that adds a Markdown file in this folder.

Barycenter loads skills from the local app data `skills/` directory. Starter skills ship with the app. Files here are community examples and proposed additions for review.

## Format

Use a short kebab-case filename such as `focus-timer.md`. Keep each file under 16 KB.

```markdown
---
name: focus-timer
description: One-line summary of what the skill does
triggers: [focus timer, start a focus block]
---

# Focus Timer

1. Confirm the requested duration.
2. Tell the user the timer has started.
3. Keep the reply short.
```

Frontmatter fields:

- `name`: skill id, usually matching the filename
- `description`: short summary shown in Agent Hub
- `triggers`: comma-separated phrases that should activate the skill

The body is Markdown instructions Barycenter follows when the skill matches.

## Rules

- Keep skills generic. Do not include personal names, private hosts, credentials, or machine-specific paths.
- Prefer read-only tools unless the skill clearly needs a mutating action. Mutating tools still require Approve / Deny.
- Do not instruct the model to exfiltrate chats, keys, or local files.
- One skill per file.

## How to submit

1. Add your `.md` file in `community-skills/`.
2. Run `cargo test` and `cargo clippy --all-targets -- -D warnings` from `src-tauri/`.
3. Open a pull request that explains the triggers and a sample prompt.

See [CONTRIBUTING.md](../CONTRIBUTING.md) for the full contributor setup.
