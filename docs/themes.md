# Themes

Every colour, corner radius, shadow, bevel, spacing and font size Mr. Ripper draws with comes from a
theme file. The seven built-in themes (`Dark`, `Light`, `Midnight`, `Vinyl`, `Fjord`, `Blossom` and
`Mr. DVD`) are JSON files in [`crates/app/themes/`](../crates/app/themes/), and anyone can add
their own: a theme is one small `.json` file you can share, or several packed in a `.zip`. A theme
can also include pictures — frames, monitor bezels, backgrounds, ornaments and disc art
([Pictures](#pictures)) — and optional UI label overrides ([Custom Labels](#custom-labels)).

> **Naming scheme safety:** Switching themes or importing a custom theme **never** changes your
> file-naming templates (**Settings → File names**), and by default **never** changes Mr. Ripper's
> standard UI labels (`Drives`, `Rips`, `Backups`, `Settings`, `Rip the film`, etc.). Turn on
> **Settings → General → Use theme's custom labels** only if you want a theme (such as `Mr. DVD`)
> to substitute its own wording.

## Using themes

- **Settings → General → Theme** shows all built-in and custom themes as live previews, with:
  - **Import Theme…**: adds a `.json` theme file or a `.zip` of theme files (and their pictures)
    and switches to it right away. **WAVEStorm (`wavestorm-theme/1`) theme `.json` files and `.zip`
    packs are also accepted** and automatically translated into native `mr-ripper-theme/1` themes
    on import.
  - **Export…**: saves the selected theme as a standalone `.json` file (pictures and any chained
    custom parents folded in) — a great starting point for your own theme.
  - **Remove**: removes the selected custom theme.
  - **Open Folder**: opens Mr. Ripper's user themes folder (`~/.config/mr-ripper/themes` on Linux,
    `~/Library/Application Support/mr-ripper/themes` on macOS, `%APPDATA%\mr-ripper\themes` on
    Windows). You can drop or edit `.json` files directly there, then press **Reload**.
- A theme that cannot be loaded (for example because the theme it extends was removed) falls back
  cleanly to `Dark` and explains why in a toast message.

## Making your own theme, step by step

1. **Start from a built-in theme.** Create a text file such as `night-shift.json` that names a
   parent in `extends` (`dark`, `light`, `midnight`, `vinyl`, `fjord`, `blossom` or `mr-dvd`) and
   overrides only what you want to change:

   ```json
   {
     "format": "mr-ripper-theme/1",
     "name": "Night Shift",
     "extends": "dark",
     "description": "Deep slate console with warm amber highlights.",
     "author": "Your Name",
     "colors": {
       "base": "#0d1218",
       "panel": "#151d26",
       "accent": "#ffcc66",
       "highlight_edge": "@accent",
       "dim": "@text*0.65"
     }
   }
   ```

   Everything you leave out comes from the theme you extend. To inspect every key and its default
   value, export `Dark` or `Mr. DVD` from **Settings → General → Export…**, or read
   [`crates/app/themes/dark.json`](../crates/app/themes/dark.json) and
   [`crates/app/themes/mr-dvd/mr-dvd.json`](../crates/app/themes/mr-dvd/mr-dvd.json).

2. **Install or live-edit it.** Press **Import Theme…** in **Settings → General**, or drop the
   `.json` file into the themes folder (**Open Folder**) and press **Reload** after edits.
   Importing a theme with the same `id` replaces the previous copy.

3. **Add pictures (optional).** Put your `.json` file and its PNG, JPEG, WebP or SVG pictures in a
   folder, reference them under `decor`, zip the folder's contents (`zip -r my-theme.zip .`), and
   import the `.zip` (or pick the `.json` directly from its folder). Importing embeds every
   referenced picture as a `data:` URL inside the stored `.json` file so the theme stands alone.

4. **Preview from the command line (optional).** You can test any theme file or `.zip` directly in
   demo mode and capture a screenshot without installing it:

   ```sh
   mr-ripper --demo --theme path/to/my-theme.json --shot preview.png
   mr-ripper --demo --theme mr-dvd --theme-labels --shot mr-dvd.png
   ```

Two complete SVG-decorated examples ship in the repository: the built-in 1980s CRT hardware theme
[`crates/app/themes/mr-dvd/`](../crates/app/themes/mr-dvd/) and the synthwave example pack
[`docs/theme-example/crt-arcade/`](theme-example/crt-arcade/).

## Writing a theme

| Field | Meaning |
|---|---|
| `format` | Always `"mr-ripper-theme/1"`. |
| `name` | Display name shown in Settings (1 to 80 characters). |
| `id` | Optional: lower-case letters, digits and `-` (cannot be `"system"` or a built-in id). Derived from `name` when omitted (`"Night Shift"` → `night-shift`). |
| `extends` | Optional parent theme id (built-in or user theme). Defaults to `"dark"`. |
| `description`, `author` | Optional metadata shown in the theme card tooltip. |
| `dark` | `true` for light ink on dark surfaces, `false` for light themes. |
| `shape` | `bevel` (classic 3-D hardware bevels, rocker switches and segmented LED progress bar), `radius`, `panel_radius`, `window_radius`, `menu_radius`, `control_height`, `window_shadow`, `popup_shadow` (shadows use `{"offset": [x, y], "blur": n, "spread": n}`). |
| `spacing` | `item` (`[x, y]`), `button_padding` (`[x, y]`), `menu_margin`. |
| `text` | Font sizes in points: `body`, `button`, `small`, `monospace`, `heading`. |
| `colors` | Map of [colour keys](#colour-keys) to colours. |
| `labels` | Optional map of [custom label keys](#custom-labels) (only used when the user enables **Use theme's custom labels**). |
| `decor` | Optional picture decorations ([Pictures](#pictures)). |
| `images` | Optional map of picture names to `data:image/...;base64,...` URLs. |

Sections merge key by key down the inheritance chain, so `"shape": {"bevel": true, "radius": 2}`
changes only those two fields.

### Colours

- `#rgb`, `#rrggbb`, or `#rrggbbaa` (alpha `00` transparent to `ff` opaque).
- `@key` references another colour key of the same theme after inheritance (so child changes flow
  through automatically).
- Either form may end with `*f` (`f` from `0` to `1`) to fade it (for example `"@text*0.65"`).
- Unknown colour keys are ignored so themes written for newer versions of Mr. Ripper still load.

### Colour keys

| Key | What it colours |
|---|---|
| `side` | Sidebar background. |
| `base` | Page background behind everything. |
| `panel` | Cards on the page and the bottom rip bar. |
| `raised` | Ordinary buttons and elevated controls. |
| `border` | Card, panel and window borders. |
| `field` | Text inputs and recessed fields. |
| `field_border` | Text field and idle control borders. |
| `hover` | Hovered rows and buttons. |
| `text` | Primary text. |
| `dim` | Secondary / quiet text. |
| `accent` | Brand highlight and primary action button fill. |
| `accent_soft` | Soft highlight fill (selected sidebar rows, segmented tabs, selection). |
| `accent_ink` | Accent-coloured text and links. |
| `on_accent` | Ink drawn over solid `accent` buttons and badges. |
| `good` | Success and verification indicator colour. |
| `warning` | Warnings and recovered-sector indicators. |
| `error` | Errors and unrecovered-sector indicators. |
| `highlight_edge` | Active selection outline and bevelled primary button trim. |
| `chrome_ink` | Ink drawn on a decorated `top_bar` (stamped header title and window buttons). |
| `window_shadow_color` | Drop shadow colour under modal windows. |
| `popup_shadow_color` | Drop shadow colour under menus and popups. |

## Custom labels

Themes may optionally include a `"labels"` object to suggest themed wording for UI sections, buttons
and statuses. Because **Use theme's custom labels** is **off by default**, Mr. Ripper keeps its
standard naming scheme unless the user explicitly turns that option on in **Settings → General**.
Custom themes never alter output file naming templates (**Settings → File names**).

Each value must be a single line of plain text (at most 180 characters). Unknown keys are ignored.

| Key | Standard default |
|---|---|
| `app_title` | `"Mr. Ripper"` |
| `drives` | `"Drives"` |
| `opened_from_disk` | `"Opened from disk"` |
| `no_drive_connected` | `"No drive is connected"` |
| `rips` | `"Rips"` |
| `backups` | `"Backups"` |
| `settings` | `"Settings"` |
| `tray_open` | `"Tray is open"` |
| `no_disc` | `"No disc"` |
| `reading_disc` | `"Reading the disc…"` |
| `read_failed` | `"Could not be read"` |
| `ripping_verb` | `"Ripping"` |
| `empty_tray_heading` | `"The tray is open"` |
| `empty_disc_heading` | `"Put a disc in"` |
| `empty_copy` | `"DVD, Blu-ray, 4K Ultra HD, audio CD or ROM game disc. It is read by itself, nothing is copied until you say so."` |
| `scanning_heading` | `"Reading the disc"` |
| `failed_heading` | `"This disc could not be read"` |
| `scene_heading` | `"On this disc"` |
| `episodes_heading` | `"Episodes"` |
| `main_film` | `"The film"` |
| `extras_note` | `"Extras, trailers and menus"` |
| `rip_film` | `"Rip the film"` |
| `rip_game` | `"Rip the game"` |
| `pull_disc_iso` | `"Pull disc ISO"` |
| `nothing_ticked` | `"Nothing ticked"` |
| `being_ripped` | `"Being ripped"` |
| `pull_iso_short` | `"Pull ISO"` |
| `backup_short` | `"Back up"` |
| `stop` | `"Stop"` |
| `waiting_drive` | `"Waiting for the drive"` |
| `speed_tier_1` | `""` (optional suffix below 3 MB/s) |
| `speed_tier_2` | `""` (optional suffix for 3–10 MB/s) |
| `speed_tier_3` | `""` (optional suffix for 10–25 MB/s) |
| `speed_tier_4` | `""` (optional suffix at ≥ 25 MB/s) |
| `rips_empty_heading` | `"Nothing has been ripped yet"` |
| `rips_empty_copy` | `"Pick a disc on the left and press Rip. Several can wait here; each drive works through its own."` |
| `rips_empty_link` | `"Go to the disc"` |
| `backups_subtitle` | `"Copies of whole discs. Rip from them whenever you like, without the disc."` |
| `backups_empty_heading` | `"No backups yet"` |
| `about_tagline` | `""` (hidden when empty) |

## Pictures

A theme can decorate the window with PNG, JPEG, WebP or SVG artwork using `"decor"` and `"images"`
(or bundled together inside a `.zip` file or folder):

| `decor` key | What it draws |
|---|---|
| `window` | Nine-slice frame around the outer window edge. |
| `top_bar` | Nine-slice frame over the top chrome strip (also enables stamped `app_title` in `chrome_ink`). |
| `sidebar_frame` | Nine-slice frame around the sidebar. |
| `page_frame` | Nine-slice frame around the main page viewport (for example, a CRT monitor bezel). |
| `bottom_bar` | Nine-slice frame over the bottom rip bar. |
| `panel` | Nine-slice frame around cards on the page. |
| `button` | Nine-slice frame around push buttons. |
| `backdrop` | Background picture behind the main page (capped at 50% opacity so text stays readable). |
| `sidebar` | Background picture behind the sidebar (capped at 50% opacity). |
| `disc` | Circular artwork clipped inside the disc graphic (`{"image": "...", "opacity": 0.96}`). |
| `ornaments` | List of pictures pinned to `"window"`, `"top-bar"`, `"sidebar"`, `"panel"`, `"page"` or `"bottom-bar"` at any anchor (`top-left`, `top`, `top-right`, `left`, `center`, `right`, `bottom-left`, `bottom`, `bottom-right`), with `size`, `offset` and `opacity`. |

A **frame** (`window`, `top_bar`, `sidebar_frame`, `page_frame`, `bottom_bar`, `panel`, `button`)
uses CSS-style nine-slice parameters: `slice` (single number or `[l, t, r, b]` in picture
pixels/SVG units), optional `width`, `outset`, `opacity` (`0..1`) and `center` (`true`/`false`).

A **background** (`backdrop`, `sidebar`) accepts `mode` (`"tile"`, `"stretch"` or `"cover"`),
`scale` (`0.05..8.0`) and `opacity` (`0..1`).

**Safety limits:** At most 64 pictures per theme, 1 MB per picture, 2048 px on a side and 4 million
pixels per raster image, 16 MB per theme JSON, and 32 MB unpacked per `.zip`. SVG pictures are
rendered with zero external file/URL/image loading and without system font access (convert SVG text
to paths).
