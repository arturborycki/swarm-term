# Adds the line $1 to ~/.ssh/authorized_keys, once. Run on a host by `add_key`.
set -eu
umask 077
f="$HOME/.ssh/authorized_keys"
mkdir -p "$HOME/.ssh"
touch "$f"
if ! grep -qxF -- "$1" "$f"; then
    # The last line may have no end; the key would join it.
    if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then echo >>"$f"; fi
    printf '%s\n' "$1" >>"$f"
fi
