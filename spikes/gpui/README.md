# GPUI spike

Tabulka se 100 000 řádky, textový filtr a zkratky (`Ctrl+F`, `Esc`, `F`, `Ctrl+Q`) na `gpui-kit` 1.2.0 a `gpui` 0.3.0.

```sh
cargo run --release              # okno
cargo run --release -- --bench   # posun o 83 řádků každý snímek, výsledek po 4 s
cargo build --features driver && ./screenshot.sh out.png   # snímek okna (X11, ImageMagick, xdotool)
```

![Okno spiku](screenshot.png)

Snímek je z běžícího okna přes XWayland. Běh na nativním Waylandu potvrzuje log, snímek z něj není: GNOME nedovolí aplikaci tiše snímat okna a GPUI 0.3.0 nemá na Linuxu `render_to_image`.
