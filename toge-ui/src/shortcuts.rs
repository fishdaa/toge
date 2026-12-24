//! Configurable application shortcuts. Window shortcuts are handled by the
//! desktop portal; focused-window shortcuts are matched from Slint key events.
use slint::platform::Key;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy)]
pub struct Definition {
    pub id: &'static str,
    pub label: &'static str,
    pub default: &'static str,
    pub global: bool,
}

pub const DEFINITIONS: &[Definition] = &[
    Definition {
        id: "focus-search",
        label: "Focus search",
        default: "Ctrl+L",
        global: false,
    },
    Definition {
        id: "advanced-search",
        label: "Advanced search",
        default: "Ctrl+Shift+F",
        global: false,
    },
    Definition {
        id: "new-window",
        label: "New window",
        default: "Ctrl+N",
        global: false,
    },
    Definition {
        id: "open-options",
        label: "Open options",
        default: "Ctrl+,",
        global: false,
    },
    Definition {
        id: "toggle-preview",
        label: "Toggle preview pane",
        default: "Alt+P",
        global: false,
    },
    Definition {
        id: "history-previous",
        label: "Previous search",
        default: "Alt+Up",
        global: false,
    },
    Definition {
        id: "history-next",
        label: "Next search",
        default: "Alt+Down",
        global: false,
    },
    Definition {
        id: "open",
        label: "Open result",
        default: "Return",
        global: false,
    },
    Definition {
        id: "copy",
        label: "Copy file",
        default: "Ctrl+C",
        global: false,
    },
    Definition {
        id: "copy-path",
        label: "Copy path",
        default: "Ctrl+Shift+C",
        global: false,
    },
    Definition {
        id: "cut",
        label: "Cut file",
        default: "Ctrl+X",
        global: false,
    },
    Definition {
        id: "rename",
        label: "Rename",
        default: "F2",
        global: false,
    },
    Definition {
        id: "properties",
        label: "Properties",
        default: "Alt+Return",
        global: false,
    },
    Definition {
        id: "delete",
        label: "Move to Trash",
        default: "Delete",
        global: false,
    },
    Definition {
        id: "delete-permanently",
        label: "Delete permanently",
        default: "Shift+Delete",
        global: false,
    },
    Definition {
        id: "up",
        label: "Previous result",
        default: "Up",
        global: false,
    },
    Definition {
        id: "down",
        label: "Next result",
        default: "Down",
        global: false,
    },
    Definition {
        id: "home",
        label: "First result",
        default: "Home",
        global: false,
    },
    Definition {
        id: "end",
        label: "Last result",
        default: "End",
        global: false,
    },
    Definition {
        id: "page-up",
        label: "Previous page",
        default: "PageUp",
        global: false,
    },
    Definition {
        id: "page-down",
        label: "Next page",
        default: "PageDown",
        global: false,
    },
    Definition {
        id: "toggle-window",
        label: "Toggle window",
        default: "",
        global: true,
    },
    Definition {
        id: "show-window",
        label: "Show window",
        default: "",
        global: true,
    },
    Definition {
        id: "hide-window",
        label: "Hide window",
        default: "",
        global: true,
    },
    Definition {
        id: "global-new-window",
        label: "New window",
        default: "",
        global: true,
    },
];

/// Actions that work from anywhere in the window, including the search field.
const WINDOW_WIDE: &[&str] = &[
    "focus-search",
    "advanced-search",
    "new-window",
    "open-options",
    "toggle-preview",
    "history-previous",
    "history-next",
    "properties",
];

/// Punctuation keys: character, spelled-out name, XKB keysym name used by the
/// desktop portal, and the character typed with Shift on a US layout.
const PUNCTUATION: &[(char, &str, &str, char)] = &[
    (',', "comma", "comma", '<'),
    ('.', "period", "period", '>'),
    ('/', "slash", "slash", '?'),
    (';', "semicolon", "semicolon", ':'),
    ('-', "minus", "minus", '_'),
    ('=', "equal", "equal", '+'),
    ('[', "bracketleft", "bracketleft", '{'),
    (']', "bracketright", "bracketright", '}'),
];

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    control: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    key: String,
}

impl Chord {
    pub fn parse(input: &str) -> Option<Self> {
        let mut chord = Self {
            control: false,
            alt: false,
            shift: false,
            meta: false,
            key: String::new(),
        };
        for piece in input.split('+') {
            match piece.trim().to_ascii_lowercase().as_str() {
                "ctrl" | "control" if !chord.control => chord.control = true,
                "alt" if !chord.alt => chord.alt = true,
                "shift" if !chord.shift => chord.shift = true,
                "meta" | "super" if !chord.meta => chord.meta = true,
                key if chord.key.is_empty() && valid_key(key) => chord.key = canonical_key(key),
                _ => return None,
            }
        }
        (!chord.key.is_empty()).then_some(chord)
    }

    #[allow(clippy::fn_params_excessive_bools)]
    pub fn from_event(
        text: &str,
        control: bool,
        alt: bool,
        shift: bool,
        meta: bool,
    ) -> Option<Self> {
        let key = match text.chars().next()? {
            k if k == char::from(Key::Return) => "Return".into(),
            k if (char::from(Key::F1)..=char::from(Key::F12)).contains(&k) => {
                format!("F{}", u32::from(k) - u32::from(char::from(Key::F1)) + 1)
            }
            k if k == char::from(Key::Space) => "Space".into(),
            k if k == char::from(Key::Escape) => "Escape".into(),
            k if k == char::from(Key::Tab) => "Tab".into(),
            k if k == char::from(Key::Delete) => "Delete".into(),
            k if k == char::from(Key::Backspace) => "Backspace".into(),
            k if k == char::from(Key::LeftArrow) => "Left".into(),
            k if k == char::from(Key::RightArrow) => "Right".into(),
            k if k == char::from(Key::UpArrow) => "Up".into(),
            k if k == char::from(Key::DownArrow) => "Down".into(),
            k if k == char::from(Key::Home) => "Home".into(),
            k if k == char::from(Key::End) => "End".into(),
            k if k == char::from(Key::PageUp) => "PageUp".into(),
            k if k == char::from(Key::PageDown) => "PageDown".into(),
            k if k.is_ascii_alphanumeric() => k.to_ascii_uppercase().to_string(),
            // Shift changes the reported character, for example "," to "<".
            k => PUNCTUATION
                .iter()
                .find(|(key, _, _, shifted)| *key == k || (shift && *shifted == k))?
                .0
                .to_string(),
        };
        Some(Self {
            control,
            alt,
            shift,
            meta,
            key,
        })
    }

    pub fn portal_trigger(&self) -> String {
        let mut parts = Vec::new();
        if self.control {
            parts.push("CTRL".to_string());
        }
        if self.alt {
            parts.push("ALT".to_string());
        }
        if self.shift {
            parts.push("SHIFT".to_string());
        }
        if self.meta {
            parts.push("LOGO".to_string());
        }
        parts.push(match self.key.as_str() {
            "Space" => "space".to_string(),
            "PageUp" => "Page_Up".to_string(),
            "PageDown" => "Page_Down".to_string(),
            "Backspace" => "BackSpace".to_string(),
            key if let Some((_, _, keysym, _)) = punctuation(key) => (*keysym).to_string(),
            key if key.len() == 1 => key.to_ascii_lowercase(),
            key => key.to_string(),
        });
        parts.join("+")
    }

    pub fn display(&self) -> String {
        let mut parts = Vec::new();
        if self.control {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.meta {
            parts.push("Meta");
        }
        parts.push(&self.key);
        parts.join("+")
    }

    /// Whether the chord cannot be mistaken for typing. Shift alone does not count.
    fn has_modifier_or_function_key(&self) -> bool {
        self.control || self.alt || self.meta || (self.key.len() > 1 && self.key.starts_with('F'))
    }
}

/// Finds a punctuation key by its character or lowercase name.
fn punctuation(key: &str) -> Option<&'static (char, &'static str, &'static str, char)> {
    PUNCTUATION
        .iter()
        .find(|(symbol, name, _, _)| *name == key || key.chars().eq([*symbol]))
}

fn valid_key(key: &str) -> bool {
    key.len() == 1 && key.chars().all(|c| c.is_ascii_alphanumeric())
        || key
            .strip_prefix('f')
            .and_then(|number| number.parse::<u8>().ok())
            .is_some_and(|number| (1..=12).contains(&number))
        || punctuation(key).is_some()
        || matches!(
            key,
            "return"
                | "enter"
                | "space"
                | "escape"
                | "tab"
                | "delete"
                | "backspace"
                | "left"
                | "right"
                | "up"
                | "down"
                | "home"
                | "end"
                | "pageup"
                | "pagedown"
        )
}

fn canonical_key(key: &str) -> String {
    match key {
        "return" | "enter" => "Return".into(),
        "pageup" => "PageUp".into(),
        "pagedown" => "PageDown".into(),
        "space" => "Space".into(),
        "escape" => "Escape".into(),
        "tab" => "Tab".into(),
        "up" => "Up".into(),
        "down" => "Down".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "delete" => "Delete".into(),
        "backspace" => "Backspace".into(),
        "left" => "Left".into(),
        "right" => "Right".into(),
        _ => punctuation(key).map_or_else(
            || key.to_ascii_uppercase(),
            |(symbol, _, _, _)| symbol.to_string(),
        ),
    }
}

#[derive(Clone, Debug)]
pub struct Shortcuts {
    bindings: Vec<Option<Chord>>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            bindings: DEFINITIONS
                .iter()
                .map(|definition| Chord::parse(definition.default))
                .collect(),
        }
    }
}

impl Shortcuts {
    /// Restores every binding to its default.
    pub fn reset_defaults(&mut self) {
        *self = Self::default();
    }

    /// Text for a binding, such as `Ctrl+C`; empty when it is unassigned.
    pub fn binding_display(&self, id: &str) -> String {
        DEFINITIONS
            .iter()
            .zip(&self.bindings)
            .find(|(definition, _)| definition.id == id)
            .and_then(|(_, binding)| binding.as_ref())
            .map_or_else(String::new, Chord::display)
    }

    /// Shortcut hints for the results context menu.
    pub fn context_menu_hints(&self) -> crate::ContextMenuHints {
        let hint = |id| self.binding_display(id).into();
        crate::ContextMenuHints {
            open: hint("open"),
            copy_path: hint("copy-path"),
            cut: hint("cut"),
            copy: hint("copy"),
            rename: hint("rename"),
            delete: hint("delete"),
            delete_permanently: hint("delete-permanently"),
            properties: hint("properties"),
        }
    }

    /// Shortcut hints for the status bar, naming keys as keycaps do.
    pub fn status_hints(&self) -> crate::StatusHints {
        let hint = |id| self.binding_display(id).replace("Return", "Enter").into();
        crate::StatusHints {
            open: hint("open"),
            properties: hint("properties"),
            options: hint("open-options"),
            history: hint("history-previous"),
        }
    }

    #[cfg(test)]
    pub fn get(&self, id: &str) -> Option<&Chord> {
        let index = DEFINITIONS
            .iter()
            .position(|definition| definition.id == id)?;
        self.bindings[index].as_ref()
    }

    pub fn action(&self, event: &Chord) -> Option<&'static str> {
        let exact = DEFINITIONS
            .iter()
            .zip(&self.bindings)
            .find(|(definition, binding)| !definition.global && binding.as_ref() == Some(event))
            .map(|(definition, _)| definition.id);
        if exact.is_some() || !event.shift {
            return exact;
        }
        // Shift extends a result selection while moving through the table.
        // It is not a separate binding for the six navigation actions.
        let mut without_shift = event.clone();
        without_shift.shift = false;
        DEFINITIONS
            .iter()
            .zip(&self.bindings)
            .find(|(definition, binding)| {
                matches!(
                    definition.id,
                    "up" | "down" | "home" | "end" | "page-up" | "page-down"
                ) && binding.as_ref() == Some(&without_shift)
            })
            .map(|(definition, _)| definition.id)
    }

    pub fn set(&mut self, id: &str, text: &str) -> Result<(), &'static str> {
        let index = DEFINITIONS
            .iter()
            .position(|definition| definition.id == id)
            .ok_or("Unknown action")?;
        let binding = if text.trim().is_empty() {
            None
        } else {
            Some(Chord::parse(text).ok_or("Use a key such as Ctrl+L or Shift+Delete")?)
        };
        if let Some(ref chord) = binding
            && !chord.has_modifier_or_function_key()
        {
            if DEFINITIONS[index].global {
                return Err(
                    "Systemwide shortcuts require a modifier (Ctrl, Alt, or Meta) or a function key",
                );
            }
            if WINDOW_WIDE.contains(&id) {
                return Err(
                    "This shortcut also works while typing, so it requires a modifier (Ctrl, Alt, or Meta) or a function key",
                );
            }
            if matches!(id, "up" | "down")
                && !matches!(chord.key.as_str(), "Up" | "Down" | "PageUp" | "PageDown")
            {
                return Err(
                    "Previous/Next result also works while typing, so it requires Up, Down, PageUp, PageDown, a modifier (Ctrl, Alt, or Meta), or a function key",
                );
            }
        }
        if let Some(ref chord) = binding
            && DEFINITIONS.iter().enumerate().any(|(other, definition)| {
                other != index
                    && definition.global == DEFINITIONS[index].global
                    && self.bindings[other].as_ref() == Some(chord)
            })
        {
            return Err("This shortcut is already assigned");
        }
        self.bindings[index] = binding;
        Ok(())
    }

    pub fn global_entries(&self) -> Vec<(&'static str, &'static str, String)> {
        DEFINITIONS
            .iter()
            .zip(&self.bindings)
            .filter_map(|(definition, binding)| definition.global.then_some((definition, binding)))
            .filter_map(|(definition, binding)| {
                binding
                    .as_ref()
                    .map(|binding| (definition.id, definition.label, binding.portal_trigger()))
            })
            .collect()
    }

    /// Options rows for the in-app shortcuts.
    pub fn app_rows(&self) -> Vec<crate::ShortcutEntry> {
        self.rows(false, &HashMap::new())
    }

    /// Options rows for the systemwide shortcuts, with the triggers the desktop
    /// granted by shortcut id.
    pub fn global_rows(&self, granted: &HashMap<String, String>) -> Vec<crate::ShortcutEntry> {
        self.rows(true, granted)
    }

    fn rows(&self, global: bool, granted: &HashMap<String, String>) -> Vec<crate::ShortcutEntry> {
        DEFINITIONS
            .iter()
            .zip(&self.bindings)
            .filter(|(definition, _)| definition.global == global)
            .map(|(definition, binding)| {
                // A cleared binding stays granted until the desktop session is replaced.
                let desktop = binding.as_ref().and_then(|_| granted.get(definition.id));
                crate::ShortcutEntry {
                    id: definition.id.into(),
                    label: definition.label.into(),
                    binding: self.binding_display(definition.id).into(),
                    desktop: desktop
                        .map_or_else(String::new, |trigger| {
                            if trigger.is_empty() {
                                "Desktop: active".to_string()
                            } else {
                                format!("Desktop: {trigger}")
                            }
                        })
                        .into(),
                }
            })
            .collect()
    }

    pub fn load(path: &Path) -> Self {
        let Ok(contents) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        // Begin empty so two customized bindings can exchange their defaults.
        let mut state = Self {
            bindings: vec![None; DEFINITIONS.len()],
        };
        let mut seen = vec![false; DEFINITIONS.len()];
        for line in contents.lines() {
            if let Some((id, binding)) = line.split_once('=')
                && let Some(index) = DEFINITIONS
                    .iter()
                    .position(|definition| definition.id == id.trim())
                && state.set(id.trim(), binding.trim()).is_ok()
            {
                seen[index] = true;
            }
        }
        for (index, definition) in DEFINITIONS.iter().enumerate() {
            if !seen[index] {
                let _ = state.set(definition.id, definition.default);
            }
        }
        state
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing shortcuts directory"))?;
        std::fs::create_dir_all(parent)?;
        let temp = parent.join(format!(
            ".shortcuts-{}-{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let result = (|| {
            for (definition, binding) in DEFINITIONS.iter().zip(&self.bindings) {
                writeln!(
                    file,
                    "{}={}",
                    definition.id,
                    binding.as_ref().map_or_else(String::new, Chord::display)
                )?;
            }
            file.sync_all()?;
            std::fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result
    }
}

pub fn path() -> PathBuf {
    crate::preferences::path().with_file_name("shortcuts.conf")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bindings_round_trip_and_reject_conflicts() {
        let mut shortcuts = Shortcuts::default();
        assert_eq!(
            shortcuts.action(&Chord::parse("Ctrl+L").unwrap()),
            Some("focus-search")
        );
        assert_eq!(
            Chord::parse("Meta+F12").unwrap().portal_trigger(),
            "LOGO+F12"
        );
        assert_eq!(
            Chord::parse("Ctrl+Space").unwrap().portal_trigger(),
            "CTRL+space"
        );
        assert_eq!(
            shortcuts.action(&Chord::parse("Shift+Down").unwrap()),
            Some("down")
        );
        assert_eq!(
            shortcuts.action(&Chord::parse("Shift+PageDown").unwrap()),
            Some("page-down")
        );
        assert!(shortcuts.set("new-window", "Ctrl+L").is_err());
        shortcuts.set("new-window", "Alt+N").unwrap();
        shortcuts.set("toggle-window", "Ctrl+Alt+T").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toge/shortcuts.conf");
        shortcuts.save(&path).unwrap();
        let loaded = Shortcuts::load(&path);
        assert_eq!(loaded.get("new-window"), Chord::parse("Alt+N").as_ref());
        assert_eq!(
            loaded.get("toggle-window"),
            Chord::parse("Ctrl+Alt+T").as_ref()
        );
        std::fs::write(&path, "focus-search=Ctrl+N\nnew-window=Ctrl+L\n").unwrap();
        let swapped = Shortcuts::load(&path);
        assert_eq!(swapped.get("focus-search"), Chord::parse("Ctrl+N").as_ref());
        assert_eq!(swapped.get("new-window"), Chord::parse("Ctrl+L").as_ref());
    }

    #[test]
    fn punctuation_and_navigation_keys_parse_and_match_events() {
        for (input, display, trigger) in [
            ("Ctrl+,", "Ctrl+,", "CTRL+comma"),
            ("ctrl+Comma", "Ctrl+,", "CTRL+comma"),
            ("Alt+Period", "Alt+.", "ALT+period"),
            ("Ctrl+/", "Ctrl+/", "CTRL+slash"),
            ("Ctrl+Semicolon", "Ctrl+;", "CTRL+semicolon"),
            ("Ctrl+-", "Ctrl+-", "CTRL+minus"),
            ("Ctrl+=", "Ctrl+=", "CTRL+equal"),
            ("Ctrl+BracketLeft", "Ctrl+[", "CTRL+bracketleft"),
            ("Ctrl+]", "Ctrl+]", "CTRL+bracketright"),
            ("Ctrl+Backspace", "Ctrl+Backspace", "CTRL+BackSpace"),
            ("Alt+Left", "Alt+Left", "ALT+Left"),
            ("Alt+Right", "Alt+Right", "ALT+Right"),
        ] {
            let chord = Chord::parse(input).unwrap();
            assert_eq!(chord.display(), display);
            assert_eq!(chord.portal_trigger(), trigger);
            assert_eq!(Chord::parse(display), Some(chord));
        }
        let event = |text: &str, shift| Chord::from_event(text, true, false, shift, false);
        assert_eq!(event(",", false), Chord::parse("Ctrl+,"));
        assert_eq!(event("<", true), Chord::parse("Ctrl+Shift+,"));
        assert_eq!(event("<", false), None);
        assert_eq!(event("+", true), Chord::parse("Ctrl+Shift+="));
        for (key, name) in [
            (Key::Backspace, "Ctrl+Backspace"),
            (Key::LeftArrow, "Ctrl+Left"),
            (Key::RightArrow, "Ctrl+Right"),
        ] {
            assert_eq!(
                event(&char::from(key).to_string(), false),
                Chord::parse(name)
            );
        }
    }

    #[test]
    fn punctuation_bindings_survive_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shortcuts.conf");
        let mut shortcuts = Shortcuts::default();
        shortcuts.set("new-window", "Ctrl+=").unwrap();
        shortcuts.save(&path).unwrap();
        let loaded = Shortcuts::load(&path);
        assert_eq!(loaded.binding_display("new-window"), "Ctrl+=");
        assert_eq!(loaded.binding_display("open-options"), "Ctrl+,");
    }

    #[test]
    fn options_and_preview_have_defaults() {
        let shortcuts = Shortcuts::default();
        for (binding, id) in [
            ("Ctrl+,", "open-options"),
            ("Alt+P", "toggle-preview"),
            ("Ctrl+Shift+F", "advanced-search"),
            ("Alt+Return", "properties"),
        ] {
            assert_eq!(shortcuts.action(&Chord::parse(binding).unwrap()), Some(id));
            assert_eq!(shortcuts.binding_display(id), binding);
        }
    }

    #[test]
    fn alt_enter_shows_properties_and_plain_enter_still_opens() {
        let shortcuts = Shortcuts::default();
        let enter = char::from(Key::Return).to_string();
        let action =
            |alt| shortcuts.action(&Chord::from_event(&enter, false, alt, false, false).unwrap());
        assert_eq!(action(true), Some("properties"));
        assert_eq!(action(false), Some("open"));
        assert_eq!(Chord::parse("Alt+Enter"), Chord::parse("Alt+Return"));
        assert_eq!(shortcuts.context_menu_hints().properties, "Alt+Return");
        let hints = shortcuts.status_hints();
        assert_eq!(hints.open, "Enter");
        assert_eq!(hints.properties, "Alt+Enter");
        assert_eq!(hints.options, "Ctrl+,");
    }

    #[test]
    fn new_defaults_yield_to_saved_bindings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shortcuts.conf");
        std::fs::write(&path, "new-window=Alt+P\n").unwrap();
        let loaded = Shortcuts::load(&path);
        assert_eq!(loaded.binding_display("new-window"), "Alt+P");
        assert_eq!(loaded.binding_display("toggle-preview"), "");
    }

    #[test]
    fn systemwide_shortcuts_require_a_modifier_or_function_key() {
        let mut shortcuts = Shortcuts::default();
        for binding in ["T", "Shift+T", ",", "Space", "Home"] {
            assert_eq!(
                shortcuts.set("toggle-window", binding),
                Err(
                    "Systemwide shortcuts require a modifier (Ctrl, Alt, or Meta) or a function key"
                )
            );
        }
        for binding in ["Ctrl+T", "Alt+T", "Meta+T", "F10", "Shift+F1", ""] {
            shortcuts.set("toggle-window", binding).unwrap();
        }
    }

    #[test]
    fn window_wide_shortcuts_never_capture_typing() {
        let mut shortcuts = Shortcuts::default();
        for id in WINDOW_WIDE {
            for binding in ["F", "Shift+F", "7", "/", "Shift+/", "Space", "Backspace"] {
                assert!(shortcuts.set(id, binding).is_err(), "{id}={binding}");
            }
            for binding in ["Ctrl+/", "Alt+F", "Meta+7", "F9"] {
                shortcuts.set(id, binding).unwrap();
            }
            shortcuts.set(id, "").unwrap();
        }
        // Result shortcuts act only while the table has focus.
        shortcuts.set("open", "O").unwrap();
    }

    #[test]
    fn reset_restores_every_default() {
        let mut shortcuts = Shortcuts::default();
        shortcuts.set("copy", "").unwrap();
        shortcuts.set("rename", "F3").unwrap();
        shortcuts.set("toggle-window", "Ctrl+Space").unwrap();
        shortcuts.reset_defaults();
        for definition in DEFINITIONS {
            assert_eq!(
                shortcuts.binding_display(definition.id),
                definition.default,
                "{}",
                definition.id
            );
        }
        assert!(shortcuts.global_entries().is_empty());
    }

    #[test]
    fn navigation_shortcuts_reject_typing_and_editing_keys() {
        let mut shortcuts = Shortcuts::default();
        for bad in ["/", "a", "Backspace", "Left", "Right", "Space"] {
            assert!(
                shortcuts.set("down", bad).is_err(),
                "down should reject {bad}"
            );
            assert!(shortcuts.set("up", bad).is_err(), "up should reject {bad}");
        }
        for ok in ["Up", "Down", "PageUp", "PageDown", "Ctrl+J", "Alt+K", "F3"] {
            let mut copy = Shortcuts::default();
            copy.set("up", "").unwrap();
            copy.set("down", "").unwrap();
            copy.set("page-up", "").unwrap();
            copy.set("page-down", "").unwrap();
            assert!(copy.set("down", ok).is_ok(), "down should accept {ok}");
        }
    }

    #[test]
    fn global_rows_show_granted_triggers_for_assigned_shortcuts() {
        let mut shortcuts = Shortcuts::default();
        shortcuts.set("toggle-window", "Ctrl+Space").unwrap();
        shortcuts.set("hide-window", "Ctrl+H").unwrap();
        shortcuts.set("show-window", "Ctrl+J").unwrap();
        let granted = HashMap::from([
            ("toggle-window".to_string(), "Meta+Space".to_string()),
            ("hide-window".to_string(), String::new()),
            ("global-new-window".to_string(), "Meta+N".to_string()),
        ]);
        let rows: Vec<(String, String)> = shortcuts
            .global_rows(&granted)
            .into_iter()
            .map(|row| (row.id.into(), row.desktop.into()))
            .collect();
        let expected = [
            ("toggle-window", "Desktop: Meta+Space"),
            ("show-window", ""),
            ("hide-window", "Desktop: active"),
            ("global-new-window", ""),
        ]
        .map(|(id, desktop)| (id.to_string(), desktop.to_string()));
        assert_eq!(rows, expected);
        assert!(
            shortcuts
                .app_rows()
                .iter()
                .all(|row| row.desktop.is_empty())
        );
    }
}
