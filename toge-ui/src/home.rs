//! What a window lists while its search is empty.
use toge_core::filters::words;
use toge_core::sort::SortKey;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HomeMode {
    /// List the whole index.
    #[default]
    ShowAll,
    /// Search for nothing until something is typed.
    HideResults,
    /// Run [`HomeSearch::query`].
    CustomQuery,
}

impl HomeMode {
    const ALL: [Self; 3] = [Self::ShowAll, Self::HideResults, Self::CustomQuery];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ShowAll => "show-all",
            Self::HideResults => "hide-results",
            Self::CustomQuery => "custom-query",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == value)
    }

    /// Its place in the choices of Options.
    pub fn index(self) -> i32 {
        place(&Self::ALL, self)
    }

    pub fn from_index(index: i32) -> Self {
        at(&Self::ALL, index)
    }
}

/// The order of the results while the search is empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HomeSort {
    /// As chosen in the table, like every other search.
    #[default]
    Table,
    NameAsc,
    ModifiedDesc,
    RecentChangeDesc,
    RunCountDesc,
    SizeDesc,
}

impl HomeSort {
    const ALL: [Self; 6] = [
        Self::Table,
        Self::NameAsc,
        Self::ModifiedDesc,
        Self::RecentChangeDesc,
        Self::RunCountDesc,
        Self::SizeDesc,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::NameAsc => "name-asc",
            Self::ModifiedDesc => "modified-desc",
            Self::RecentChangeDesc => "recent-change-desc",
            Self::RunCountDesc => "run-count-desc",
            Self::SizeDesc => "size-desc",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|sort| sort.as_str() == value)
    }

    /// Its place in the choices of Options.
    pub fn index(self) -> i32 {
        place(&Self::ALL, self)
    }

    pub fn from_index(index: i32) -> Self {
        at(&Self::ALL, index)
    }

    /// The daemon's order, unless the table decides.
    pub const fn key(self) -> Option<(SortKey, bool)> {
        match self {
            Self::Table => None,
            Self::NameAsc => Some((SortKey::Name, true)),
            Self::ModifiedDesc => Some((SortKey::Modified, false)),
            Self::RecentChangeDesc => Some((SortKey::RecentChange, false)),
            Self::RunCountDesc => Some((SortKey::RunCount, false)),
            Self::SizeDesc => Some((SortKey::Size, false)),
        }
    }

    /// The column whose header shows this order, or -1, and its direction.
    pub const fn column(self) -> (i32, bool) {
        match self {
            Self::NameAsc => (0, true),
            Self::ModifiedDesc => (3, false),
            Self::SizeDesc => (2, false),
            Self::Table | Self::RecentChangeDesc | Self::RunCountDesc => (-1, true),
        }
    }
}

fn place<T: Copy + PartialEq>(all: &[T], choice: T) -> i32 {
    all.iter()
        .position(|other| *other == choice)
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or(0)
}

fn at<T: Copy + Default>(all: &[T], index: i32) -> T {
    usize::try_from(index)
        .ok()
        .and_then(|index| all.get(index).copied())
        .unwrap_or_default()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HomeSearch {
    pub mode: HomeMode,
    /// Kept while another mode is chosen.
    pub query: String,
    pub sort: HomeSort,
}

/// What to do for the text of the search field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Nothing is searched for or listed.
    Nothing,
    Search {
        text: String,
        /// Whether `text` is the home search instead of what was typed.
        home: bool,
        sort: HomeSort,
    },
}

/// Whether `text` searches for nothing and filters nothing. The switches of the
/// search field, such as `case:`, only say how to search.
pub fn is_empty(text: &str) -> bool {
    words(text).all(|word| {
        matches!(
            text[word].to_ascii_lowercase().as_str(),
            "case:"
                | "nocase:"
                | "ww:"
                | "noww:"
                | "path:"
                | "nopath:"
                | "regex:"
                | "noregex:"
                | "wildcards:"
                | "nowildcards:"
                | "fuzzy:"
                | "nofuzzy:"
        )
    })
}

impl HomeSearch {
    pub fn plan(&self, text: &str) -> Plan {
        if !is_empty(text) {
            return Plan::Search {
                text: text.into(),
                home: false,
                sort: HomeSort::Table,
            };
        }
        let query = self.query.trim();
        match self.mode {
            HomeMode::HideResults => Plan::Nothing,
            HomeMode::CustomQuery if !query.is_empty() => Plan::Search {
                // The switches come last, so they do not change how it is read.
                text: format!("{query} {text}").trim_end().into(),
                home: true,
                sort: self.sort,
            },
            HomeMode::ShowAll | HomeMode::CustomQuery => Plan::Search {
                text: text.into(),
                home: false,
                sort: self.sort,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(mode: HomeMode) -> HomeSearch {
        HomeSearch {
            mode,
            query: " rc:today ".into(),
            sort: HomeSort::RecentChangeDesc,
        }
    }

    fn search(text: &str, home: bool, sort: HomeSort) -> Plan {
        Plan::Search {
            text: text.into(),
            home,
            sort,
        }
    }

    #[test]
    fn the_default_lists_everything_in_the_table_order() {
        let home = HomeSearch::default();
        assert_eq!(home.plan(""), search("", false, HomeSort::Table));
        assert_eq!(home.plan("case:"), search("case:", false, HomeSort::Table));
    }

    #[test]
    fn each_mode_applies_to_an_empty_search_only() {
        let sort = HomeSort::RecentChangeDesc;
        for (mode, empty, switches) in [
            (
                HomeMode::ShowAll,
                search("", false, sort),
                search("case: path:", false, sort),
            ),
            (HomeMode::HideResults, Plan::Nothing, Plan::Nothing),
            (
                HomeMode::CustomQuery,
                search("rc:today", true, sort),
                search("rc:today case: path:", true, sort),
            ),
        ] {
            let home = home(mode);
            assert_eq!(home.plan(""), empty);
            assert_eq!(home.plan("case: path:"), switches);
            for typed in ["x", "audio:", "case: x", "path:src", "sort:size", "\"\""] {
                assert_eq!(home.plan(typed), search(typed, false, HomeSort::Table));
            }
        }
        assert_eq!(home(HomeMode::HideResults).plan("  "), Plan::Nothing);
    }

    #[test]
    fn a_missing_home_query_lists_everything() {
        let home = HomeSearch {
            mode: HomeMode::CustomQuery,
            query: "  ".into(),
            sort: HomeSort::SizeDesc,
        };
        assert_eq!(home.plan(""), search("", false, HomeSort::SizeDesc));
    }

    #[test]
    fn choices_keep_their_place_and_name() {
        for (index, mode) in (0..).zip(HomeMode::ALL) {
            assert_eq!(mode.index(), index);
            assert_eq!(HomeMode::from_index(index), mode);
            assert_eq!(HomeMode::parse(mode.as_str()), Some(mode));
        }
        for (index, sort) in (0..).zip(HomeSort::ALL) {
            assert_eq!(sort.index(), index);
            assert_eq!(HomeSort::from_index(index), sort);
            assert_eq!(HomeSort::parse(sort.as_str()), Some(sort));
            // A header that shows an order must mean the same order.
            if sort.column().0 >= 0 {
                assert_eq!(crate::worker::sort_key(Some(sort.column())), sort.key());
            }
        }
        assert_eq!(HomeMode::from_index(-1), HomeMode::ShowAll);
        assert_eq!(HomeSort::from_index(99), HomeSort::Table);
    }
}
