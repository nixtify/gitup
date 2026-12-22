# Sourced before the program starts. These only concern the GTK inside the AppImage, so gitup
# does not pass them on to the browser.
export GSETTINGS_SCHEMA_DIR="$APPDIR/usr/share/glib-2.0/schemas"
export GDK_PIXBUF_MODULE_FILE="$APPDIR/usr/lib/loaders.cache"
export GTK_EXE_PREFIX="$APPDIR/usr"
