#!/usr/bin/env bash
# A host to test the iPad app against, in the OrbStack Linux machine (SWARM_LINUX_MACHINE,
# default "swarm-test"): an sshd of its own on port 2222, which accepts only the keys given here
# and gives swarmd its own runtime and state folders, so it never meets the machine's real
# daemon or sessions. Needs swarmd installed there.
#
# Usage: scripts/test-host.sh start | authorize '<public key line>' | run <command…> | stop
#   run: a command with the test daemon's folders, such as `run swarmctl list`
set -euo pipefail
MACHINE="${SWARM_LINUX_MACHINE:-swarm-test}"

on_host() {
    set -euo pipefail
    local d="$HOME/swarm-ipad-test" bin="$HOME/.local/share/swarm/bin"
    export SWARM_RUNTIME_DIR="$d/run" SWARM_STATE_DIR="$d/state" PATH="$bin:$PATH"
    case "$1" in
    start)
        mkdir -p "$d/etc" "$d/run" "$d/state"
        chmod 700 "$d" "$d/etc" "$d/run" "$d/state"
        [ -f "$d/etc/host_key" ] || ssh-keygen -q -t ed25519 -N "" -f "$d/etc/host_key"
        touch "$d/etc/authorized_keys"
        chmod 600 "$d/etc/authorized_keys"
        cat >"$d/etc/sshd_config" <<CONF
Port 2222
HostKey $d/etc/host_key
PidFile $d/sshd.pid
AuthorizedKeysFile $d/etc/authorized_keys
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
AllowUsers $USER
# The tests connect without logging in often enough to be shut out for a while.
PerSourcePenalties no
SetEnv SWARM_RUNTIME_DIR=$d/run SWARM_STATE_DIR=$d/state
CONF
        if ! { [ -f "$d/sshd.pid" ] && kill -0 "$(cat "$d/sshd.pid")" 2>/dev/null; }; then
            /usr/sbin/sshd -f "$d/etc/sshd_config" -E "$d/sshd.log"
        fi
        echo "$USER@$(hostname -I | cut -d' ' -f1) port 2222"
        ssh-keygen -lf "$d/etc/host_key.pub"
        ;;
    authorize)
        grep -qxF "$2" "$d/etc/authorized_keys" || printf '%s\n' "$2" >>"$d/etc/authorized_keys"
        ;;
    run)
        shift
        "$@"
        ;;
    stop)
        swarmd stop || true
        [ -f "$d/sshd.pid" ] && kill "$(cat "$d/sshd.pid")" || true
        ;;
    *)
        echo "usage: test-host.sh start | authorize '<key line>' | run <command…> | stop" >&2
        exit 2
        ;;
    esac
}

orb -m "$MACHINE" bash -c "$(declare -f on_host)"$'\n''on_host "$@"' test-host "${@:-help}"
