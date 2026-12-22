# Changelog

## 0.1.0-rc.12 – 2026-12-22 (pre-release)

- The left and right columns can be dragged wider or narrower; deepdive remembers their widths.
- The IPTC editor is no longer a window over the app: it opens in an area below the results, whose height you can
  drag. The grid stays usable while it is open, the arrow keys move the selection, and an editor without changes
  follows the selected file. Key E in the lightbox closes the lightbox and opens the editor below the results.
- "Find place from GPS" on the Location tab of the editor fills sublocation, city, region, country and country
  code from the picture's GPS position (asks geo.praeviso.de; only the coordinates and the language are sent,
  only on that click).

## 0.1.0-rc.11 – 2026-12-21 (pre-release)

- Edit mode: a new setting (off by default) lets you edit the IPTC fields of JPEG files from the details and the
  lightbox (key E). The metadata is written safely (temporary file, checked, then replaced; the original stays
  untouched on failure, a file that changed meanwhile is refused) and the index is updated. Image data is not
  touched; other formats are shown as not editable; composite fields are read-only.
- Several files: Ctrl-click, Shift-click, Ctrl+A (all hits of the search, not only the loaded ones) and Esc select
  files; "Edit N files" adds or removes keywords, persons and supplemental categories and sets or clears fields,
  with confirmation, progress, cancel and a summary.
- Edit mode safeguards:
  - List edits only add or remove the entries you changed, so keywords and persons the index does not know yet
    stay in the file. A file whose metadata has not been read yet cannot be edited.
  - Saving is refused if the file changed since deepdive last indexed it; update the index of its folder first.
  - Texts longer than 1024 bytes are shown read-only in the editor, so they are never cut.
  - An index run that read a file before your edit cannot overwrite the edit with the old values.
  - Editing several files leaves the files untouched where nothing would change, and the summary counts them as
    unchanged.
  - Embedded extra images (MPF, e.g. camera previews or depth maps) stay intact.
  - A clear message when another program holds the file open.
  - Symbolic links are followed, so the real file is edited and the link stays.
  - The file is replaced, so on network shares its creation time and permissions may change.
- IPTC blocks split over several APP13 segments are now read completely.
- The promise "deepdive never writes into your media folders" now holds unless edit mode is on and you click Save or
  Apply.

## 0.1.0-rc.10 – 2026-12-21 (pre-release)

- RAW files: "Hide RAW files" in the left column (under Photos / Videos, and in the search form) leaves the RAW
  photos (dng, cr2, cr3, nef, arw, sr2, srf, orf, rw2, raf, srw, pef) and RAW videos out of the results. The RAW
  video formats braw, r3d, crm and ari are now indexed (added once to existing settings) with name, size and date,
  without a preview picture. Saved searches remember the check box; older ones load unchanged.
- IPTC: 13 more fields are read (description writer, usage terms, copyright owner, creator contact, genre, scene and
  subject codes, organisations, location shown, location created, digital source type, model and property
  release); the details show them, and the free-text search covers them. The search form can filter by every IPTC
  field deepdive knows, plus urgency (at most n) and the IPTC creation date. An existing index is updated once when
  it is opened (schema 4); older deepdive versions then refuse it, which matters for a PostgreSQL index shared by
  several machines. The next index run reads the metadata of every file once more.
- Search form: over the full width with tabs (General, Content, Location, Creator & rights, Technical, File, Tags);
  each tab shows how many of its filters are set, and turns red when one of its fields is invalid. General repeats
  the most common fields of the other tabs (the same values). The fields flow into one to three columns depending
  on the width; long texts take the full width, description, usage terms and instructions have three lines. The
  chosen tab stays while the form is closed.

## 0.1.0-rc.9 – 2026-12-16 (pre-release)

- Top bar: the info button is gone (the information stays reachable under Settings → Info and via the version
  label); the index buttons sit right-aligned, and the search field takes the free width.
- Marks: in the lightbox, Space gives stars (the number is set in the settings, 5 by default), 1 to 5 give that many
  stars, 6 to 9 and 0 give a colour (red, yellow, green, blue, purple); the same key again takes the mark off. Stars
  and colours show in the lightbox, on the tiles and in the list, and the search form can filter by stars and colour.
  Marks live in the index and survive re-indexing. An existing index is updated once when it is opened (schema 3);
  older deepdive versions then refuse it, which matters for a PostgreSQL index shared by several machines. F fits
  the picture (it was 0 before).

## 0.1.0-rc.8 – 2026-12-15 (pre-release)

- Lightbox: a double click opens a picture large; the arrow keys or a click beside the picture page through the hits,
  the mouse wheel zooms in at the mouse pointer; videos start in the default program via the play symbol.

## 0.1.0-rc.7 – 2026-12-11 (pre-release)

- The settings button shows a proper gear again: its teeth were hidden inside the ring, so it looked like a plain
  circle.

## 0.1.0-rc.6 – 2026-12-09 (pre-release)

- Folder tree: the folders of a space open into their subfolders (as found in the index, with file counts); every
  subfolder can be selected for the search. A saved search on a subfolder opens the tree down to it.

## 0.1.0-rc.5 – 2026-12-09 (pre-release)

- The macOS builds run on our own Mac; 0.1.0-rc.4 was not published because GitHub had no macOS machine free.

## 0.1.0-rc.4 – 2026-12-09 (not published)

- Free-text search also covers copyright, creator (and job title), credit, source, event, category,
  instructions, job id and location; as before without regard to case. An existing index is updated once when it
  is opened (schema 2).
- The version is shown at the bottom of the left column; a click opens the info window.

## 0.1.0-rc.3 – 2026-12-04 (pre-release)

- Search: the IPTC text fields (person, event, category, place, city, region, country, creator, credit, job id) now
  match a part of the value instead of the whole value, as before without regard to case; new field conditions
  start with "contains".
- Search form: IPTC fields on the left, EXIF and file fields beside them (one under the other in narrow windows),
  so the whole form fits without scrolling in a normal window.
- Info window: large Ko-fi and PayPal buttons with icons.

## 0.1.0-rc.2 – 2026-12-04 (pre-release)

- Folder selection: the folders of a space can be selected one by one in the left column; the search then covers
  only that folder and its subfolders. Saved searches remember the folder; searches saved by 0.1.0 load unchanged.
- Settings split into pages (General, Indexing, Map, Tools, Storage, Connections, Statistics, Info) that also fit
  narrower windows.
- Statistics page: files, photos, videos, errors, pending metadata and thumbnails, sizes of the index, the
  thumbnails and the map cache, the last index run, and a table of the indexed folders.
- Connections page: outgoing mail (SMTP with STARTTLS, TLS or, with a warning, no encryption), a local Ollama server
  and the Anthropic API, each with "Check connection" (login without sending a mail, or the list of models). The
  SMTP password and the API key live only in the system keychain; the network is used only on that click.

## 0.1.0-rc.1 – 2026-12-03 (pre-release)

- Desktop app (egui) in 12 languages (German and English reviewed, ten machine translated): spaces, folders, search
  form with filters and saved searches, result grid and list, details column with all metadata, open and show in
  the file manager, search for similar files.
- Indexing from the app: manual, at start and at an interval, with progress, details and a confirmation before
  files that seem to be gone are removed from the index.
- Settings: language, light/dark appearance, indexing options, tool paths, storage; moving the index between
  SQLite and PostgreSQL from the app, with the PostgreSQL password in the system keychain.
- Info dialog with version, license, links to the repository and the donation pages (opened only on click), and the
  location of the log file; file log with rotation.
- Network only with consent: the configured PostgreSQL, the update check (can be switched off), and links you click.
- Installers: Windows setup (per user, no administrator rights), macOS DMG (ad-hoc signed), Linux archive; update check
  on start with install only on click.
- Cargo workspace with the crates `deepdive`, `deepdive-core` and `deepdive-testkit`.
- Thumbnails: small JPEG previews (longest edge 320 px) for photos; videos and HEIC need ffmpeg next to ffprobe.
- PostgreSQL (13 or newer) as an alternative to SQLite for the index, with TLS (`disable`, `require`, `verify-full`).
- Moving the index between SQLite and PostgreSQL, in both directions, without modifying the source.
- Map of the photos with GPS: clusters, pan, zoom, Shift-drag to select an area (also across the date line). Tiles
  from the internet are off by default (they reveal your IP address and the viewed area); size-limited disk cache,
  own tile server URL possible, OpenStreetMap attribution.
- Command line: `--demo`, `--demo-files`, `--screenshot`, `--delay`, `--lang`, `--update`, `-V`, `-h`; a wrong option
  ends with exit code 2.
- One running copy: a second start brings the first window to the front.
- Update check against GitHub releases with checksum verification; `deepdive --update` from the command line.
- Application and installer icons.
