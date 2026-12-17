# The host page: $1 says what to do. After find-ctl.sh.
case "$1" in
info)
    echo "kernel $(uname -sr) $(uname -m)"
    echo "uptime $(uptime | sed 's/.* up *//; s/, *[0-9]* users*,.*//; s/  */ /g')"
    ctl daemon service-status 2>/dev/null | sed -n 's/^start mode: /start /p'
    ctl daemon restore status 2>/dev/null | sed -n 's/^restore after reboot: /restore /p'
    ctl agents status --json 2>/dev/null | tr -d '\n' | sed 's/^/agents /'
    # Only a copy this app or its like installed can be replaced by it.
    if [ "$(uname -s)" = Linux ] && [ -x "$HOME/.local/share/swarm/bin/swarmd" ]; then echo; echo "ours yes"; fi
    ;;
login-on) ctl daemon install-service >/dev/null ;;
login-off) ctl daemon uninstall-service >/dev/null ;;
restore-on) ctl daemon restore on >/dev/null ;;
restore-off) ctl daemon restore off >/dev/null ;;
agents-on) ctl agents install >/dev/null ;;
esac
