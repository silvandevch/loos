import gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gtk
def up(app):
    w = Gtk.ApplicationWindow(application=app, title="Python GTK 4", default_width=500, default_height=300)
    b = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
    [b.append(x) for x in (Gtk.Label(label="GTK %d.%d from Python" % (Gtk.get_major_version(), Gtk.get_minor_version())), Gtk.Entry(), Gtk.Button(label="A button"), Gtk.Spinner(spinning=True))]
    w.set_child(b); w.present()
a = Gtk.Application(); a.connect("activate", up); a.run()
