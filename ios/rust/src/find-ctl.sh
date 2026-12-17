# Defines `ctl`: the user's `swarmctl`, as `swarmd` is found when connecting.
ctl() {
    for p in "$HOME/.local/share/swarm/bin/swarmctl" "$(command -v swarmctl)" \
        /opt/homebrew/bin/swarmctl /usr/local/bin/swarmctl \
        /Applications/Swarm.app/Contents/MacOS/swarmctl "$HOME/Applications/Swarm.app/Contents/MacOS/swarmctl"; do
        if [ -x "$p" ]; then
            "$p" "$@"
            return
        fi
    done
    echo "swarmctl isn't installed on the host" >&2
    return 127
}
