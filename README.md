# mrio

Reads, modifies, and writes [CityJSON](https://www.cityjson.org/specs/2.0.2/) and [CityJSONSeq](https://www.cityjson.org/specs/2.0.2/#text-sequences-and-streaming-with-cityjsonfeature) files for the [MultiRoofs](https://github.com/multiroofs) project.

Available as both a terminal UI (TUI) and a web application.

## Build & run

Requires [Rust](https://rustup.rs/) 1.81+.

### Terminal UI (TUI)

```sh
cargo build --release
cargo run -p mrio-cli -- data/3dbag_b2.city.json
cargo run -p mrio-cli -- data/3dbag_b2.city.jsonl --output-format cityjson   # format conversion
```

No external dependencies: CRS conversion for the roof solar operations is built in (pure Rust) — the binary is fully self-contained, also on Windows.

![](./misc/tui.png)

**Usage:**
- **Open a file**: `cargo run -p mrio-cli -- <file>`
- **Operations**: select from the left panel with `↑↓`, press `Enter`
- **Save**: press `s`, type output path, `Tab` toggles output format (CityJSON / CityJSONSeq)
- **Quit**: `q` (confirms if unsaved)

### Web application

![](./misc/gui.png)

Requires [wasm-pack](https://rustwasm.github.io/wasm-pack/installer/) for building the WebAssembly module.

```sh
# Build the WASM module
wasm-pack build crates/mrio-web --target web --out-dir ../../web/pkg

# Serve the web app (any static file server works)
python3 -m http.server 8080 --directory web
```

Then open http://localhost:8080 in your browser.

**Usage:**
- **Open a file**: drag and drop a `.city.json` or `.city.jsonl` file onto the page, or click to browse
- **Operations**: click buttons in the left panel, follow dialogs
- **Download**: click the Download button to save the modified file
- **Reset**: click "Load different file" at the bottom of the left panel to return to the start screen

## Operations

| Operation | What it does |
|-----------|-------------|
| Prepare file for MultiRoofs | Merges all `BuildingPart` objects into their parent `Building`, removes lod=0 geometry, renames `b3_volume` → `+building-volume`, computes total roof surface area → `+roof-total-area`, and adds the `multiroofs` extension. |
| Validate schema | Runs `cjval` against the file: checks JSON syntax, schema conformance, extension schemas (fetched from URLs), parent-child consistency, vertex indices, semantics arrays, textures, materials, and warns about extra root properties, duplicate/unused vertices. |
| Add roof area | Computes and adds the `+roof-total-area` attribute to each object. |
| Add volume | Computes and adds the `+building-volume` attribute to each object. |
| Delete attribute | Pick an attribute name from the list → removes it from all CityObjects. |
| Rename attribute | Pick an attribute, type a new name → renames it everywhere. |
| Import attributes from CSV | Load a CSV (first column = CityObject ID, headers = attribute names) and add those attributes to matching objects. Accepts `;` or `,` delimiters (auto-detected). |
| Set CRS | Change the EPSG code of the document's coordinate reference system. |
| Add roof sun hours | Hours of direct sun on one date (default 21 March, editable) for every `RoofSurface`, at 20-minute resolution → adds `roof-sun-hours` to each semantic surface. |
| Add roof irradiance | Clear-sky direct-beam solar irradiance for the whole year → adds `roof-irradiance` (kWh/m²/year) and `roof-sun-hours-year` to each `RoofSurface`. Integrates 12 representative days (one per month, weighted by month length) at hourly resolution; a `daily` mode integrates all 365 days. |

### Roof solar attributes

The solar results are written on each `RoofSurface` object in
`semantics.surfaces` (next to 3D BAG attributes such as `b3_azimut`), not on
the CityObject's `attributes`:

| Attribute | Unit | Meaning |
|-----------|------|---------|
| `roof-sun-hours` | h/day | Direct-sun duration on the chosen date |
| `roof-irradiance` | kWh/m²/year | Annual clear-sky direct beam on the surface (Ineichen model) |
| `roof-sun-hours-year` | h/year | Annual direct-sun duration (computed for free with the irradiance run) |

Notes:
- **Clear-sky** values are the physical upper bound — real weather yields roughly 55–65% of that in the Netherlands. Great for comparing roofs; scale down for real-world yield.
- Surfaces ≤ 50 m² are represented by one sample point (area-weighted centroid); larger surfaces are grid-sampled at ~2 m spacing.
- Shadows come from **all** geometry in the file (neighbouring buildings, the building's own walls and roof parts), ray-cast against a BVH.
- Site coordinates are auto-detected from `metadata.referenceSystem` using built-in converters, or can be entered manually.

### Supported CRS codes

Coordinate conversion is built in (no PROJ dependency) for the CRSs below —
the European codes relevant to the project. Files in another CRS still work:
enter the site latitude/longitude manually in the operation dialog.

| EPSG | Area / CRS |
|------|------------|
| 4326 | WGS84 (geographic) |
| 4258 | ETRS89 (geographic) |
| 28992, 7415 | Netherlands — RD New / Amersfoort |
| 25829, 25830, 25831, 25832, 25833 | ETRS89 / UTM zones 29N–33N |
| 32629, 32630, 32631, 32632, 32633 | WGS84 / UTM zones 29N–33N |
| 27700 | United Kingdom — British National Grid |
| 2157 | Ireland — ITM |
| 2169 | Luxembourg — LUREF |
| 2154 | France — Lambert 93 |
| 31370 | Belgium — Belgian Lambert 72 |
| 3812 | Belgium — Lambert 2008 |

Conversions are projection-only (datum shifts ignored, ≤ ~150 m for the datums involved) except the Dutch RD New, which uses the published Schreutelkamp & Strang van Hees polynomial (~0.25 m, including the datum shift). This is far below the ~1 km precision the solar position requires.

## Formats

All operators accept CityJSON (`.json`) and CityJSONSeq (`.jsonl`) as input and output.

| Format | Extension | Description |
|--------|-----------|-------------|
| CityJSON | `.city.json` | Single JSON object with all CityObjects and vertices |
| CityJSONSeq | `.city.jsonl` | Streaming format: header line + one CityJSONFeature per line |

[CityJSON specification 2.0.2](https://www.cityjson.org/specs/2.0.2/)

## License

MIT
