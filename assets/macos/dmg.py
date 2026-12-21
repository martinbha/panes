"""Finder layout used by dmgbuild on both Mac architectures."""

app = defines["app"]
files = [app]
symlinks = {"Applications": "/Applications"}
icon = app + "/Contents/Resources/Panes.icns"
background = defines["background"]
window_rect = ((160, 160), (640, 380))
icon_size = 112
text_size = 14
icon_locations = {"Panes.app": (156, 194), "Applications": (484, 194)}
