"""“Search in Toge…” in the context menus of GNOME Files (Nautilus).

Needs nautilus-python. Works with its 3.0 and 4.0 interfaces.
"""

import subprocess

from gi.repository import GObject, Nautilus


class TogeSearchExtension(GObject.GObject, Nautilus.MenuProvider):
    def get_file_items(self, *args):
        """For a selection. Before 4.0, the window comes before the files."""
        files = args[-1]
        if len(files) != 1:
            return []
        return self._items(files[0], "Selection")

    def get_background_items(self, *args):
        """For the empty space of the folder that is shown."""
        return self._items(args[-1], "Background")

    def _items(self, folder, place):
        # Search results, the trash and remote places have no local path.
        path = folder.get_location().get_path() if folder.is_directory() else None
        if not path:
            return []
        item = Nautilus.MenuItem(
            name=f"TogeSearch::{place}",
            label="Search in Toge…",
            tip="Search in this folder and its subfolders",
        )
        item.connect("activate", self._search, path)
        return [item]

    def _search(self, _item, path):
        try:
            # A list of arguments: no shell reads the path.
            subprocess.Popen(
                ["toge-ui", "--in-folder", path],
                stdin=subprocess.DEVNULL,
                start_new_session=True,
            )
        except OSError as error:
            print(f"Could not start toge-ui: {error}")
