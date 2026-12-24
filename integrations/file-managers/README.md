# File manager context menus

“Search in Toge…” in the context menu of a folder opens `toge-ui` with a search in that
folder and its subfolders. Each of these runs `toge-ui --in-folder <folder>` and passes the
folder as one argument, so any name works except one with a quotation mark (`"`), which
Toge's query syntax cannot express.

`toge-ui` has to be on the `PATH` of your session. After `scripts/install.sh`, that means
that `~/.local/bin` is on it.

The commands below are for a checkout of this repository, from its root.

## KDE Dolphin

Nothing to do: the packages and `install.sh` install the
[service menu](../../packaging/integration/toge-search.desktop). To add it by hand:

```bash
install -Dm755 packaging/integration/toge-search.desktop \
  ~/.local/share/kio/servicemenus/toge-search.desktop
```

It has to be executable there, or Dolphin ignores it.

## GNOME Files (Nautilus)

With `nautilus-python` (Debian and Ubuntu: `python3-nautilus`; Arch: `python-nautilus`),
the entry is in the menu itself, for a folder and for the empty space of the folder shown:

```bash
install -Dm644 integrations/file-managers/nautilus/toge_search.py \
  ~/.local/share/nautilus-python/extensions/toge_search.py
nautilus -q
```

Without it, use the script, which appears under **Scripts**:

```bash
install -Dm755 integrations/file-managers/nautilus/search-in-toge.sh \
  "$HOME/.local/share/nautilus/scripts/Search in Toge"
```

The script also works in Nemo (`~/.local/share/nemo/scripts`) and Caja
(`~/.config/caja/scripts`).

## XFCE Thunar

In Thunar, choose **Edit → Configure custom actions…** and add an action:

| Field | Value |
| --- | --- |
| Name | `Search in Toge…` |
| Command | `toge-ui --in-folder %f` |
| Appears if selection contains | Directories only, file pattern `*` |

Do not put quotes around `%f`; Thunar adds them.

Or copy the `<action>` element of [toge-search.xml](thunar/toge-search.xml) into the
`<actions>` of `~/.config/Thunar/uca.xml`, then run `thunar -q`. If you have no `uca.xml`
yet, copy the whole file. Do not overwrite an existing one: it holds your other actions.
