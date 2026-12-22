# deepdive

A desktop app for Windows, macOS and Linux that searches your photos and videos on a NAS - above all by
camera, date and GPS, and by any EXIF and IPTC field. Folders are grouped into *Spaces* and indexed
recursively; the index lives in a local SQLite file (the default) or in PostgreSQL, and can be moved
between the two.

## Features

- Search by camera, lens, exposure, date, GPS area and any EXIF, IPTC or XMP field; free text over file names,
  descriptions and keywords; a search form with tabs for content, location, rights, technical and file data;
  saved searches.
- Photos (JPEG, PNG, GIF, WebP, TIFF, HEIC, many RAW formats) and videos (with ffprobe); RAW files can be hidden
  with one click.
- Result grid with thumbnails or a list; details column with every metadata field of a file.
- Lightbox: a double click shows a picture large; the arrow keys or a click beside it page through the hits, the
  mouse wheel zooms in, F fits it. Videos open in the default player. Mark pictures: Space gives stars, 1 to 5 give
  that many, 6 to 9 and 0 give a colour; stars and colours show in the grid and the list and are search filters.
- Map of the photos with GPS: clusters, drag to pan, wheel to zoom, Shift-drag to select an area.
- Spaces that group folders; recursive indexing from the app (manual, at start, at an interval) with progress.
  deepdive writes into your media folders only in edit mode (see Usage), never otherwise.
- Optional edit mode: edit the IPTC fields of JPEG files, one file or many at once.
- Local SQLite index or a shared PostgreSQL index; moving between the two from the app.
- 12 languages (German and English reviewed, ten machine translated), light and dark theme.
- One running copy: starting deepdive again brings the open window to the front.
- Update check against GitHub releases; nothing is installed without your click.

## Screenshots

![Thumbnail grid in the dark theme](docs/screenshots/grid-dark.png)

![Map of the photos with GPS (light theme)](docs/screenshots/map-light.png)

![All fields of one photo (dark theme)](docs/screenshots/details-dark.png)

![The full search form (light theme)](docs/screenshots/filters-light.png)

The pictures show made-up demo data. `cargo run --release -p deepdive -- --demo` starts the app on such an index
(in memory, nothing is written, no network access); `--screenshot <DIR>` takes the pictures of the list, grid, map,
details, filters, lightbox and settings in the light and the dark theme and exits. The files in `docs/screenshots`
were made with `cargo run --release -p deepdive -- --screenshot docs/screenshots --lang en`.

## Install

Downloads are on the [releases page](https://github.com/voidNK/deepdive/releases).

- **Windows:** run `deepdive-v<version>-windows-x86_64-setup.exe`. It installs for the current user only (no
  administrator rights) and offers an optional desktop shortcut. A `.zip` with the plain program is there as well.
- **macOS:** open `deepdive-v<version>-macos-arm64.dmg` (Apple silicon) or `...-macos-x86_64.dmg` (Intel) and drag
  deepdive to Applications. The app carries only an ad-hoc signature, not one from an Apple developer account. On the
  first start macOS may refuse it: open System Settings, Privacy & Security, and choose "Open anyway" (German:
  "Trotzdem öffnen").
- **Linux:** unpack `deepdive-v<version>-linux-x86_64.tar.gz` and run `deepdive` from the folder. It needs GTK 3 and
  the usual desktop libraries.

ffmpeg and ffprobe are not part of the download. Install them separately (they are needed for video and HEIC
thumbnails and for reading video metadata) and, if they are not on the `PATH`, enter their location in the settings.

**Updates.** On start deepdive asks GitHub whether a newer release exists (switch this off in the settings). It
never installs anything without your click; the download is checked against the SHA-256 value GitHub publishes for
it. `deepdive --update` does the same from the command line.

## Build and run

Requires a recent Rust toolchain (edition 2024).

```sh
cargo test
cargo run
```

## Storage

The index (file metadata, search data and thumbnails) lives in one of two places.

- **SQLite** is the default: one local file, no setup.
- **PostgreSQL** (version 13 or newer) is for a shared index on a server. The database must use a UTF-8 locale
  (deepdive checks that `lower()` folds non-ASCII letters and refuses to start otherwise). No extensions are needed.
  deepdive creates its tables in one schema: `public` by default, or any other name you configure (created if
  missing).

The connection setting `sslmode` has three values:

- `disable`: plain TCP, no encryption.
- `require`: the connection is encrypted, but the server certificate is not checked. This protects against
  eavesdropping, not against a man-in-the-middle.
- `verify-full`: encrypted; the certificate chain is checked against the system root certificates and the host
  name must match.

A role that may only read and write data (no DDL rights) is enough for daily use, once the schema has been
initialised by a role that owns it (the first connection of an owner creates the tables). Such a role needs these
rights (replace `deepdive` by your schema and `deepdive_app` by the role):

```sql
GRANT USAGE ON SCHEMA deepdive TO deepdive_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA deepdive TO deepdive_app;
-- identity columns: inserting rows and moving an index into this database (setval) need the sequences
GRANT USAGE, UPDATE ON ALL SEQUENCES IN SCHEMA deepdive TO deepdive_app;
```

**Moving the index** between the backends copies every table with its ids, rebuilds the search index in the target
and compares the row counts. The source is never modified, so the old index stays intact until you delete it
yourself. The copy refuses to run while some folder is being indexed or when source and target are the same index,
and a non-empty target is only replaced when you say so.

## Thumbnails

deepdive makes a small JPEG preview (longest edge 320 px) of each photo and video. Previews of JPEG, PNG, GIF, WebP
and TIFF files are made without help. For videos and HEIC photos, put `ffmpeg` next to `ffprobe` (or set its path in
the settings); without it these files get a placeholder. RAW videos (braw, r3d, crm, ari) are indexed with name, size
and date and always get the placeholder: ffmpeg cannot read them.

## Usage

1. **Create a space.** A *space* groups folders (for example "Holidays" or "Work"). Click "+ New space" in the left
   column and give it a name. Spaces only organise the index; nothing on disk changes.
2. **Add a folder.** Select the space and click "Add folder …". deepdive indexes the folder and its subfolders
   (file name, EXIF, IPTC and video metadata, thumbnails). Indexing never writes into your media folders. A folder that is
   part of several spaces is indexed once. Use "Index now" to scan again; the settings can also index at start and
   at an interval. While a run is going, the top bar shows its progress; click it for details.
3. **Search.** Type in the top bar to search names, descriptions and keywords. The filters in the left column
   narrow the results by type (RAW files can be hidden), camera, date, GPS and more; "+ more filters …" opens the full
   form: its tabs hold every IPTC field, lens, exposure, file and tag conditions, the star and colour marks you gave,
   etc., and show how many filters each one sets.
   "Save as …" keeps a search for later. The results come as a grid or a list; select a file to see all its metadata
   (including every raw field) on the right, open it, show it in the file manager, or search for similar files.
4. **Settings.** Language, appearance, indexing options, the paths of `ffprobe` and `ffmpeg`, the storage
   location and the connections (mail, Ollama, Anthropic). Changes are saved at once.
5. **Move the index.** Under "Storage" choose another SQLite file or a PostgreSQL database, test the connection and
   click "Move the index there". The old index stays untouched until you confirm that it may be deleted.
6. **Edit IPTC (optional).** Edit mode is off by default; deepdive then never writes into a media file. Switch it on
   in Settings (General), and every JPEG gets an "Edit" button in the details and the lightbox (key E). The editor
   opens in an area below the results (drag its top edge to make it higher); the grid stays usable, and while you
   have not changed anything the editor follows the selected file. Change the fields and click "Save"; deepdive
   writes the IPTC/XMP metadata into the file and updates the index. Only JPEG files and only IPTC/XMP metadata are
   written, the image data stays untouched; other formats show "Edit" as not editable. The composite fields
   (creator contact, copyright owner, location shown, location created) are shown read-only.
   - *Find place.* For a picture with a GPS position, "Find place from GPS" on the Location tab asks
     geo.praeviso.de for the place and fills sublocation, city, region, country and country code (a field the
     answer leaves out is emptied). Only the coordinates and the language are sent, only on that click; nothing is
     written until you click "Save".
   - *Several files.* Ctrl-click and Shift-click select several files, Ctrl+A selects all hits of the search, Esc
     clears the selection. "Edit N files" can add or remove keywords, persons and supplemental categories and set or
     clear the other fields. "Apply" asks for confirmation, shows the progress, can be cancelled, and ends with a
     summary of the files that were saved and those that were not.
   - *Safety.* deepdive writes a temporary file next to the original, checks it and only then replaces the original.
     If anything fails, the original stays untouched. If a file changed since deepdive last indexed it (the editor is
     filled from the index), it is refused: update the index of its folder first. A file whose metadata has not been
     read yet cannot be edited. Lists only gain or lose the entries you added or removed. A symbolic link is followed
     and the file it points to is edited. The original is replaced by the new file, so on network shares its
     creation time and permissions may change. There is no undo: the old values are gone once saved, so keep a
     backup of files you care about.
7. **Log file.** deepdive writes `deepdive.log` (at most 1 MiB, then `deepdive.log.1`) into its data folder. The
   "i" button in the top bar shows the exact path and opens the folder.

**Keychain.** The PostgreSQL password is never written to the configuration file. If you ask for it, deepdive
stores it in the system's keychain (Windows Credential Manager, macOS Keychain, Secret Service on Linux). Without
a working keychain you are asked for the password at each start.

### Map

The map shows the photos with GPS as clusters (the number is the count of files); click a cluster to zoom in
on it and a single dot to select that file, drag to pan, use the wheel to zoom, Shift-drag to draw an area that
becomes the GPS filter.

**Privacy.** The map tiles are off by default; without them the map shows only the clusters on a plain surface. If
you switch on "Load map tiles from the internet" in the settings, deepdive fetches tiles from the tile server (by
default `tile.openstreetmap.org`). That server sees your IP address and which area you look at. Tiles are kept in a
size-limited cache in the data folder (the limit and "Clear map cache" are in the settings). You can enter another
tile server URL with `{z}`, `{x}` and `{y}`; mind its usage policy. The map data are (c) OpenStreetMap
contributors, shown as an attribution on the map.

### Connections

The "Connections" page of the settings holds the outgoing mail server (SMTP: server, port, STARTTLS / TLS / no
encryption, user, sender), a local Ollama server (address, model) and the Anthropic API (key, model). The SMTP
password and the Anthropic API key are stored only in the system keychain (accounts `smtp` and `anthropic` of the
service `deepdive`), never in the configuration file; a stored secret is never shown again, only "Saved" with
"Replace" and "Remove". The other fields go to `config.json`. Without a working keychain the secret fields are
locked and nothing is stored elsewhere. deepdive contacts these servers only when you click "Check connection":
the mail check logs in and out without sending a mail, the Ollama and Anthropic checks fetch the list of models.
Certificates are always verified; self-signed certificates are not accepted.

### Command line

```
deepdive [OPTIONS]

  --demo                 run on a made-up index in memory; nothing is written, nothing goes over the network
  --demo-files <N>       number of files of the demo index (default 5000)
  --screenshot <DIR>     take the screenshots of the manual into DIR and exit (implies --demo)
  --delay <SECONDS>      pause before each screenshot (default 1)
  --lang <CODE>          language of the demo or the screenshots (de, en, es, fr, pt, it, nl, pl, ru, tr, ja, zh)
  --update               look for a newer version and install it
  -V, --version          print the version
  -h, --help             print this help
```

On Windows the program has no console of its own: the output of `--help`, `--version`, `--update` and the error
message appears in the terminal you start it from. `--demo-files` takes 1 to 1000000. An unknown or wrong option prints a message and ends with exit code 2. `--lang`
applies only to the demo and the screenshots; normally the language comes from the settings (or the system).

**One running copy.** A second start does not open a second window; it asks the first copy to come to the front and
ends. The demo and the screenshots do not take part in this.

**Updates.** See "Install" above; the check on start can be switched off in the settings.

## Support

deepdive is free. If it saves you time, a donation is welcome:
[Ko-fi](https://ko-fi.com/A0A05OS1A) or [PayPal](https://paypal.me/lizo).

## License

deepdive is free to use, change and pass on, by private people and by companies alike.
It may not be sold: neither deepdive itself nor a changed version of it, and not as a paid
product, hosted service or support offering that gets its value from deepdive. The exact terms
are in [LICENSE](LICENSE): the Apache License 2.0 with the Commons Clause condition. Because of
that condition it is "source available", not open source in the OSI sense. For a commercial
licence, ask the licensor.
