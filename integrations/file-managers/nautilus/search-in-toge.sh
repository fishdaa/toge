#!/bin/sh
# “Search in Toge” for the Scripts menu of GNOME Files (Nautilus), Nemo and Caja.
# They pass the selected names and start the script in the folder that is shown.
set -eu

if [ "$#" -eq 1 ] && [ -d "$1" ]; then
  folder=$1
else
  folder=$PWD
fi
exec toge-ui --in-folder "$folder"
