import gi, sys
gi.require_version("Gtk", "4.0"); gi.require_version("WebKit", "6.0")
from gi.repository import Gtk, WebKit
def up(app):
    w = Gtk.ApplicationWindow(application=app, title="WebKit", default_width=700, default_height=420); v = WebKit.WebView()
    v.connect("load-changed", lambda v, e: print("load", e.value_nick, flush=True)); v.connect("web-process-terminated", lambda v, r: print("web process ended:", r.value_nick, flush=True))
    v.load_html("<body style='background:#246;color:white;font:28px sans-serif'><h1>WebKit on LoOS</h1><p id=p></p><script>p.textContent = 'JavaScript: ' + [1,2,3].map(x => x * x)</script>", None); w.set_child(v); w.present()
a = Gtk.Application(); a.connect("activate", up); a.run()
