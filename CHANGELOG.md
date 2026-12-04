# Changelog

## Unreleased

- Folder selection: the folders of a space can be selected one by one in the left column; the search then covers
  only that folder and its subfolders. Saved searches remember the folder; searches saved by 0.1.0 load unchanged.
- Settings split into pages (General, Indexing, Map, Tools, Storage, Connections, Statistics, Info) that also fit
  narrower windows; text fields are saved shortly after typing or when the field is left.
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
