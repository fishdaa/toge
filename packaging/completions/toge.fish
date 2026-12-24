# fish completion for toge
#
# toge accepts every flag with one or two leading dashes, so each long flag is
# declared both ways (-o and -l). Keep in sync with toge-core/src/opts.rs
# (checked by scripts/tests/test_packaging.py).

set -l sort_keys {name,path,size,modified,ext,recent-change,run-count}-{asc,desc}

# Custom filters by their macros, which need no quoting.
function __toge_filters
    set -l config $XDG_CONFIG_HOME
    test -n "$config"; or set config $HOME/.config
    sed -n 's/^macro_name = "\([a-z0-9_-]*\)"$/\1/p' $config/toge/filters.toml 2>/dev/null
end

complete -c toge -f
complete -c toge -n __fish_is_first_token -a doctor -d 'Check the daemon, index, watcher, and desktop integration'

# Media filters in the search text
complete -c toge -a 'width:' -d 'Image or video width in pixels'
complete -c toge -a 'height:' -d 'Image or video height in pixels'
complete -c toge -a 'aspect:' -d 'Width compared with height, such as 16:9'
complete -c toge -a 'orientation:landscape orientation:portrait orientation:square' -d 'Image or video orientation'
complete -c toge -a 'duration:' -d 'Length of audio or video'
complete -c toge -a 'artist:' -d 'Artist in audio or video tags'
complete -c toge -a 'album:' -d 'Album in audio or video tags'
complete -c toge -a 'title:' -d 'Title in audio or video tags'

# Search
complete -c toge -s r -o regex -l regex -x -d 'Regex search'
complete -c toge -s i -o case -l case -d 'Match case'
complete -c toge -s w -o ww -l ww -o whole-word -l whole-word -d 'Match whole word'
complete -c toge -s p -o match-path -l match-path -d 'Match full path'
complete -c toge -s a -o diacritics -l diacritics -d 'Accepted for compatibility'
complete -c toge -s o -o offset -l offset -x -d 'Start from result n'
complete -c toge -s n -o max-results -l max-results -x -d 'Maximum number of results'
complete -c toge -o path -l path -x -a '(__fish_complete_directories)' -d 'Restrict results to a path'
complete -c toge -o filter -l filter -x -a '(__toge_filters)' -d 'Search within a custom filter'
complete -c toge -s s -d 'Sort by path'
complete -c toge -o sort -l sort -x -a "$sort_keys" -d 'Sort by key'
complete -c toge -o sort-ascending -l sort-ascending -d 'Sort in ascending order'
complete -c toge -o sort-descending -l sort-descending -d 'Sort in descending order'
complete -c toge -o stream -l stream -d 'Stream results in index order'

# Output
complete -c toge -o size -l size -d 'Accepted for compatibility'
complete -c toge -o dm -l dm -o date-modified -l date-modified -d 'Accepted for compatibility'
complete -c toge -o dc -l dc -o date-created -l date-created -d 'Accepted for compatibility'
complete -c toge -o ext -l ext -o extension -l extension -d 'Accepted for compatibility'
complete -c toge -o csv -l csv -d 'CSV output'
complete -c toge -o tsv -l tsv -d 'TSV output'
complete -c toge -o txt -l txt -d 'Plain text output'
complete -c toge -o efu -l efu -d 'EFU-style output'
complete -c toge -o json -l json -o jsonl -l jsonl -d 'JSON Lines output'
complete -c toge -o export-csv -l export-csv -r -F -d 'Write CSV results to a file'
complete -c toge -o export-tsv -l export-tsv -r -F -d 'Write TSV results to a file'
complete -c toge -o export-txt -l export-txt -r -F -d 'Write plain text results to a file'
complete -c toge -o export-efu -l export-efu -r -F -d 'Write EFU-style results to a file'
complete -c toge -o no-header -l no-header -d 'Omit the header row'
complete -c toge -o highlight -l highlight -d 'Highlight matches with ANSI colors'
complete -c toge -o highlight-color -l highlight-color -x -d 'ANSI color number for highlights'
complete -c toge -o no-wait -l no-wait -d 'Exit with code 10 instead of waiting for the index'

# Totals, daemon, and info
complete -c toge -o get-result-count -l get-result-count -d 'Print only the number of matches'
complete -c toge -o get-total-size -l get-total-size -d 'Print only the total size of the matches'
complete -c toge -o no-result-error -l no-result-error -d 'Exit with code 9 when nothing matches'
complete -c toge -o hide-empty-search-results -l hide-empty-search-results -d 'Print nothing when there are no results'
complete -c toge -o status -l status -d 'Show daemon status'
complete -c toge -o save-db -l save-db -d 'Force the daemon to save its index'
complete -c toge -o reindex -l reindex -d 'Force the daemon to rebuild its index'
complete -c toge -o record-run -l record-run -r -F -d 'Count a file or folder as opened'
complete -c toge -s h -o help -l help -d 'Show help'
complete -c toge -s v -o version -l version -d 'Show version'
