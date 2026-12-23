### Added

- **Redesigned main window with slim activity rail & hero search bar (#77):**
  - **38 px left activity rail:** Moved Search, Bookmarks, File Type Filter, Preview toggle, Export, Query Syntax Help, and Options onto a slim vertical rail with monochrome vector SVG icons, giving the search bar 100% of the top row.
  - **Hero search bar & removable filter pills:** Inline search-option toggles (`Aa` Match Case, `ab` Whole Word, `.*` Regex, `/` Match Path) tucked inside the search field, plus a removable active filter pills row (`path`, `size`, `ext`, `dm`, type preset) that collapses to 0 px when no filters are active.
  - **Custom virtualized results table & file-type icons:** Crisp KDE Breeze / Libadwaita aligned rows with monochrome file-type SVG icons, match highlighting in Name & Path, and a purposeful zero-results state with one-click **Clear search**.
  - **Resizable preview pane & quick-action header:** Draggable 5 px split-pane divider (persisted in preferences, double-click to reset) and quick-action preview header buttons (**Open**, **Reveal in folder**, **Copy path**, **Properties**).

### Changed

- **Modular Slint UI, semantic `Theme` tokens & SVG icon set (#76):** Split `toge-slint/ui/main.slint` into focused `.slint` modules (`theme.slint`, `types.slint`, `components.slint`, `dialogs.slint`, `options.slint`, `results.slint`, `search.slint`, `main.slint`), introduced a unified WCAG >= 4.5:1 Light & Dark semantic `Theme` palette, and replaced Unicode glyphs with 25 monochrome vector SVG icons.
