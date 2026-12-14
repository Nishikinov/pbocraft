<p align="center">
  <img src="assets/logo.png" alt="pbocraft logo" width="240">
</p>

# pbocraft

Fast Arma 3 PBO pack/unpack tool written in Rust — command-line interface plus an optional desktop GUI.

pbocraft packs and unpacks PBO containers with parallel LZSS compression, round-trips PBO metadata through `pbo.json`, verifies SHA1 integrity before writing any extracted files, and stays portable: release builds do not require a specific CPU.

## Features

- **Parallel LZSS compression** (rayon) with adaptive match search and a minimum-gain threshold, so incompressible entries are stored instead of bloated.
- **Fast listing** — `list`/`info` and GUI browsing parse headers only (~100x faster than full SHA1 verification on an 865 MB file). Unpack **always** verifies structure + SHA1 before creating output files.
- **Round-trip metadata** — `unpack` writes `pbo.json` (prefix/product/version and other header properties); `pack` reads it back, so unpack -> edit -> pack preserves headers. Compression filters can be declared there too.
- **Safe output** — packing streams to a temporary file and renames atomically; corrupt or truncated PBOs are rejected before extraction.
- **Portable builds** — default release profile is CPU-generic; native tuning is opt-in (see below).
- Cross-platform CLI (Windows/Linux/macOS). The GUI currently targets desktop platforms with an OpenGL-capable display.

## Build

Requires a stable Rust toolchain (edition 2024, i.e. Rust >= 1.85).

```sh
cargo build --release
```

The default build is portable. For a machine-tuned build on your own PC:

```sh
RUSTFLAGS="-C target-cpu=native" cargo build --release
```

### GUI

The GUI is behind the optional `gui` feature, so the default build is CLI-only and fast:

```sh
cargo build --release --features gui --bin pbocraft-gui
target\release\pbocraft-gui.exe   # Windows; target/release/pbocraft-gui on Unix
```

## CLI usage

```sh
# Unpack a PBO (writes pbo.json by default; -x keeps the PBO prefix as a subdirectory)
pbocraft unpack <file.pbo> [-o <dir>] [-x|--prefix] [--no-pbo-json]

# Pack a directory into <dir-name>.pbo
pbocraft pack <input-dir> [-o <out-dir>] [--no-compress] [--min-compress-gain <BYTES>]
              [--threads <N>] [--prefix <PREFIX>] [--product <PRODUCT>] [--version <VERSION>]

# List entries (fast, no SHA1 verification)
pbocraft list <file.pbo>

# Show PBO metadata and sizes
pbocraft info <file.pbo>
```

Examples:

```sh
pbocraft unpack @mymod/addons/co.pbo -o extracted/co
pbocraft pack extracted/co -o @mymod/addons
pbocraft pack src --no-compress            # stored entries, largest output, fastest compression path
pbocraft pack src --threads 1              # single-threaded compression
pbocraft list sounds_f_contact.pbo
```

### Pack notes

- Default packing uses LZSS with a minimum gain threshold (`--min-compress-gain`, default 16 bytes): entries that would not shrink by at least that much are stored uncompressed.
- `--no-compress` forces stored entries.
- `--threads` limits worker threads for compression (default: all available cores).
- `--prefix` / `--product` / `--version` override header properties and take precedence over `pbo.json`.

### Unpack notes

- `unpack` verifies structure and the trailing SHA1 **before** writing anything; corrupt PBOs are rejected outright.
- `unpack` writes `pbo.json` by default; `--no-pbo-json` removes it after extraction.
- `unpack --prefix` keeps the PBO prefix as a subdirectory in the output (the `pbo.json` lands inside that subdirectory too).

## GUI

The GUI (`pbocraft-gui`, built with `--features gui`) lets you open a PBO, browse and filter its entries, inspect properties, and unpack it with or without keeping the prefix. Browsing skips SHA1 verification for speed; extraction verifies integrity first, exactly like the CLI.

## pbo.json round-trip

`unpack` writes `pbo.json` with the PBO header properties (such as `prefix`, `product`, `version`) so an unpack -> pack cycle preserves metadata. Pack also works on plain directories without `pbo.json`.

When present, `pbo.json` may also declare compression filters:

```json
{
  "prefix": "mymod",
  "compress": {
    "include": ["*.sqf", "*.cpp"],
    "exclude": ["*.jpg"]
  }
}
```

Patterns are case-insensitive, `/` and `\` are equivalent separators, and `*` is the wildcard. Explicit `--prefix` / `--product` / `--version` flags override values from `pbo.json`.

## Performance notes

On the developer machine (Ryzen 5000-series, Windows, warm page cache), packing the 865 MB `sounds_f_contact.pbo` (1270 entries) takes ~0.69 s with compression — roughly 3x faster than PBO Manager `pboc` (~2.3 s, stored output) — and produces a slightly smaller file. Single-threaded compression of a text-heavy synthetic set runs at ~70 MB/s.

One hard floor exists: the trailing SHA1 must be computed over the whole file as a single sequential stream (~1.4 GB/s with SHA-NI on the tested CPU), which bounds pack time for large addons regardless of compression speed. A reproducible Windows benchmark script lives in [scripts/bench.ps1](scripts/bench.ps1) (adjust the paths at the top of the script).

## Tests

```sh
cargo test
```

Unit and smoke tests cover pack/unpack round-trips and corruption rejection (SHA1 bit flip, truncated PBO, trailing garbage, corrupted compressed entry). Cross-checks against Mikero tools and `pboc` (both directions) are done manually; they are not part of CI.

## Portability

`.cargo/config.toml` does not force `target-cpu=native`. Release binaries built with default settings remain portable; opt into native CPU tuning only when you intentionally set `RUSTFLAGS`.

## License

MIT — see [LICENSE](LICENSE).
