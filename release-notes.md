### Added

- **Theme setting (`System` / `Light` / `Dark`) (#62):** Added **Appearance → Theme** in `OptionsWindow` → General, persisted in `slint-ui.toml`, applied live across all open windows (`AppWindow`, `OptionsWindow`, `AboutWindow`, `AccessWindow`), and automatically re-rendering syntax-highlighted code/text previews while preserving the user's Wrap toggle.
- **Hotkeys & XDG `GlobalShortcuts` portal v2 improvements (#63):**
  - Track authoritative desktop-granted `trigger_description` values from `BindShortcuts`, `ListShortcuts`, and `ShortcutsChanged`, handle session `Closed` signals, reuse active portal sessions when bindings are unchanged, support portal v2 **Configure in Desktop…** (`ConfigureShortcuts`), and enforce bounded portal request timeouts.
  - Added punctuation & navigation key support (`,`, `.`, `/`, `;`, `-`, `=`, `[`, `]`, `Backspace`, `Left`, `Right`), default shortcuts for **Open options** (`Ctrl+,`) and **Toggle preview pane** (`Alt+P`), modifier guardrails for global and typing-active shortcuts, grouped **In-app** / **Systemwide** sections with **Reset defaults**, copyable compositor fallback commands, and live-synced context-menu shortcut hints.

### Changed

- **Optimized `inotify` performance & smooth `fanotify` transition (#61):** Seeded `inotify` watches from the existing index (skipping a redundant full filesystem walk), added `inotify` watch-count headroom warnings (>80% of `max_user_watches`), surfaced one-click `inotify` → `fanotify` upgrades in Options, replaced the Options toolbar label with a crisp vector settings gear icon, and guarded against startup/reconciliation races and symlink-ancestor watch leaks.
- **Config cleanup (#63):** Removed the unused `[keyboard]` section from `toge-core` (`toge-slint` uses `shortcuts.conf`), while keeping backward-compatible parsing that silently ignores legacy `[keyboard]` sections in existing `config.toml` files.
