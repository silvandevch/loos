#!/bin/bash
# The message bus and the network interfaces, through the usual programs. LINUX=1: on a real Linux.
bad=0; has() { local want=$1 got; shift; got=$(timeout 10 "$@" 2>&1); [[ $got == *"$want"* ]] || { bad=1; echo "bus: no '$want' in '${got:0:300}' from: $*"; }; }
S="gdbus call --session --timeout 5 -d org.freedesktop.DBus -o /org/freedesktop/DBus -m org.freedesktop.DBus"
has "org.freedesktop.DBus" $S.ListNames
has "true" $S.NameHasOwner org.freedesktop.Notifications
has "NameHasNoOwner" $S.GetNameOwner org.no.Such
has "ServiceUnknown" gdbus call --session --timeout 5 -d org.no.Such -o / -m org.no.Such.Do
has "RequestName" gdbus introspect --session -d org.freedesktop.DBus -o /org/freedesktop/DBus
has "'body'" gdbus call --session -d org.freedesktop.Notifications -o /org/freedesktop/Notifications -m org.freedesktop.Notifications.GetCapabilities
has "<uint32" gdbus call --session -d org.freedesktop.portal.Desktop -o /org/freedesktop/portal/desktop -m org.freedesktop.portal.Settings.Read org.freedesktop.appearance color-scheme
has "string" dbus-send --session --print-reply --dest=org.freedesktop.DBus / org.freedesktop.DBus.GetId
has "org.freedesktop.DBus" dbus-send --system --print-reply --dest=org.freedesktop.DBus / org.freedesktop.DBus.ListNames
has "()" gdbus call --session --timeout 8 -d ca.desrt.dconf -o /ca/desrt/dconf -m org.freedesktop.DBus.Peer.Ping   # a service that starts for it
python3 - <<'P' || bad=1
import gi, sys
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib
X = "<node><interface name='a.b.C'><method name='Twice'><arg type='s' direction='in'/><arg type='s' direction='out'/></method><signal name='Said'><arg type='s'/></signal></interface></node>"
loop, seen = GLib.MainLoop(), []
def handle(c, sender, path, iface, member, args, inv):
    c.emit_signal(None, path, iface, "Said", GLib.Variant("(s)", (args[0],))); inv.return_value(GLib.Variant("(s)", (args[0] * 2,)))
def bus(c, name): c.register_object("/x", Gio.DBusNodeInfo.new_for_xml(X).interfaces[0], handle, None, None)
def ready(c, name):
    o = Gio.bus_get_sync(Gio.BusType.SESSION); o = Gio.DBusConnection.new_for_address_sync(Gio.dbus_address_get_for_bus_sync(Gio.BusType.SESSION), Gio.DBusConnectionFlags(9), None, None)
    o.signal_subscribe("a.b.Test", "a.b.C", "Said", None, None, 0, lambda *a: seen.append(a[5][0]))
    o.call("a.b.Test", "/x", "a.b.C", "Twice", GLib.Variant("(s)", ("ab",)), None, 0, 5000, None, lambda c, r: (seen.append(c.call_finish(r)[0]), GLib.timeout_add(200, loop.quit)))
Gio.bus_own_name(Gio.BusType.SESSION, "a.b.Test", 0, bus, ready, None); GLib.timeout_add(6000, loop.quit); loop.run()
sorted(seen) == ["ab", "abab"] or sys.exit(print("bus: a call and a signal between programs:", seen))
P
has "LOOPBACK" ip link; has "127.0.0.1/8" ip addr; has "src" ip route get 8.8.8.8
[ -n "$LINUX" ] || has "default via 10.0.2.2" ip route
python3 -c 'import socket; assert "lo" in [n for _, n in socket.if_nameindex()] and socket.if_nametoindex("lo") == 1' || bad=1
[ $bad = 0 ] && echo "bus: all ok"
exit $bad
