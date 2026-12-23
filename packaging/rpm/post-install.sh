# daemun %post ($1: 1 = install, 2 = upgrade; docs/DESIGN.md §14.3). The service accounts and
# their data folders (0700), then on install: enable and start daemun. daemun-agent is
# installed but not enabled; an agent first needs `daemun-agent enroll`.
for account in daemun daemun-agent; do
    if ! getent passwd "$account" >/dev/null; then
        # A real shell: SSH shell sessions run as this account, with its $SHELL.
        useradd --system --user-group --home-dir /var/lib/$account --no-create-home \
            --shell /bin/sh --comment "Daemun service" "$account" || :
    fi
    if [ ! -d "/var/lib/$account" ]; then
        install -d -o "$account" -g "$account" -m 0700 "/var/lib/$account" || :
    fi
done
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
    if [ "$1" -eq 1 ]; then
        systemctl enable --now daemun.service >/dev/null 2>&1 || :
        echo "daemun: SFTP on port 2222, web console on http://127.0.0.1:8022 (this machine only)"
        echo "daemun: for the first console login, get a one-time code with: sudo -u daemun daemun admin setup-code"
        echo "daemun: data and config.toml: /var/lib/daemun, logs: journalctl -u daemun"
    elif systemctl is-enabled --quiet daemun.service; then
        # Upgrade: the old package's %postun restarts a running service only.
        systemctl start daemun.service >/dev/null 2>&1 || :
    fi
elif [ "$1" -eq 1 ]; then
    # No running systemd (image build, chroot): enable for the next boot only.
    systemctl enable daemun.service >/dev/null 2>&1 || :
fi
exit 0
