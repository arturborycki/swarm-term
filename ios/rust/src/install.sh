# Installs swarmd for this user: $1 is where the archives are, $2 the version, $3 and $4 the
# SHA-256 of the x86_64 and aarch64 ones. Run on a host by `install_daemon`, which is only
# offered where swarmd is missing.
set -eu
case "$(uname -s) $(uname -m)" in
"Linux x86_64") arch=x86_64 sum=$3 ;;
"Linux aarch64" | "Linux arm64") arch=aarch64 sum=$4 ;;
Darwin*) echo "This host is a Mac: install Swarm there, or run brew install arturborycki/swarm/swarmd." >&2; exit 1 ;;
*) echo "There's no swarmd for $(uname -s) on $(uname -m)." >&2; exit 1 ;;
esac
umask 077
to="$HOME/.local/share/swarm"
mkdir -p "$to/bin"
tmp="$(mktemp -d "$to/install.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
url="$1/swarmd-$2-linux-$arch.tar.gz"
if command -v curl >/dev/null; then
    curl -fsSL --max-time 90 -o "$tmp/a.tar.gz" "$url"
elif command -v wget >/dev/null; then
    wget -q -T 30 -O "$tmp/a.tar.gz" "$url"
else
    echo "The host has neither curl nor wget." >&2
    exit 1
fi
if ! echo "$sum  $tmp/a.tar.gz" | sha256sum -c - >/dev/null 2>&1; then
    echo "The download isn't the expected file, so it wasn't installed." >&2
    exit 1
fi
mkdir "$tmp/bin"
tar -xzf "$tmp/a.tar.gz" -C "$tmp/bin"
"$tmp/bin/swarmd" --version
for b in swarm-shim swarmctl swarmd; do mv -f "$tmp/bin/$b" "$to/bin/$b"; done
