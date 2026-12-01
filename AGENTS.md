# mrio

Reads/modifies/writes CityJSON (`.city.json`) and CityJSONSeq (`.city.jsonl`) to prepare them for the MultiRoofs project.
CityJSON editor with a ratatui TUI and a WASM web app.

## Commands

```sh
cargo build
cargo fmt
cargo test                        # 29 tests: 4 in io.rs, 6 in ops.rs, 14 in solar.rs, 5 in crs.rs
cargo run -p mrio-cli -- data/3dbag_b2.city.json
cargo run -p mrio-cli -- data/file.city.jsonl --output-format cityjson

# Build WASM web app
wasm-pack build crates/mrio-web --target web --out-dir ../../web/pkg

# Serve web app locally
python3 -m http.server 8080 --directory web
```

## Project structure

| Path | Role |
|------|------|
| `crates/mrio-core/` | Shared library: model, io, ops, crs, solar, stats |
| `crates/mrio-cli/` | Binary: clap CLI + ratatui TUI |
| `crates/mrio-web/` | WASM: wasm-bindgen bindings for the web app |
| `web/index.html` | Web frontend (oat.ink UI) |
| `web/style.css` | Custom CSS overrides |
| `web/app.js` | Web app logic (drag-drop, operations, download, validation) |
| `web/pkg/` | Generated WASM output (gitignored) |
| `data/` | Example CityJSON/Seq files |

## Build requirements

- No external/system dependencies: CRS conversion for the solar operations is built in (pure Rust, whitelist of European EPSG codes — see `crates/mrio-core/src/crs.rs`). The CLI binary is fully self-contained; the web app has no proj4js/epsg.io dependency either.

## References

- **Specs**: <https://www.cityjson.org/specs/2.0.2/>
- **Schemas**: <https://3d.bk.tudelft.nl/schemas/cityjson/2.0.2/>
- **Examples**: `./data/`
- **UI library**: <https://oat.ink/>

## Design constraints

- **No typed CityJSON schema.** The entire document is stored as `serde_json::Value` / `Map<String, Value>`. All JSON manipulation is generic.
- **CityJSONSeq → CityJSON**: `collapse()` merges all features' CityObjects and vertices into the header (vertex indices are remapped). CityJSON → CityJSONSeq: `expand()` splits each CityObject into its own CityJSONFeature.
- **Operations mutate in-memory only.** User must explicitly save/download to persist.
- **ratatui 0.29 / crossterm 0.28** — `Layout::vertical()`/`horizontal()` take constraints directly (no `.constraints()` builder).
- **Test data** in `data/` is required for `cargo test` (tests read files from `../../data/` relative to crate).
- **Feature flags**: `mrio-core` has a `native` feature (enabled by default) that includes `ureq` for fetching extension schemas during validation. `cjval` is always available. The WASM crate disables this feature.
- **Extension schema fetching**: In TUI/native mode, extension schemas are fetched via `ureq`. In web/WASM mode, extension schemas are fetched via the browser's `fetch()` API and passed to the validator as JSON.
- **CSV import**: Core function takes CSV content as `&str` (not a file path). CLI reads the file, web app reads via JS FileReader.
- **Roof solar operations** (`roof-sun-hours`, `roof-irradiance`, `roof-sun-hours-year`): attributes are written on each `RoofSurface` object in `semantics.surfaces`, not on CityObject `attributes`. Site lat/lon comes from an explicit parameter or is auto-detected via `metadata.referenceSystem` using the built-in CRS whitelist (`crs.rs`: geographic, NL RD, UTM 29–33N, UK, IE, LU, FR, BE). Clear-sky Ineichen DNI with a latitude-interpolated European Linke turbidity table; annual irradiance integrates 12 representative days (Klein dates) weighted by month length at hourly steps; sun-hours uses 20-min steps. Sampling: 1 point/surface ≤ 50 m², ~2 m grid above (max 200 points). See `crates/mrio-core/src/solar.rs`.

## TUI keybindings

| Key | Action |
|-----|--------|
| `↑↓` / `jk` | Navigate left panel / scroll right panel |
| `Tab` | Switch focus between panels |
| `Enter` | Select operation (opens dialog) |
| `s` | Save (opens path dialog, `Tab` toggles output format) |
| `q` | Quit (with confirm if unsaved) |
| `Esc` | Cancel dialog / quit with no changes |
