#!/bin/sh

if [ -f "/userdata/rustkvm/devmode.enable" ]; then
	mkdir -p /userdata/dropbear/etc
	mkdir -p /userdata/dropbear/.ssh
	ln -sfn /userdata/dropbear/etc /etc/dropbear
	ln -sfn /userdata/dropbear/.ssh /root/.ssh
	# Called on every app start: leave a running daemon alone instead of
	# failing with "Address already in use".
	# Logs to syslog: with -E the daemon keeps the caller's stderr open, and
	# the app waiting for this script ran into its timeout.
	if ! pidof dropbear >/dev/null 2>&1; then
		dropbear -R -p 0.0.0.0:22 -P /run/dropbear.pid -s
	fi
else
	# Kill Dropbear if it's already running
	killall dropbear >/dev/null 2>&1 || true
fi
