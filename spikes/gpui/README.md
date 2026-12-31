# GPUI spike

A table with 100,000 rows, a text filter and shortcuts (`Ctrl+F`, `Esc`, `F`, `Ctrl+Q`) on `gpui-kit` 1.2.0 and `gpui` 0.3.0.

```sh
cargo run --release              # window
cargo run --release -- --bench   # moves by 83 rows each frame, result after 4 s
cargo build --features driver && ./screenshot.sh out.png   # picture of the window (X11, ImageMagick, xdotool)
```

![Window of the spike](screenshot.png)

The picture is of the running window through XWayland. The log confirms that it runs on native Wayland, but there is no picture of that: GNOME does not let an app silently capture windows, and GPUI 0.3.0 has no `render_to_image` on Linux.
