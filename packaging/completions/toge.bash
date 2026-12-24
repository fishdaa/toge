# bash completion for toge
#
# toge accepts every flag with one or two leading dashes; completions follow
# whichever form is being typed. Keep in sync with toge-core/src/opts.rs
# (checked by scripts/tests/test_packaging.py).

_toge() {
    local cur=${COMP_WORDS[COMP_CWORD]}
    local prev=${COMP_WORDS[COMP_CWORD - 1]}
    local i name
    COMPREPLY=()

    # Everything after `--` is search text.
    for ((i = 1; i < COMP_CWORD; i++)); do
        [[ ${COMP_WORDS[i]} == -- ]] && return
    done

    if [[ $prev == -* ]]; then
        name=${prev#-}
        name=${name#-}
        case $name in
            export-csv | export-tsv | export-txt | export-efu | record-run)
                compopt -o filenames
                mapfile -t COMPREPLY < <(compgen -f -- "$cur")
                return
                ;;
            path)
                compopt -o filenames
                mapfile -t COMPREPLY < <(compgen -d -- "$cur")
                return
                ;;
            sort)
                local keys='name path size modified ext recent-change run-count' key words=
                for key in $keys; do
                    words+="$key-asc $key-desc "
                done
                mapfile -t COMPREPLY < <(compgen -W "$words" -- "$cur")
                return
                ;;
            filter)
                # Custom filters by their macros, which need no quoting.
                local file=${XDG_CONFIG_HOME:-$HOME/.config}/toge/filters.toml
                mapfile -t COMPREPLY < <(compgen -W "$(sed -n \
                    's/^macro_name = "\([a-z0-9_-]*\)"$/\1/p' "$file" 2>/dev/null)" -- "$cur")
                return
                ;;
            r | regex | o | offset | n | max-results | highlight-color)
                return
                ;;
        esac
    fi

    if ((COMP_CWORD == 1)) && [[ -n $cur && doctor == "$cur"* ]]; then
        COMPREPLY=(doctor)
        return
    fi

    # Media filters. A colon ends a word here, so values are words of their own.
    if [[ $cur == [a-z]* && $prev != : ]]; then
        mapfile -t COMPREPLY < <(compgen -W 'width: height: aspect: orientation:
            duration: artist: album: title:' -- "$cur")
        ((${#COMPREPLY[@]})) && compopt -o nospace
        return
    fi
    if [[ $prev == : && ${COMP_WORDS[COMP_CWORD - 2]} == orientation ]]; then
        mapfile -t COMPREPLY < <(compgen -W 'landscape portrait square' -- "$cur")
        return
    fi

    if [[ $cur == -* ]]; then
        local flags='regex case ww whole-word match-path diacritics offset
            max-results path filter size dm date-modified dc date-created ext extension
            sort sort-ascending sort-descending csv tsv txt efu json jsonl
            export-csv export-tsv export-txt export-efu no-header highlight
            highlight-color stream no-wait status save-db reindex record-run
            get-result-count get-total-size no-result-error
            hide-empty-search-results help version'
        local dashes=-
        [[ $cur == --* ]] && dashes=--
        mapfile -t COMPREPLY < <(compgen -P "$dashes" -W "$flags" -- "${cur#"$dashes"}")
    fi
}

complete -F _toge toge
