# The window

One question per place: **what is in the drive** (sidebar), **what is on the disc** (page), **what it becomes** (bar
under the page). Nothing opens a second window except a log.

- `shell.rs` draws the frame: sidebar, title strip, resize edges, messages.
- `pages/` holds one file per page, and one per part of the disc page: `titles`, `tracks`, `rip_bar`.
- `pages/plugins.rs` draws every plugin's page from its `plugin.toml` (see [plugins](../plugins.md)); no plugin has drawing
  code of its own.
- `commands.rs` lists everything the user can do, once, with its words, icon, shortcut and when it is allowed. Buttons,
  menus and shortcuts all come from there.
- `kit.rs` has the few controls, `theme.rs` the colours. Pages name a colour's job (`accent`, `dim`), never a value.
- `state.rs` knows drives, scans and rips, and nothing about drawing.

`--demo --shot FILE` saves a picture of any page (`--tab`, `--view rips`, `--prefs video`, `--theme`, `--size`).
