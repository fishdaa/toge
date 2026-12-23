### Changed

- **Sidebar Options window, polished dialogs & status bar (#80):**
  - **Left-sidebar Options navigation:** Replaced the top tab bar with a 164 px icon-and-label sidebar (`General`, `Folders`, `Shortcuts`, `Diagnostics`), structured setting cards, and an upgraded Live File Updates watcher status pill.
  - **Live health dot & shortcut hints in the status bar:** Added a color-coded index/watcher health indicator dot and dynamic keycap hints reflecting the user's configured shortcuts (automatically hidden on narrow windows or when a notice is active).
  - **Dialog & contrast polish:** Aligned `Properties`, `Batch Rename`, `About`, and `Access` windows with the semantic `Theme` hierarchy, retuned Light status colors to >= 4.58:1 contrast, and fixed Options watcher status reset on daemon disconnect and health dot recovery after brief restarts.
