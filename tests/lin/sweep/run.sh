#!/bin/bash
# In LoOS: starts programs of apps.txt one after the other, and says on the console what became of each.
export QT_FORCE_STDERR_LOGGING=1 HOME=/home/user XDG_CONFIG_HOME=/home/user/.config LANG=C.UTF-8 PATH=/usr/bin:/bin; mkdir -p $HOME/.cache $HOME/.config $HOME/.local/share /tmp/sweep; cd $HOME
if [ -z "$DBUS_SESSION_BUS_ADDRESS" ] && [ -n "$BUS" ]; then eval "$(dbus-launch --sh-syntax 2>/dev/null)"; export DBUS_SESSION_BUS_ADDRESS; fi
[ $# -gt 0 ] || set -- $(cat /home/sweep/list)
for n in "$@"; do
    IFS='|' read -r _ _ cmd < <(grep "^$n|" /home/sweep/apps.txt)
    echo "SWEEP $n begin"
    setsid $cmd > /tmp/sweep/$n 2>&1 & p=$!
    for ((i = 0; i < ${SECS:-12}; i++)); do sleep 1; kill -0 $p 2>/dev/null || break; done
    echo "SWEEP $n shot"; sleep 1.5
    if kill -0 $p 2>/dev/null; then s=running; else wait $p; s="exit $?"; fi
    [ ${LINES_:-12} -gt 30 ] && ps -eo pid,ppid,stat,wchan:30,args 2>/dev/null | cut -c1-200 | sed "s/^/SWEEP $n | PS /"
    tail -n ${LINES_:-12} /tmp/sweep/$n | cut -c1-220 | sed "s/^/SWEEP $n | /"
    echo "SWEEP $n end $s"
    kill -TERM -- -$p 2>/dev/null; sleep 0.7; kill -KILL -- -$p 2>/dev/null; wait $p 2>/dev/null
done
echo "SWEEP over"
