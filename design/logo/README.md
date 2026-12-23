# Folder Lookup logo files

Look at everything at once in `preview.html`. Origin and look-alike checks are in `CLEARANCE.md`. The user approved the artwork on 2026-12-23 (G3).

## Sources (edit these)

| File | Use | Colours |
|---|---|---|
| `logo.svg` | **Master**, for light backgrounds, 48 px and up | `#0a5a70`, `#e9a91c` |
| `logo-dark.svg` | Dark backgrounds, and the Windows icon from 48 px | `#2891ad`, `#ffcf66` |
| `logo-mono.svg`, `logo-mono-dark.svg` | One colour, for light and for dark backgrounds | `#14202a`, `#e7eff3` |
| `logo-small.svg` | 16 and 32 px | Same as `logo-dark.svg` |
| `logo-small-20.svg` | 20 and 40 px, and the app's title bar | Same as `logo-dark.svg` |
| `logo-small-24.svg` | 24 px | Same as `logo-dark.svg` |

- Do not put `logo.svg` on a dark background: its folder has only 2.2:1 contrast there. `logo-dark.svg` has at least 3:1 on both.
- A Windows icon cannot change with the theme, so the `.ico` always uses the dark-background colours.
- The two lower bars are holes, so the background shows through.

## Exports (never edit by hand)

| File | Content |
|---|---|
| `export\folder-lookup.ico` | 16, 20, 24, 32, 40, 48, 64, 128 and 256 px, 32-bit with transparency. 256 px is stored as PNG, the rest as bitmaps. |
| `export\logo-32.png`, `-64`, `-128`, `-256`, `-512` | Light-background colours |
| `export\logo-dark-256.png` | Dark-background colours |
| `export\window-64.rgba` | 64 x 64 raw pixels for the app window: 16,384 bytes, red-green-blue-alpha, top row first, colours not multiplied by alpha |

## Repeat the exports

In this folder, with Python 3 and Pillow (made with Python 3.13.14 and Pillow 12.2.0):

```
python export.py
```

It rewrites `export\`, then checks sizes, transparency, contrast, and that the SVG files hold no text, pictures or outside links. `python export.py --check` only checks. The script reads only simple `<path>` shapes and stops with an error on anything else.
