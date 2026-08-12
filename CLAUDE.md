# Sprite Studio

@AGENTS.md

Short version for agents:

- Drive this tool through the **headless CLI**, not the GUI — the desktop app needs
  Tauri IPC and cannot be automated.
  `sprite-maker generate --workspace <DIR> --prompt <TEXT>`
- `--print-prompt` is a **dry run**: it composes the prompt and launches nothing.
  Use it for tests, CI, and any inspection.
- Running `generate` for real **starts an autonomous agent** that writes files and
  executes `python3` in the workspace. Use a disposable workspace.
- On Windows there is **no OS-enforced sandbox**. See the security section in
  `AGENTS.md` before pointing this at anything you care about.
- `codex` must resolve on the PATH of the launching shell; it is cached per
  process, so a restart is required after fixing PATH.
