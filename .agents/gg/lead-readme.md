# boatparty lead overlay

Project-specific rules that supplement `~/.agents/gg/lead-readme.md`. Where they conflict, this file wins for boatparty.

## Presets

- Implementation agents default to the `astra` preset when the user names no model. This replaces the global `coder` default for implementers and fixers in this repo. Research, planning and review presets are unchanged. (User decision, 2026-11-26.)

## Naming

- Never push branches named after other projects or clients that request work (for example `maharshi`). Name branches and worktrees after the boatparty change itself, such as `gg/sandbox-lifecycle`. (User decision, 2026-12-01.)

## Release messages

- After each release the lead upgrades the shared install (`~/.local/bin/boatparty`) and replaces the global skill (`~/.gg/.agents/skills/boatparty/SKILL.md`) itself. Release messages to other projects' agents must say both are already done, and must not tell them to run the installer or `boatparty skill`. (User decision, 2026-12-01.)
