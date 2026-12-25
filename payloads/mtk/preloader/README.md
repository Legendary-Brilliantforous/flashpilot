# MediaTek per-model preloader corpus

This directory is the **drop-in location** for per-model MediaTek preloader
dumps used as a DA-path fallback when the bundled `MTK_DA_V5.bin` /
`MTK_DA_V6.bin` containers have no entry for the detected `hw_code`.

Nothing is shipped here. FlashPilot deliberately does **not** bundle a
preloader corpus:

* preloader images are vendor firmware / user-supplied dumps, not a payload
  this project can redistribute; and
* a mismatched preloader is worse than a clear "no DA" error.

## Source and licensing

If you populate this directory, record where every blob came from and under
what terms it may be used. Each blob is a separate work; it is loaded at
runtime and never compiled into `flashpilot-bridge`. Do not add files that are
activation-gated, encrypted, or that you are not permitted to use.

## Lookup order

`flashpilot_bridge::mtk_preloader_corpus::lookup(hw_code)` searches:

1. `$FLASHPILOT_MTK_PRELOADER_DIR`
2. `$XDG_DATA_HOME/flashpilot/preloaders`
   (or `~/.local/share/flashpilot/preloaders`)
3. `<directory of the executable>/payloads/mtk/preloader`
4. `<crate source>/payloads/mtk/preloader` (development builds only)

## Naming and index

Without an index, a filename must contain the `hw_code` as an exact token, for
example:

```
6765.bin
MT6765_preloader.bin
preloader_6765.bin
0x6765.bin
```

`0x765` does not match `MT6765_preloader.bin` (tokens, not substrings).

An optional `index.json` in a corpus directory maps the code explicitly. Both
forms are accepted:

```json
{
  "0x6765": "MT6765_preloader.bin",
  "mt6768": "MT6768_xxx.bin"
}
```

```json
{
  "preloaders": [
    { "hw_code": "0x6765", "file": "MT6765_preloader.bin" }
  ]
}
```

## Validation

A blob is accepted only when it starts with the preloader magic `MMM\x01`
(`0x014D4D4D`) and is at least `0x34` bytes, matching the header fields
`parse_preloader` reads. Invalid or non-preloader files are skipped.

## Inspect

```sh
flashpilot-bridge mtk-preloader-corpus          # dirs, bin counts, index presence
flashpilot-bridge mtk-preloader-lookup 6765     # resolved path or null
```

The DA path uses the corpus only after every bundled container entry fails, so
it never overrides a known-good DA.
