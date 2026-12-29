# Changelog

## 0.5.0 - 2026-12-29

- File uploads: attach files to a chat and let the assistant read them with `read_attachment` (text, code, PDF, Word, Excel, CSV). Attachments in hidden or off-the-record chats are not saved to history.
- Shell-hang fix: `run_shell` has a hard timeout (default 120 s, max 900 s) that stops the whole process tree, detached background launches are handled, and a watchdog recovers stalled tool calls.
- Task-complete laser show: when a task finishes successfully while the app is minimized, the companion celebrates with a "TASK COMPLETE" caption and bouncing cyan/red laser beams play across the screen. Settings: Full screen / Pet only / Off (Off is silent), plus a Test laser show button and right-click menu entry. Windows uses a native click-through layered overlay drawn on the CPU. Linux X11 with a compositing manager and macOS use a transparent, click-through overlay window. On Linux with native Wayland or X11 without a compositor, the laser show falls back to Pet only. On all platforms, if the overlay cannot be created or made click-through, Barycenter falls back to Pet only.
- Multiple tool calls per step (up to 8), with independent read-only calls run in parallel and approvals kept for actions.
- New `batch` tool (up to 20 calls as one step), `get_batch_output`, and `run_shell` `commands: [...]`.
- Auto-continue long tasks past the step limit while progress continues (up to 5 auto-continues or 2 hours), with the pause reason shown on the Resume card. Toggle in settings, on by default.
- Finished runs close automatically, and stale waiting runs are superseded when a new message is sent.
- Repeat-loop detection: repeated identical successful calls get a nudge, then a pause with a reason, and block auto-continue. Saved progress notes are de-duplicated.

## 0.4.1

- Fixed Linux/macOS companion layout and animations to match the Windows renderer.
