# imglevels

A Rust CLI that detects the black and white levels from a reference image (`.png`, `.jpg`, `.jpeg`, `.webp`)—or takes manual `--lvl` values—builds a single 0–255 transform, and applies that exact same transform in parallel to every supported image in the folder without re-detecting per image. Results are saved in a subfolder with matching filenames while preserving each source image's native bit depth / color type.

## Build

```powershell
cargo build --release
```

The compiled binary is written to `target/release/imglevels` (`target/release/imglevels.exe` on Windows).

Run tests with:

```powershell
cargo test
```

## Usage

```text
imglevels [OPTIONS] [PATH]
```

### Arguments & Options

- `[PATH]`: Reference image file (`.png`, `.jpg`, `.jpeg`, `.webp`) or folder containing images (prompts you to pick the reference image interactively). Optional when `--lvl` is set, in which case it defaults to the current working directory. On Windows, dragging an image onto `imglevels.exe` also works.
- `--lvl <BLACK:WHITE>`: Predefine black and white levels (`0–255`, `BLACK < WHITE`, e.g. `50:255`) and skip automatic detection (and interactive reference selection). Conflicts with `--clip`, `--no-clip`, and `--per-channel`.
- `--per-channel`: Measure and stretch R, G, and B channels independently instead of linked RGB.
- `-c`, `--clip <PERCENT>`: Percentage of darkest/brightest samples clipped on each end (`0.0 <= clip < 50.0`, `0` disables clipping). Default: `0.5`.
- `--no-clip`: Disable clipping (equivalent to `--clip 0`). Conflicts with `--clip`.
- `-o`, `--output <SUBFOLDER>`: Output subfolder inside the source image folder, or an absolute path. Default: `leveled`.
- `-f`, `--format <FORMAT>`: Output image format: `jpg` (alias: `jpeg`) or `png` (DEFLATE compression level 9). Default: `jpg`.
- `--png`: Shorthand for `--format png` (compression level 9). Conflicts with `--format`.
- `-q`, `--quality <1-100>`: JPEG output quality (`1–100`, ignored for PNG). Default: `95`.

### Behavior Notes

- Scans only direct `.png`, `.jpg`, `.jpeg`, and `.webp` files in the target folder (subfolders and non-image files are ignored).
- Preserves source bit depth / color type: 8 bpp grayscale stays 8 bpp in both JPEG and PNG (including indexed-grayscale 8 bpp PNGs). PNG also preserves 16-bit channels and alpha (`L8`, `La8`, `L16`, `La16`, `Rgb8`, `Rgba8`, `Rgb16`, `Rgba16`). JPEG composites alpha over white and writes 8 bpp grayscale or 24 bpp RGB.
- Fully transparent pixels (`alpha == 0`) are ignored during level detection, and EXIF orientation is applied automatically.
- Dots in filenames are preserved (`scan.01.webp` → `scan.01.jpg`). If two source files share a stem (case-insensitive, e.g. `img.png` and `img.webp`), they are disambiguated as `img_png.jpg` / `img_webp.jpg`.

### Examples

Auto-detect from a reference image (default: linked RGB, `0.5%` clip, JPEG quality `95` → `leveled/`):

```powershell
imglevels "C:\path\to\folder\reference.png"
```

Pass a folder to pick the reference image interactively:

```powershell
imglevels "C:\path\to\folder"
```

Apply manual levels to all images in the current terminal directory (no path needed):

```powershell
imglevels --lvl 50:255
```

Apply manual levels to a specific folder and output PNGs (compression level 9):

```powershell
imglevels "C:\path\to\folder" --lvl 50:200 --png
```

Use strict min/max (no clipping) or per-channel balancing:

```powershell
imglevels "C:\path\to\ref.png" --no-clip
imglevels "C:\path\to\ref.png" --per-channel
```

Customize clip percentage, output subfolder, and JPEG quality:

```powershell
imglevels "C:\path\to\ref.png" -c 0.1 -o out -q 90
```

## Contributing

Contributions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for details.
