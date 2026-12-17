# Keeps its input as a file of the app's own naming, with the ending $1, if all $2 bytes of it
# arrived. Prints its path. Files are removed after a week.
set -eu
umask 077
dir="$HOME/.cache/swarm/paste"
mkdir -p "$dir"
find "$dir" -type f -mtime +7 -exec rm -f {} +
tmp=$(mktemp "$dir/XXXXXXXXXX")
trap 'rm -f "$tmp"' EXIT
cat >"$tmp"
[ "$(wc -c <"$tmp" | tr -d ' ')" = "$2" ] || { echo "the upload was cut short" >&2; exit 1; }
mv "$tmp" "$tmp.$1"
echo "$tmp.$1"
