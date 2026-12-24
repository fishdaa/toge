use crate::home::{HomeMode, HomeSearch, HomeSort};
use std::cell::RefCell;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortState {
    pub column: i32,
    pub ascending: bool,
}

/// Name, Path and Size widths in logical pixels. Modified fills the rest.
pub type ColumnWidths = [f32; 3];
const MIN_COLUMN_WIDTHS: ColumnWidths = [140.0, 160.0, 70.0];
const MAX_COLUMN_WIDTH: f32 = 4000.0;

/// Limits of the preview pane in logical pixels, as in `AppWindow.fit-preview`.
const PREVIEW_WIDTHS: std::ops::RangeInclusive<f32> = 220.0..=1200.0;

/// Clamp a dragged or saved pane width, rejecting non-finite values.
pub fn valid_preview_width(width: f32) -> Option<f32> {
    width.is_finite().then(|| {
        width
            .round()
            .clamp(*PREVIEW_WIDTHS.start(), *PREVIEW_WIDTHS.end())
    })
}

/// Counter used to make settings-save temp-file names unique per process.
static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

/// Clamp resized widths to the table's minimums, rejecting non-finite values.
pub fn valid_widths(widths: ColumnWidths) -> Option<ColumnWidths> {
    if !widths.iter().all(|width| width.is_finite()) {
        return None;
    }
    let mut valid = widths;
    for (width, min) in valid.iter_mut().zip(MIN_COLUMN_WIDTHS) {
        *width = width.round().clamp(min, MAX_COLUMN_WIDTH);
    }
    Some(valid)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub const fn index(self) -> i32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// How the main window shows its results.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    #[default]
    List,
    GridSmall,
    GridMedium,
    GridLarge,
}

impl ViewMode {
    /// In the order of `AppWindow.view-mode`.
    pub const ALL: [Self; 4] = [
        Self::List,
        Self::GridSmall,
        Self::GridMedium,
        Self::GridLarge,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::GridSmall => "grid-small",
            Self::GridMedium => "grid-medium",
            Self::GridLarge => "grid-large",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim().trim_matches('"');
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str().eq_ignore_ascii_case(value))
    }

    pub const fn index(self) -> i32 {
        match self {
            Self::List => 0,
            Self::GridSmall => 1,
            Self::GridMedium => 2,
            Self::GridLarge => 3,
        }
    }

    pub fn from_index(index: i32) -> Self {
        Self::ALL
            .into_iter()
            .find(|mode| mode.index() == index)
            .unwrap_or_default()
    }
}

pub fn apply_theme<C>(ui: &C, theme: Theme)
where
    C: slint::ComponentHandle,
    for<'a> crate::Theme<'a>: slint::Global<'a, C>,
{
    ui.global::<crate::Theme>().invoke_set_mode(theme.index());
}

#[derive(Clone, Debug, PartialEq)]
pub struct UiState {
    pub sort: Option<SortState>,
    pub column_widths: Option<ColumnWidths>,
    pub preview_visible: bool,
    /// Unset until the divider is dragged.
    pub preview_width: Option<f32>,
    pub view_mode: ViewMode,
    pub theme: Theme,
    /// Dismiss the search window after opening a result, like a launcher.
    pub hide_on_open: bool,
    /// Count opened files and folders, for `runcount:`.
    pub run_history_enabled: bool,
    /// What an empty search lists.
    pub home: HomeSearch,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            sort: None,
            column_widths: None,
            preview_visible: true,
            preview_width: None,
            view_mode: ViewMode::List,
            theme: Theme::System,
            hide_on_open: false,
            run_history_enabled: true,
            home: HomeSearch::default(),
        }
    }
}

pub fn path() -> PathBuf {
    let root = std::env::var_os("XDG_CONFIG_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
        PathBuf::from,
    );
    root.join("toge/slint-ui.toml")
}

impl UiState {
    /// Invalid entries are dropped individually, so a bad sort setting never
    /// selects an invalid column and does not discard saved column widths.
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let (mut column, mut ascending, mut widths) = (None, None, None);
        let Self {
            mut preview_visible,
            mut preview_width,
            mut view_mode,
            mut theme,
            mut hide_on_open,
            mut run_history_enabled,
            mut home,
            ..
        } = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let string = toge_core::filters::parse_toml_string(value);
            // Of the strings, only the home query may hold a #.
            let value = value.split('#').next().unwrap_or_default().trim();
            match key.trim() {
                "sort_column" => column = value.parse::<i32>().ok(),
                "sort_ascending" => ascending = value.parse::<bool>().ok(),
                "column_widths" => {
                    let parsed: Vec<f32> = value
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .split(',')
                        .filter_map(|width| width.trim().parse().ok())
                        .collect();
                    widths = parsed.try_into().ok().and_then(valid_widths);
                }
                "preview_visible" => {
                    if let Ok(visible) = value.parse::<bool>() {
                        preview_visible = visible;
                    }
                }
                "preview_width" => {
                    preview_width = value.parse().ok().and_then(valid_preview_width);
                }
                "view_mode" => {
                    if let Some(mode) = ViewMode::parse(value) {
                        view_mode = mode;
                    }
                }
                "theme" => {
                    if let Some(parsed) = Theme::parse(value) {
                        theme = parsed;
                    }
                }
                "hide_on_open" => {
                    if let Ok(hide) = value.parse::<bool>() {
                        hide_on_open = hide;
                    }
                }
                "run_history_enabled" => {
                    if let Ok(enabled) = value.parse::<bool>() {
                        run_history_enabled = enabled;
                    }
                }
                "home_mode" => {
                    if let Some(mode) = string.as_deref().and_then(HomeMode::parse) {
                        home.mode = mode;
                    }
                }
                "home_query" => home.query = string.unwrap_or_default(),
                "home_sort" => {
                    if let Some(sort) = string.as_deref().and_then(HomeSort::parse) {
                        home.sort = sort;
                    }
                }
                _ => {}
            }
        }
        let sort = match (column, ascending) {
            (Some(column @ 0..=3), Some(ascending)) => Some(SortState { column, ascending }),
            _ => None,
        };
        Ok(Self {
            sort,
            column_widths: widths,
            preview_visible,
            preview_width,
            view_mode,
            theme,
            hide_on_open,
            run_history_enabled,
            home,
        })
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        use std::fmt::Write as _;
        if self
            .sort
            .is_some_and(|sort| !(0..=3).contains(&sort.column))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid sort column",
            ));
        }
        let mut text = String::new();
        if let Some(sort) = self.sort {
            let _ = writeln!(
                text,
                "sort_column = {}\nsort_ascending = {}",
                sort.column, sort.ascending
            );
        }
        if let Some([name, path, size]) = self.column_widths.and_then(valid_widths) {
            let _ = writeln!(text, "column_widths = [{name}, {path}, {size}]");
        }
        let _ = writeln!(text, "preview_visible = {}", self.preview_visible);
        if let Some(width) = self.preview_width.and_then(valid_preview_width) {
            let _ = writeln!(text, "preview_width = {width}");
        }
        let _ = writeln!(text, "view_mode = \"{}\"", self.view_mode.as_str());
        let _ = writeln!(text, "theme = \"{}\"", self.theme.as_str());
        let _ = writeln!(text, "hide_on_open = {}", self.hide_on_open);
        let _ = writeln!(text, "run_history_enabled = {}", self.run_history_enabled);
        let _ = writeln!(
            text,
            "home_mode = \"{}\"\nhome_query = {}\nhome_sort = \"{}\"",
            self.home.mode.as_str(),
            toge_core::filters::format_toml_string(&self.home.query),
            self.home.sort.as_str()
        );
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Missing settings directory"))?;
        std::fs::create_dir_all(parent)?;
        let temp = parent.join(format!(
            ".slint-ui-{}-{}.tmp",
            std::process::id(),
            NEXT_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        // It tells what its owner prefers, and nobody else.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| {
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result
    }
}

pub fn load(path: &Path) -> UiState {
    UiState::load(path).unwrap_or_else(|error| {
        eprintln!("Could not restore table settings: {error}");
        UiState::default()
    })
}

/// Windows share `state`, so a new window opens with the latest sort and widths
/// and one window's save never reverts another's.
pub fn connect(
    ui: &crate::AppWindow,
    path: PathBuf,
    state: Rc<RefCell<UiState>>,
    mailbox: Arc<crate::worker::Mailbox>,
) {
    let current = state.borrow().clone();
    if let Some(sort) = current.sort {
        mailbox.set_sort(Some((sort.column, sort.ascending)));
        ui.invoke_apply_sort(sort.column, sort.ascending);
    }
    if let Some([name, path, size]) = current.column_widths {
        ui.invoke_apply_column_widths(name, path, size);
    }
    ui.set_preview_visible(current.preview_visible);
    if let Some(width) = current.preview_width {
        ui.set_preferred_preview_width(width);
    }
    ui.set_view_mode(current.view_mode.index());
    apply_theme(ui, current.theme);
    let weak = slint::ComponentHandle::as_weak(ui);
    let (sort_state, sort_path) = (state.clone(), path.clone());
    ui.on_sort_results(move |column, ascending| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_rename_working() || !(0..=3).contains(&column) {
            ui.invoke_apply_sort(ui.get_sort_column(), ui.get_sort_ascending());
            return;
        }
        ui.invoke_apply_sort(column, ascending);
        // Sessions opened from now on use the new order; the daemon re-sorts
        // the current one in place.
        mailbox.set_sort(Some((column, ascending)));
        crate::worker::results(&ui).send(crate::model::Command::Resort(Some((column, ascending))));
        ui.invoke_select_row(-1);
        let mut state = sort_state.borrow_mut();
        state.sort = Some(SortState { column, ascending });
        if let Err(error) = state.save(&sort_path) {
            ui.set_status(format!("Could not save table sort: {error}").into());
        }
    });
    let weak = slint::ComponentHandle::as_weak(ui);
    let (preview_state, preview_path) = (state.clone(), path.clone());
    ui.on_preview_visible_changed(move |visible| {
        let mut state = preview_state.borrow_mut();
        if state.preview_visible == visible {
            return;
        }
        state.preview_visible = visible;
        if let Err(error) = state.save(&preview_path)
            && let Some(ui) = weak.upgrade()
        {
            ui.set_status(format!("Could not save preview setting: {error}").into());
        }
    });
    let weak = slint::ComponentHandle::as_weak(ui);
    let (view_state, view_path) = (state.clone(), path.clone());
    ui.on_view_mode_changed(move |index| {
        let mode = ViewMode::from_index(index);
        let mut state = view_state.borrow_mut();
        if state.view_mode == mode {
            return;
        }
        state.view_mode = mode;
        if let Err(error) = state.save(&view_path)
            && let Some(ui) = weak.upgrade()
        {
            ui.set_status(format!("Could not save the view: {error}").into());
        }
    });
    let weak = slint::ComponentHandle::as_weak(ui);
    let (width_state, width_path) = (state.clone(), path.clone());
    ui.on_preview_width_changed(move |width| {
        let mut state = width_state.borrow_mut();
        let width = valid_preview_width(width);
        if width.is_none() || state.preview_width == width {
            return;
        }
        state.preview_width = width;
        if let Err(error) = state.save(&width_path)
            && let Some(ui) = weak.upgrade()
        {
            ui.set_status(format!("Could not save preview width: {error}").into());
        }
    });
    let weak = slint::ComponentHandle::as_weak(ui);
    ui.on_column_widths_changed(move |name, path_width, size| {
        let Some(widths) = valid_widths([name, path_width, size]) else {
            return;
        };
        let mut state = state.borrow_mut();
        if state.column_widths == Some(widths) {
            return;
        }
        state.column_widths = Some(widths);
        if let Err(error) = state.save(&path)
            && let Some(ui) = weak.upgrade()
        {
            ui.set_status(format!("Could not save column widths: {error}").into());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_sort_restores_order_across_new_models_and_result_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("profile/toge/slint-ui.toml");
        assert_eq!(UiState::load(&path).unwrap(), UiState::default());
        for column in 0..=3 {
            for ascending in [false, true] {
                let expected = UiState {
                    sort: Some(SortState { column, ascending }),
                    column_widths: None,
                    ..UiState::default()
                };
                expected.save(&path).unwrap();
                assert_eq!(UiState::load(&path).unwrap(), expected);
            }
        }
        UiState {
            sort: Some(SortState {
                column: 2,
                ascending: false,
            }),
            column_widths: None,
            ..UiState::default()
        }
        .save(&path)
        .unwrap();
        let state = UiState::load(&path).unwrap().sort.unwrap();
        // The restored column reaches the daemon as a sort key for new sessions.
        let mailbox = crate::worker::Mailbox::default();
        mailbox.set_sort(Some((state.column, state.ascending)));
        assert_eq!(
            crate::worker::sort_key(mailbox.sort()),
            Some((toge_core::sort::SortKey::Size, false))
        );
    }

    #[test]
    fn column_widths_round_trip_alongside_sort() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        let state = UiState {
            sort: Some(SortState {
                column: 1,
                ascending: true,
            }),
            column_widths: Some([260.0, 410.0, 96.0]),
            ..UiState::default()
        };
        state.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), state);
        // Widths alone survive without a saved sort.
        let widths_only = UiState {
            sort: None,
            column_widths: Some([180.0, 200.0, 80.0]),
            ..UiState::default()
        };
        widths_only.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), widths_only);
    }

    #[test]
    fn preview_visible_preference_round_trips_and_defaults_to_true() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        assert!(UiState::load(&path).unwrap().preview_visible);

        let hidden = UiState {
            sort: Some(SortState {
                column: 0,
                ascending: true,
            }),
            column_widths: Some([210.0, 320.0, 85.0]),
            preview_visible: false,
            preview_width: Some(412.0),
            view_mode: ViewMode::GridLarge,
            theme: Theme::System,
            hide_on_open: false,
            run_history_enabled: true,
            home: HomeSearch::default(),
        };
        hidden.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), hidden);

        let shown = UiState {
            preview_visible: true,
            ..hidden
        };
        shown.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), shown);

        // An invalid preview_visible entry falls back to true without dropping other fields.
        std::fs::write(
            &path,
            "sort_column = 1\nsort_ascending = false\npreview_visible = maybe\n",
        )
        .unwrap();
        let loaded = UiState::load(&path).unwrap();
        assert!(loaded.preview_visible);
        assert_eq!(
            loaded.sort,
            Some(SortState {
                column: 1,
                ascending: false
            })
        );
    }

    #[test]
    fn preview_width_round_trips_and_stays_within_limits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        assert_eq!(UiState::load(&path).unwrap().preview_width, None);
        let state = UiState {
            preview_width: Some(436.0),
            ..UiState::default()
        };
        state.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), state);
        for (text, expected) in [
            ("12", Some(220.0)),
            ("99999", Some(1200.0)),
            ("300.4", Some(300.0)),
            ("NaN", None),
            ("inf", None),
            ("wide", None),
        ] {
            std::fs::write(&path, format!("preview_width = {text}\ntheme = dark\n")).unwrap();
            let loaded = UiState::load(&path).unwrap();
            assert_eq!(loaded.preview_width, expected, "{text}");
            assert_eq!(loaded.theme, Theme::Dark, "{text}");
        }
    }

    #[test]
    fn view_mode_round_trips_and_older_settings_keep_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        assert_eq!(UiState::load(&path).unwrap().view_mode, ViewMode::List);
        for (index, mode) in (0..).zip(ViewMode::ALL) {
            assert_eq!((mode.index(), ViewMode::from_index(index)), (index, mode));
            let state = UiState {
                view_mode: mode,
                theme: Theme::Dark,
                ..UiState::default()
            };
            state.save(&path).unwrap();
            assert_eq!(UiState::load(&path).unwrap(), state);
        }
        assert_eq!(ViewMode::from_index(9), ViewMode::List);
        for (line, expected) in [
            ("", ViewMode::List),
            ("view_mode = \"grid-huge\"\n", ViewMode::List),
            ("view_mode = 2\n", ViewMode::List),
            ("view_mode = Grid-Small # tiny\n", ViewMode::GridSmall),
        ] {
            std::fs::write(&path, format!("{line}theme = \"dark\"\n")).unwrap();
            let loaded = UiState::load(&path).unwrap();
            assert_eq!(loaded.view_mode, expected, "{line}");
            assert_eq!(loaded.theme, Theme::Dark, "{line}");
        }
    }

    #[test]
    fn theme_preference_round_trips_and_defaults_to_system() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        assert_eq!(UiState::load(&path).unwrap().theme, Theme::System);

        for theme in [Theme::Light, Theme::Dark, Theme::System] {
            let state = UiState {
                sort: Some(SortState {
                    column: 2,
                    ascending: false,
                }),
                column_widths: Some([200.0, 310.0, 90.0]),
                preview_visible: false,
                preview_width: None,
                view_mode: ViewMode::List,
                theme,
                hide_on_open: false,
                run_history_enabled: true,
                home: HomeSearch::default(),
            };
            state.save(&path).unwrap();
            assert_eq!(UiState::load(&path).unwrap(), state);
        }

        // Unquoted and mixed-case values are accepted; invalid values fall back to System
        // without discarding other saved fields.
        std::fs::write(
            &path,
            "sort_column = 1\nsort_ascending = true\ntheme = DARK\n",
        )
        .unwrap();
        assert_eq!(UiState::load(&path).unwrap().theme, Theme::Dark);

        std::fs::write(
            &path,
            "sort_column = 1\nsort_ascending = true\ntheme = \"sepia\"\n",
        )
        .unwrap();
        let loaded = UiState::load(&path).unwrap();
        assert_eq!(loaded.theme, Theme::System);
        assert_eq!(
            loaded.sort,
            Some(SortState {
                column: 1,
                ascending: true
            })
        );
    }

    #[test]
    fn invalid_column_widths_are_clamped_or_ignored() {
        assert_eq!(
            valid_widths([10.0, 99999.0, 80.4]),
            Some([140.0, MAX_COLUMN_WIDTH, 80.0])
        );
        assert_eq!(valid_widths([f32::NAN, 200.0, 80.0]), None);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        for text in [
            "column_widths = [200, 300]",
            "column_widths = [200, 300, 90, 100]",
            "column_widths = [200, wide, 90]",
            "column_widths = [inf, 300, 90]",
        ] {
            std::fs::write(
                &path,
                format!("sort_column = 0\nsort_ascending = true\n{text}"),
            )
            .unwrap();
            let state = UiState::load(&path).unwrap();
            assert_eq!(state.column_widths, None, "{text}");
            // A bad width entry does not discard the sort.
            assert!(state.sort.is_some(), "{text}");
        }
    }

    #[test]
    fn invalid_saved_sort_never_selects_an_invalid_column() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sort.toml");
        for text in [
            "",
            "sort_column = -1\nsort_ascending = true",
            "sort_column = 4\nsort_ascending = false",
            "sort_column = 0",
            "sort_column = 2\nsort_ascending = invalid\ncolumn_widths = [200, 300, 90]",
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(UiState::load(&path).unwrap().sort, None, "{text}");
        }
        assert_eq!(
            UiState::load(&path).unwrap().column_widths,
            Some([200.0, 300.0, 90.0])
        );
        let original = std::fs::read(&path).unwrap();
        assert!(
            UiState {
                sort: Some(SortState {
                    column: 4,
                    ascending: false
                }),
                column_widths: None,
                ..UiState::default()
            }
            .save(&path)
            .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn saving_sort_keeps_daemon_config_and_cleans_up_failed_temporary_writes() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(&config, "[roots]\ninclude = [\"/keep\"]").unwrap();
        let path = dir.path().join("slint-ui.toml");
        let state = UiState {
            sort: Some(SortState {
                column: 0,
                ascending: true,
            }),
            column_widths: Some([220.0, 340.0, 90.0]),
            ..UiState::default()
        };
        state.save(&path).unwrap();
        assert_eq!(
            std::fs::read_to_string(config).unwrap(),
            "[roots]\ninclude = [\"/keep\"]"
        );
        let bad = dir.path().join("directory");
        std::fs::create_dir(&bad).unwrap();
        assert!(state.save(&bad).is_err());
        assert!(!std::fs::read_dir(dir.path()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    #[test]
    fn hide_on_open_defaults_off_persists_and_ignores_invalid_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        assert!(!UiState::load(&path).unwrap().hide_on_open);
        let state = UiState {
            hide_on_open: true,
            theme: Theme::Dark,
            ..UiState::default()
        };
        state.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), state);
        std::fs::write(&path, "hide_on_open = maybe\ntheme = \"dark\"\n").unwrap();
        let loaded = UiState::load(&path).unwrap();
        assert!(!loaded.hide_on_open);
        assert_eq!(loaded.theme, Theme::Dark);
    }

    #[test]
    fn saved_settings_are_readable_only_by_their_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        // Also when they replace a file from before.
        std::fs::write(&path, "hide_on_open = true\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        UiState::default().save(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn run_history_is_on_unless_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        assert!(UiState::load(&path).unwrap().run_history_enabled);
        let state = UiState {
            run_history_enabled: false,
            ..UiState::default()
        };
        state.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), state);
        // Settings from before this preference, and damaged ones, keep it on.
        for text in ["hide_on_open = true\n", "run_history_enabled = perhaps\n"] {
            std::fs::write(&path, text).unwrap();
            assert!(UiState::load(&path).unwrap().run_history_enabled, "{text}");
        }
    }

    #[test]
    fn home_search_round_trips_and_defaults_to_the_whole_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slint-ui.toml");
        // Settings from before this preference.
        std::fs::write(&path, "theme = \"dark\"\nhide_on_open = true # yes\n").unwrap();
        let old = UiState::load(&path).unwrap();
        assert_eq!(old.home, HomeSearch::default());
        assert!(old.hide_on_open && old.theme == Theme::Dark);
        assert_eq!(old.home.mode, HomeMode::ShowAll);

        let state = UiState {
            home: HomeSearch {
                mode: HomeMode::CustomQuery,
                query: r#"path:"C# = \x" rust: # not a comment"#.into(),
                sort: HomeSort::RunCountDesc,
            },
            ..old
        };
        state.save(&path).unwrap();
        assert_eq!(UiState::load(&path).unwrap(), state);

        // Damaged entries fall back one by one.
        std::fs::write(
            &path,
            "home_mode = \"nonsense\"\nhome_query = unquoted\nhome_sort = \"size-desc\" # big\n",
        )
        .unwrap();
        assert_eq!(
            UiState::load(&path).unwrap().home,
            HomeSearch {
                sort: HomeSort::SizeDesc,
                ..HomeSearch::default()
            }
        );
    }
}
