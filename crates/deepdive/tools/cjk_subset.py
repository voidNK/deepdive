"""Build assets/fonts/NotoSansCJK-subset.otf from Noto Sans CJK SC.

Source: https://github.com/notofonts/noto-cjk/raw/main/Sans/OTF/SimplifiedChinese/NotoSansCJKsc-Regular.otf
License: SIL Open Font License 1.1 (assets/fonts/OFL.txt), (c) Adobe / Google.

The subset holds ASCII, Latin-1 and every character used in locales/ja.json and
locales/zh.json, plus the native names 日本語 / 简体中文 of the language list. Re-run after adding ja/zh texts. No Python on the dev machine, so from the repo root:

  MSYS_NO_PATHCONV=1 docker run --rm -v "$(pwd -W):/w" -w /w python:3.12-slim \
    sh -c "pip install -q fonttools && python crates/deepdive/tools/cjk_subset.py"

The source font is downloaded to target/cjk/ (never into the repo).
"""

import json
import pathlib
import urllib.request

from fontTools import subset

ROOT = pathlib.Path(__file__).resolve().parents[3]
SRC_URL = "https://github.com/notofonts/noto-cjk/raw/main/Sans/OTF/SimplifiedChinese/NotoSansCJKsc-Regular.otf"
LICENSE_URL = "https://github.com/notofonts/noto-cjk/raw/main/Sans/LICENSE"
CACHE = ROOT / "target" / "cjk"
OUT_DIR = ROOT / "crates" / "deepdive" / "assets" / "fonts"
LOCALES = ROOT / "crates" / "deepdive-core" / "locales"


def download(url: str, dest: pathlib.Path) -> None:
    if not dest.exists():
        dest.parent.mkdir(parents=True, exist_ok=True)
        urllib.request.urlretrieve(url, dest)


def main() -> None:
    src = CACHE / "NotoSansCJKsc-Regular.otf"
    download(SRC_URL, src)
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    license_path = OUT_DIR / "OFL.txt"
    if not license_path.exists():
        download(LICENSE_URL, license_path)

    chars = {chr(c) for c in range(0x20, 0x100)}
    for lang in ("ja", "zh"):
        data = json.loads((LOCALES / f"{lang}.json").read_text(encoding="utf-8"))
        for key, value in data.items():
            if not key.startswith("_"):
                chars.update(value)
    # The language list in the settings shows these names in every UI language (Lang::native_name).
    chars.update("日本語简体中文")
    chars = {c for c in chars if c.isprintable()}

    options = subset.Options()
    options.layout_features = ["*"]
    options.notdef_outline = True
    options.name_IDs = ["*"]
    options.hinting = False
    font = subset.load_font(str(src), options)
    subsetter = subset.Subsetter(options)
    subsetter.populate(text="".join(sorted(chars)))
    subsetter.subset(font)
    out = OUT_DIR / "NotoSansCJK-subset.otf"
    subset.save_font(font, str(out), options)
    print(f"{len(chars)} characters, {out.stat().st_size} bytes")


if __name__ == "__main__":
    main()
