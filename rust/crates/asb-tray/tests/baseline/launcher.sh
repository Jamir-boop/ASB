#!/bin/sh
# Writes what a started program sees: its arguments, environment, files, and signals.
# Its own shell reads the signals: dash blocks them all while it starts a child, so a child can read the mask of that moment.
signals=
while IFS= read -r line; do case $line in Sig[BI]*) signals="$signals$line
"; esac; done < /proc/$$/status
dir=$(cd "$(dirname "$0")" && pwd)
(ls -l /proc/$$/fd > "$dir/files-$$")
{ tr '\0' '\n' < /proc/$$/cmdline; echo "--"; tr '\0' '\n' < /proc/$$/environ; echo "--"
sed -n 's/.* \([0-9]*\) -> /\1 /p' "$dir/files-$$"; echo "--"; printf %s "$signals"; } > "$dir/part-$$"
mv "$dir/part-$$" "$dir/launch-$$"
