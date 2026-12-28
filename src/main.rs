mod levels;

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::{Parser, ValueEnum};
use rayon::prelude::*;

use levels::{
    ChannelRange, LevelsTransform, Mode, analyze_levels, decode_image_with_orientation, save_jpeg,
    save_png, transform_for_jpeg, transform_for_png,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    #[value(alias = "jpeg")]
    Jpg,
    Png,
}

fn parse_levels_arg(s: &str) -> Result<ChannelRange, String> {
    let (black_str, white_str) = s
        .split_once(':')
        .ok_or_else(|| format!("invalid level range '{s}': expected BLACK:WHITE (e.g. 50:255)"))?;
    if white_str.contains(':') {
        return Err(format!(
            "invalid level range '{s}': expected BLACK:WHITE (e.g. 50:255)"
        ));
    }
    let black: u8 = black_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid BLACK value '{}': expected integer 0-255", black_str.trim()))?;
    let white: u8 = white_str
        .trim()
        .parse()
        .map_err(|_| format!("invalid WHITE value '{}': expected integer 0-255", white_str.trim()))?;
    if black >= white {
        return Err(format!(
            "BLACK ({black}) must be less than WHITE ({white})"
        ));
    }
    Ok(ChannelRange { black, white })
}

#[derive(Debug, Parser)]
#[command(
    name = "imglevels",
    about = "Detect black/white levels from a reference image and apply the same 0-255 transform to all images in its folder."
)]
struct Cli {
    /// Reference image file (.png, .jpg, .jpeg, .webp) or folder containing images (defaults to current directory with --lvl)
    #[arg(required_unless_present = "lvl")]
    path: Option<PathBuf>,

    /// Predefine black and white levels (e.g. 50:255) and skip automatic detection
    #[arg(
        long = "lvl",
        value_name = "BLACK:WHITE",
        value_parser = parse_levels_arg,
        conflicts_with_all = ["clip", "no_clip", "per_channel"]
    )]
    lvl: Option<ChannelRange>,

    /// Measure and stretch R, G, and B channels independently instead of linked RGB
    #[arg(long)]
    per_channel: bool,

    /// Percentage of darkest/brightest samples to clip on each end (0.0 <= clip < 50.0, 0 disables clipping)
    #[arg(short, long, default_value_t = 0.5, value_name = "PERCENT")]
    clip: f64,

    /// Disable clipping (equivalent to --clip 0)
    #[arg(long, conflicts_with = "clip")]
    no_clip: bool,

    /// Output subfolder inside the source image folder (or absolute path)
    #[arg(short, long, default_value = "leveled", value_name = "SUBFOLDER")]
    output: String,

    /// Output image format (png uses compression level 9)
    #[arg(short, long, value_enum, default_value_t = OutputFormat::Jpg, value_name = "FORMAT")]
    format: OutputFormat,

    /// Output PNG with compression level 9 (shorthand for --format png)
    #[arg(long, conflicts_with = "format")]
    png: bool,

    /// Output JPEG quality (1-100, ignored for PNG)
    #[arg(short, long, default_value_t = 95, value_name = "1-100")]
    quality: u8,
}

pub fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp"
            )
        })
        .unwrap_or(false)
}

fn collect_images(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read directory {}: {e}", dir.display()))?;
    let mut images = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("failed to read entry in {}: {e}", dir.display()))?;
        let file_type = entry
            .file_type()
            .map_err(|e| format!("failed to stat {}: {e}", entry.path().display()))?;
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if is_supported_image(&path) {
            images.push(path);
        }
    }
    images.sort_by(|a, b| {
        let na = a.file_name().unwrap_or_default().to_string_lossy();
        let nb = b.file_name().unwrap_or_default().to_string_lossy();
        na.to_lowercase()
            .cmp(&nb.to_lowercase())
            .then_with(|| na.cmp(&nb))
    });
    Ok(images)
}

fn prompt_for_reference(images: &[PathBuf]) -> Result<PathBuf, String> {
    println!("Found {} images:", images.len());
    for (idx, path) in images.iter().enumerate() {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        println!("  {}. {}", idx + 1, name);
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    let mut line = String::new();

    loop {
        print!("Select reference image [1-{}]: ", images.len());
        stdout
            .flush()
            .map_err(|e| format!("failed to flush stdout: {e}"))?;
        line.clear();
        let bytes = stdin
            .lock()
            .read_line(&mut line)
            .map_err(|e| format!("failed to read selection: {e}"))?;
        if bytes == 0 {
            return Err("unexpected end of input while selecting reference image".to_string());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if let Ok(num) = trimmed.parse::<usize>()
            && num >= 1
            && num <= images.len()
        {
            return Ok(images[num - 1].clone());
        }

        if let Some(found) = images.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n == trimmed)
                .unwrap_or(false)
        }) {
            return Ok(found.clone());
        }

        eprintln!(
            "Invalid selection '{trimmed}'. Enter a number between 1 and {} or an exact filename.",
            images.len()
        );
    }
}

pub fn plan_output_paths(
    images: &[PathBuf],
    output_dir: &Path,
    out_ext: &str,
) -> Vec<(PathBuf, PathBuf)> {
    let mut stem_counts: HashMap<String, usize> = HashMap::new();
    for path in images {
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        *stem_counts.entry(stem).or_insert(0) += 1;
    }

    let mut warned_stems: HashMap<String, bool> = HashMap::new();
    let mut plan = Vec::with_capacity(images.len());

    for path in images {
        let raw_stem = path.file_stem().unwrap_or_default();
        let key = raw_stem.to_string_lossy().to_lowercase();
        let collides = stem_counts.get(&key).copied().unwrap_or(0) > 1;

        let mut file_name = OsString::from(raw_stem);
        if collides {
            if !warned_stems.contains_key(&key) {
                eprintln!(
                    "Warning: filename stem collision for '{}'; disambiguating with source extension.",
                    raw_stem.to_string_lossy()
                );
                warned_stems.insert(key, true);
            }
            if let Some(ext) = path.extension() {
                file_name.push("_");
                file_name.push(ext.to_string_lossy().to_lowercase());
            }
        }
        file_name.push(".");
        file_name.push(out_ext);

        plan.push((path.clone(), output_dir.join(file_name)));
    }

    plan
}

fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn run(cli: Cli) -> Result<(), String> {
    let effective_clip = if cli.no_clip { 0.0 } else { cli.clip };
    let format = if cli.png {
        OutputFormat::Png
    } else {
        cli.format
    };
    let out_ext = match format {
        OutputFormat::Jpg => "jpg",
        OutputFormat::Png => "png",
    };

    if !effective_clip.is_finite() || effective_clip < 0.0 || effective_clip >= 50.0 {
        return Err(format!(
            "invalid --clip value '{}': must be in [0.0, 50.0)",
            effective_clip
        ));
    }
    if !(1..=100).contains(&cli.quality) {
        return Err(format!(
            "invalid --quality value '{}': must be between 1 and 100",
            cli.quality
        ));
    }
    let target_path = match cli.path {
        Some(p) => p,
        None => std::env::current_dir()
            .map_err(|e| format!("failed to determine current directory: {e}"))?,
    };
    if !target_path.exists() {
        return Err(format!("path does not exist: {}", target_path.display()));
    }

    let (source_dir, ref_path, images) = if target_path.is_file() {
        if !is_supported_image(&target_path) {
            return Err(format!(
                "unsupported image file (expected .png, .jpg, .jpeg, or .webp): {}",
                target_path.display()
            ));
        }
        let parent = target_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let imgs = collect_images(&parent)?;
        let ref_p = if cli.lvl.is_some() {
            None
        } else {
            Some(target_path.clone())
        };
        (parent, ref_p, imgs)
    } else if target_path.is_dir() {
        let imgs = collect_images(&target_path)?;
        if imgs.is_empty() {
            return Err(format!(
                "no supported images (.png, .jpg, .jpeg, .webp) found in {}",
                target_path.display()
            ));
        }
        let ref_p = if cli.lvl.is_some() {
            None
        } else {
            Some(prompt_for_reference(&imgs)?)
        };
        (target_path.clone(), ref_p, imgs)
    } else {
        return Err(format!(
            "path is neither a file nor a directory: {}",
            target_path.display()
        ));
    };

    let output_path = Path::new(&cli.output);
    let output_dir = if output_path.is_absolute() {
        output_path.to_path_buf()
    } else {
        source_dir.join(output_path)
    };

    let mode = if cli.per_channel {
        Mode::PerChannel
    } else {
        Mode::LinkedRgb
    };

    let start = Instant::now();
    let (transform, cached_ref) = if let Some(range) = cli.lvl {
        let transform = LevelsTransform::from_range(range);
        println!(
            "Manual levels: black={}, white={} -> 0..255 (detection skipped)",
            range.black, range.white
        );
        (transform, None)
    } else {
        let ref_path = ref_path.expect("ref_path is set when --lvl is absent");
        let ref_img = decode_image_with_orientation(&ref_path)?;
        let transform = analyze_levels(&ref_img, mode, effective_clip);

        let ref_name = ref_path.file_name().unwrap_or_default().to_string_lossy();
        match mode {
            Mode::LinkedRgb => {
                println!(
                    "Reference: {ref_name} | Linked RGB black={}, white={} (clip {}%)",
                    transform.r.black, transform.r.white, effective_clip
                );
            }
            Mode::PerChannel => {
                println!(
                    "Reference: {ref_name} | Per-channel R=[{}, {}] G=[{}, {}] B=[{}, {}] (clip {}%)",
                    transform.r.black,
                    transform.r.white,
                    transform.g.black,
                    transform.g.white,
                    transform.b.black,
                    transform.b.white,
                    effective_clip
                );
            }
        }
        if transform.degenerate {
            eprintln!(
                "Warning: reference image has zero range (black == white) on at least one channel; using identity mapping for that channel."
            );
        }
        (transform, Some((canonical_or_self(&ref_path), ref_img)))
    };

    fs::create_dir_all(&output_dir)
        .map_err(|e| format!("failed to create output directory {}: {e}", output_dir.display()))?;

    let plan = plan_output_paths(&images, &output_dir, out_ext);
    let total = plan.len();

    let results: Vec<(PathBuf, Result<(), String>)> = plan
        .par_iter()
        .map(|(src, dst)| {
            let res = (|| -> Result<(), String> {
                let decoded;
                let img = match &cached_ref {
                    Some((ref_canon, ref_img)) if canonical_or_self(src) == *ref_canon => ref_img,
                    _ => {
                        decoded = decode_image_with_orientation(src)?;
                        &decoded
                    }
                };
                match format {
                    OutputFormat::Jpg => {
                        let out = transform_for_jpeg(img, &transform);
                        save_jpeg(&out, dst, cli.quality)
                    }
                    OutputFormat::Png => {
                        let out = transform_for_png(img, &transform);
                        save_png(&out, dst)
                    }
                }
            })();
            (src.clone(), res)
        })
        .collect();

    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for (src, res) in results {
        match res {
            Ok(()) => succeeded += 1,
            Err(e) => {
                failed += 1;
                eprintln!("Error processing {}: {e}", src.display());
            }
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "Processed {succeeded}/{total} images in {elapsed:.2}s -> {}",
        output_dir.display()
    );

    if failed > 0 {
        return Err(format!("{failed} image(s) failed to process"));
    }

    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_paths_preserve_dots_in_stem() {
        let images = vec![
            PathBuf::from("dir/scan.01.png"),
            PathBuf::from("dir/photo.v2.final.webp"),
            PathBuf::from("dir/plain.JPG"),
        ];
        let out = Path::new("dir/leveled");
        let plan_jpg = plan_output_paths(&images, out, "jpg");

        assert_eq!(plan_jpg[0].1, out.join("scan.01.jpg"));
        assert_eq!(plan_jpg[1].1, out.join("photo.v2.final.jpg"));
        assert_eq!(plan_jpg[2].1, out.join("plain.jpg"));

        let plan_png = plan_output_paths(&images, out, "png");
        assert_eq!(plan_png[0].1, out.join("scan.01.png"));
        assert_eq!(plan_png[1].1, out.join("photo.v2.final.png"));
        assert_eq!(plan_png[2].1, out.join("plain.png"));
    }

    #[test]
    fn output_paths_disambiguate_case_insensitive_stem_collisions() {
        let images = vec![
            PathBuf::from("dir/dup.png"),
            PathBuf::from("dir/DUP.webp"),
            PathBuf::from("dir/unique.png"),
        ];
        let out = Path::new("dir/leveled");
        let plan = plan_output_paths(&images, out, "jpg");

        assert_eq!(plan[0].1, out.join("dup_png.jpg"));
        assert_eq!(plan[1].1, out.join("DUP_webp.jpg"));
        assert_eq!(plan[2].1, out.join("unique.jpg"));
    }

    #[test]
    fn parse_levels_arg_valid_and_invalid() {
        assert_eq!(
            parse_levels_arg("50:255"),
            Ok(ChannelRange {
                black: 50,
                white: 255
            })
        );
        assert_eq!(
            parse_levels_arg("0:255"),
            Ok(ChannelRange {
                black: 0,
                white: 255
            })
        );
        assert_eq!(
            parse_levels_arg(" 10 : 200 "),
            Ok(ChannelRange {
                black: 10,
                white: 200
            })
        );

        for bad in ["50", "50:50", "200:50", "-1:255", "0:256", "abc:255", "1:2:3"] {
            assert!(
                parse_levels_arg(bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }
}
