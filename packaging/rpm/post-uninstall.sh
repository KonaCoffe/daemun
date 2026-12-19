# daemun %postun ($1: 0 = removal, 1 = upgrade). /var/lib/daemun, /var/lib/daemun-agent and
# the service accounts are kept.
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
    if [ "$1" -ge 1 ]; then
        systemctl try-restart daemun.service daemun-agent.service >/dev/null 2>&1 || :
    fi
fi
exit 0
