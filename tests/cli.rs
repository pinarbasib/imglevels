use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, GrayImage, ImageBuffer, ImageFormat, Luma, Rgb, RgbImage, Rgba, RgbaImage};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "imglevels_test_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_imglevels")
}

fn make_gradient_block(left: [u8; 3], right: [u8; 3]) -> RgbImage {
    let mut img = RgbImage::new(32, 32);
    for (x, _, p) in img.enumerate_pixels_mut() {
        *p = if x < 16 { Rgb(left) } else { Rgb(right) };
    }
    img
}

fn write_jpeg(img: &RgbImage, path: &Path, quality: u8) {
    let file = File::create(path).expect("create jpg");
    let mut w = BufWriter::new(file);
    JpegEncoder::new_with_quality(&mut w, quality)
        .encode_image(img)
        .expect("encode jpg");
}

#[test]
fn direct_image_mode_applies_same_transform_to_all_formats() {
    let tmp = TempDir::new("direct");
    let ref_path = tmp.path().join("01_ref.png");
    let dot_path = tmp.path().join("scan.02.webp");
    let jpg_path = tmp.path().join("03_other.jpg");
    let txt_path = tmp.path().join("notes.txt");

    // Reference spans [60, 180] in linked RGB
    let ref_img = make_gradient_block([60, 60, 60], [180, 180, 180]);
    ref_img
        .save_with_format(&ref_path, ImageFormat::Png)
        .expect("save png");

    // WebP image with narrower range [90, 150]: should NOT be re-identified!
    // Under ref transform [60, 180] -> [0, 255]:
    //   90 -> (30 / 120) * 255 = 64
    //  150 -> (90 / 120) * 255 = 191
    let webp_img = make_gradient_block([90, 90, 90], [150, 150, 150]);
    webp_img
        .save_with_format(&dot_path, ImageFormat::WebP)
        .expect("save webp");

    // JPG image with wider range [30, 210]: should clamp to [0, 255]
    let jpg_img = make_gradient_block([30, 30, 30], [210, 210, 210]);
    write_jpeg(&jpg_img, &jpg_path, 98);

    fs::write(&txt_path, "ignore me").expect("write txt");

    let output = Command::new(bin_path())
        .arg(&ref_path)
        .output()
        .expect("run imglevels");

    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let out_dir = tmp.path().join("leveled");
    assert!(out_dir.is_dir());
    assert!(out_dir.join("01_ref.jpg").is_file());
    assert!(out_dir.join("scan.02.jpg").is_file());
    assert!(out_dir.join("03_other.jpg").is_file());
    assert!(!out_dir.join("notes.jpg").exists());

    // Reference should span ~0 and ~255
    let out_ref = image::open(out_dir.join("01_ref.jpg"))
        .expect("open out ref")
        .to_rgb8();
    let ref_left = out_ref.get_pixel(4, 16).0[0];
    let ref_right = out_ref.get_pixel(28, 16).0[0];
    assert!(ref_left <= 3, "expected ref_left near 0, got {ref_left}");
    assert!(
        ref_right >= 252,
        "expected ref_right near 255, got {ref_right}"
    );

    // WebP should NOT stretch to 0..255; it should map to ~64 and ~191
    let out_webp = image::open(out_dir.join("scan.02.jpg"))
        .expect("open out webp")
        .to_rgb8();
    let webp_left = out_webp.get_pixel(4, 16).0[0];
    let webp_right = out_webp.get_pixel(28, 16).0[0];
    assert!(
        (webp_left as i32 - 64).abs() <= 4,
        "expected webp_left near 64 (not re-identified), got {webp_left}"
    );
    assert!(
        (webp_right as i32 - 191).abs() <= 4,
        "expected webp_right near 191 (not re-identified), got {webp_right}"
    );

    // JPG should clamp to ~0 and ~255
    let out_jpg = image::open(out_dir.join("03_other.jpg"))
        .expect("open out jpg")
        .to_rgb8();
    let jpg_left = out_jpg.get_pixel(4, 16).0[0];
    let jpg_right = out_jpg.get_pixel(28, 16).0[0];
    assert!(jpg_left <= 3, "expected jpg_left near 0, got {jpg_left}");
    assert!(
        jpg_right >= 252,
        "expected jpg_right near 255, got {jpg_right}"
    );
}

#[test]
fn per_channel_clip_output_and_quality_flags() {
    let tmp = TempDir::new("flags");
    let ref_path = tmp.path().join("color.png");

    // 100x10 image with 2 outlier pixels (0,0,0) and (255,255,255).
    // 1000 pixels per channel; with --clip 0.2, threshold = floor(2.0) = 2?
    // Wait: threshold = 2 skips 2 pixels if cum <= 2. Use 1 outlier pixel per end (1/1000 = 0.1%).
    // With --clip 0.1, threshold = floor(1.0) = 1, so 1 outlier pixel is skipped.
    let mut img = RgbImage::new(100, 10);
    for (x, _, p) in img.enumerate_pixels_mut() {
        *p = if x < 50 {
            Rgb([40, 80, 120])
        } else {
            Rgb([140, 180, 220])
        };
    }
    img.put_pixel(0, 0, Rgb([0, 0, 0]));
    img.put_pixel(99, 9, Rgb([255, 255, 255]));
    img.save_with_format(&ref_path, ImageFormat::Png)
        .expect("save png");

    let output = Command::new(bin_path())
        .arg(&ref_path)
        .args(["--per-channel", "--clip", "0.1", "-o", "custom_out", "-q", "90"])
        .output()
        .expect("run imglevels");

    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let out_file = tmp.path().join("custom_out").join("color.jpg");
    assert!(out_file.is_file());

    let out_img = image::open(&out_file).expect("open output").to_rgb8();
    let left = out_img.get_pixel(25, 5).0;
    let right = out_img.get_pixel(75, 5).0;
    for c in 0..3 {
        assert!(left[c] <= 4, "channel {c} left expected near 0, got {}", left[c]);
        assert!(
            right[c] >= 251,
            "channel {c} right expected near 255, got {}",
            right[c]
        );
    }
}

#[test]
fn interactive_folder_selection_via_stdin() {
    let tmp = TempDir::new("interactive");
    let first = tmp.path().join("a_ref.png");
    let second = tmp.path().join("b_other.png");

    make_gradient_block([50, 50, 50], [200, 200, 200])
        .save_with_format(&first, ImageFormat::Png)
        .expect("save first");
    make_gradient_block([100, 100, 100], [150, 150, 150])
        .save_with_format(&second, ImageFormat::Png)
        .expect("save second");

    let mut child = Command::new(bin_path())
        .arg(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn imglevels");

    child
        .stdin
        .as_mut()
        .expect("open stdin")
        .write_all(b"1\n")
        .expect("write selection");

    let output = child.wait_with_output().expect("wait imglevels");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("1. a_ref.png"), "stdout was:\n{stdout}");
    assert!(stdout.contains("2. b_other.png"), "stdout was:\n{stdout}");
    assert!(tmp.path().join("leveled").join("a_ref.jpg").is_file());
    assert!(tmp.path().join("leveled").join("b_other.jpg").is_file());

    let out_b = image::open(tmp.path().join("leveled").join("b_other.jpg"))
        .expect("open b_other")
        .to_rgb8();
    // 100 mapped through [50, 200] -> 85, 150 -> 170
    let b_left = out_b.get_pixel(4, 16).0[0];
    let b_right = out_b.get_pixel(28, 16).0[0];
    assert!(
        (b_left as i32 - 85).abs() <= 4,
        "expected b_left near 85, got {b_left}"
    );
    assert!(
        (b_right as i32 - 170).abs() <= 4,
        "expected b_right near 170, got {b_right}"
    );
}

#[test]
fn default_clip_is_half_percent_and_no_clip_disables_it() {
    let tmp = TempDir::new("default_clip");
    let ref_path = tmp.path().join("outliers.png");

    // 100x10 image = 1000 pixels (3000 linked RGB samples).
    // 3 outlier pixels at (0,0,0) and 3 at (255,255,255) = 0.3% per end (< 0.5% default clip).
    let mut img = RgbImage::new(100, 10);
    for (x, _, p) in img.enumerate_pixels_mut() {
        *p = if x < 50 {
            Rgb([60, 60, 60])
        } else {
            Rgb([180, 180, 180])
        };
    }
    for i in 0..3 {
        img.put_pixel(i, 0, Rgb([0, 0, 0]));
        img.put_pixel(99 - i, 9, Rgb([255, 255, 255]));
    }
    img.save_with_format(&ref_path, ImageFormat::Png)
        .expect("save png");

    // Default invocation (clip = 0.5%): outliers clipped -> [60, 180] stretches to [0, 255]
    let output = Command::new(bin_path())
        .arg(&ref_path)
        .output()
        .expect("run imglevels default");
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("clip 0.5%"), "stdout was:\n{stdout}");

    let out_default = image::open(tmp.path().join("leveled").join("outliers.jpg"))
        .expect("open default output")
        .to_rgb8();
    let d_left = out_default.get_pixel(25, 5).0[0];
    let d_right = out_default.get_pixel(75, 5).0[0];
    assert!(d_left <= 3, "expected default d_left near 0, got {d_left}");
    assert!(
        d_right >= 252,
        "expected default d_right near 255, got {d_right}"
    );

    // --no-clip invocation: outliers preserved -> [60, 180] stays near [60, 180]
    let output_noclip = Command::new(bin_path())
        .arg(&ref_path)
        .args(["--no-clip", "-o", "out_noclip"])
        .output()
        .expect("run imglevels --no-clip");
    assert!(
        output_noclip.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output_noclip.stdout),
        String::from_utf8_lossy(&output_noclip.stderr)
    );

    let out_noclip = image::open(tmp.path().join("out_noclip").join("outliers.jpg"))
        .expect("open noclip output")
        .to_rgb8();
    let n_left = out_noclip.get_pixel(25, 5).0[0];
    let n_right = out_noclip.get_pixel(75, 5).0[0];
    assert!(
        (n_left as i32 - 60).abs() <= 4,
        "expected noclip n_left near 60, got {n_left}"
    );
    assert!(
        (n_right as i32 - 180).abs() <= 4,
        "expected noclip n_right near 180, got {n_right}"
    );
}

#[test]
fn png_output_flag_and_format_option() {
    let tmp = TempDir::new("png_out");
    let ref_path = tmp.path().join("01_ref.webp");
    let alpha_path = tmp.path().join("02_alpha.png");

    make_gradient_block([50, 50, 50], [200, 200, 200])
        .save_with_format(&ref_path, ImageFormat::WebP)
        .expect("save webp");

    let mut rgba = RgbaImage::new(2, 1);
    rgba.put_pixel(0, 0, Rgba([50, 125, 200, 128]));
    rgba.put_pixel(1, 0, Rgba([200, 50, 125, 0]));
    rgba.save_with_format(&alpha_path, ImageFormat::Png)
        .expect("save rgba png");

    // Test --png shorthand
    let out1 = Command::new(bin_path())
        .arg(&ref_path)
        .arg("--png")
        .output()
        .expect("run imglevels --png");
    assert!(
        out1.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );

    let out_ref_path = tmp.path().join("leveled").join("01_ref.png");
    let out_alpha_path = tmp.path().join("leveled").join("02_alpha.png");
    assert!(out_ref_path.is_file());
    assert!(out_alpha_path.is_file());
    assert!(
        fs::read(&out_ref_path)
            .expect("read ref png")
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );
    assert!(
        fs::read(&out_alpha_path)
            .expect("read alpha png")
            .starts_with(b"\x89PNG\r\n\x1a\n")
    );

    // Lossless check on opaque output
    let decoded_ref = image::open(&out_ref_path).expect("open ref png").to_rgb8();
    assert_eq!(decoded_ref.get_pixel(4, 16).0, [0, 0, 0]);
    assert_eq!(decoded_ref.get_pixel(28, 16).0, [255, 255, 255]);

    // Alpha preserved + exact lossless RGB mapping under [50, 200] -> [0, 255]
    let decoded_alpha = image::open(&out_alpha_path)
        .expect("open alpha png")
        .to_rgba8();
    assert_eq!(decoded_alpha.get_pixel(0, 0).0, [0, 128, 255, 128]);
    assert_eq!(decoded_alpha.get_pixel(1, 0).0, [255, 0, 128, 0]);

    // Test -f png -o out_fmt
    let out2 = Command::new(bin_path())
        .arg(&ref_path)
        .args(["-f", "png", "-o", "out_fmt"])
        .output()
        .expect("run imglevels -f png");
    assert!(
        out2.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(tmp.path().join("out_fmt").join("01_ref.png").is_file());
    assert!(tmp.path().join("out_fmt").join("02_alpha.png").is_file());
}

#[test]
fn preserves_source_bpp_for_jpeg_and_png() {
    let tmp = TempDir::new("bpp");
    let gray_png_path = tmp.path().join("01_gray8.png");
    let gray_jpg_path = tmp.path().join("02_gray8.jpg");
    let gray16_png_path = tmp.path().join("03_gray16.png");
    let rgb_png_path = tmp.path().join("04_rgb24.png");
    let rgba_png_path = tmp.path().join("05_rgba32.png");

    // 8 bpp grayscale PNG (reference)
    let mut gray8 = GrayImage::new(32, 32);
    for (x, _, p) in gray8.enumerate_pixels_mut() {
        *p = if x < 16 { Luma([60]) } else { Luma([180]) };
    }
    gray8
        .save_with_format(&gray_png_path, ImageFormat::Png)
        .expect("save gray8 png");

    // 8 bpp grayscale JPEG
    {
        let file = File::create(&gray_jpg_path).expect("create gray8 jpg");
        let mut w = BufWriter::new(file);
        JpegEncoder::new_with_quality(&mut w, 98)
            .encode_image(&gray8)
            .expect("encode gray8 jpg");
    }

    // 16 bpp grayscale PNG
    let mut gray16: ImageBuffer<Luma<u16>, Vec<u16>> = ImageBuffer::new(32, 32);
    for (x, _, p) in gray16.enumerate_pixels_mut() {
        *p = if x < 16 {
            Luma([60 * 257])
        } else {
            Luma([180 * 257])
        };
    }
    gray16
        .save_with_format(&gray16_png_path, ImageFormat::Png)
        .expect("save gray16 png");

    // 24 bpp RGB PNG
    make_gradient_block([60, 70, 80], [180, 190, 200])
        .save_with_format(&rgb_png_path, ImageFormat::Png)
        .expect("save rgb24 png");

    // 32 bpp RGBA PNG
    let mut rgba = RgbaImage::new(32, 32);
    for (x, _, p) in rgba.enumerate_pixels_mut() {
        *p = if x < 16 {
            Rgba([60, 70, 80, 200])
        } else {
            Rgba([180, 190, 200, 255])
        };
    }
    rgba.save_with_format(&rgba_png_path, ImageFormat::Png)
        .expect("save rgba32 png");

    // JPEG output
    let out_jpg = Command::new(bin_path())
        .arg(&gray_png_path)
        .output()
        .expect("run imglevels jpg");
    assert!(
        out_jpg.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_jpg.stdout),
        String::from_utf8_lossy(&out_jpg.stderr)
    );
    let jpg_dir = tmp.path().join("leveled");
    assert_eq!(
        image::open(jpg_dir.join("01_gray8.jpg"))
            .expect("open 01_gray8.jpg")
            .color(),
        ColorType::L8
    );
    assert_eq!(
        image::open(jpg_dir.join("02_gray8.jpg"))
            .expect("open 02_gray8.jpg")
            .color(),
        ColorType::L8
    );
    assert_eq!(
        image::open(jpg_dir.join("03_gray16.jpg"))
            .expect("open 03_gray16.jpg")
            .color(),
        ColorType::L8
    );
    assert_eq!(
        image::open(jpg_dir.join("04_rgb24.jpg"))
            .expect("open 04_rgb24.jpg")
            .color(),
        ColorType::Rgb8
    );
    assert_eq!(
        image::open(jpg_dir.join("05_rgba32.jpg"))
            .expect("open 05_rgba32.jpg")
            .color(),
        ColorType::Rgb8
    );

    // PNG output
    let out_png = Command::new(bin_path())
        .arg(&gray_png_path)
        .args(["--png", "-o", "out_png"])
        .output()
        .expect("run imglevels png");
    assert!(
        out_png.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_png.stdout),
        String::from_utf8_lossy(&out_png.stderr)
    );
    let png_dir = tmp.path().join("out_png");
    assert_eq!(
        image::open(png_dir.join("01_gray8.png"))
            .expect("open 01_gray8.png")
            .color(),
        ColorType::L8
    );
    assert_eq!(
        image::open(png_dir.join("02_gray8.png"))
            .expect("open 02_gray8.png")
            .color(),
        ColorType::L8
    );
    assert_eq!(
        image::open(png_dir.join("03_gray16.png"))
            .expect("open 03_gray16.png")
            .color(),
        ColorType::L16
    );
    assert_eq!(
        image::open(png_dir.join("04_rgb24.png"))
            .expect("open 04_rgb24.png")
            .color(),
        ColorType::Rgb8
    );
    assert_eq!(
        image::open(png_dir.join("05_rgba32.png"))
            .expect("open 05_rgba32.png")
            .color(),
        ColorType::Rgba8
    );
}

#[test]
fn manual_lvl_skips_detection_for_folder_and_file() {
    let tmp = TempDir::new("manual_lvl");
    let gray_path = tmp.path().join("01_gray.png");
    let rgb_path = tmp.path().join("02_rgb.png");

    let mut gray = GrayImage::new(5, 1);
    for (x, val) in [10u8, 50, 125, 200, 240].into_iter().enumerate() {
        gray.put_pixel(x as u32, 0, Luma([val]));
    }
    gray.save_with_format(&gray_path, ImageFormat::Png)
        .expect("save gray png");

    let mut rgb = RgbImage::new(2, 1);
    rgb.put_pixel(0, 0, Rgb([10, 50, 125]));
    rgb.put_pixel(1, 0, Rgb([200, 240, 125]));
    rgb.save_with_format(&rgb_path, ImageFormat::Png)
        .expect("save rgb png");

    // Folder mode with closed stdin: must NOT prompt or run detection
    let out_dir_cmd = Command::new(bin_path())
        .arg(tmp.path())
        .args(["--lvl", "50:200", "--png"])
        .stdin(Stdio::null())
        .output()
        .expect("run imglevels folder --lvl");
    assert!(
        out_dir_cmd.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_dir_cmd.stdout),
        String::from_utf8_lossy(&out_dir_cmd.stderr)
    );
    let stdout = String::from_utf8_lossy(&out_dir_cmd.stdout);
    assert!(
        stdout.contains("black=50, white=200"),
        "stdout was:\n{stdout}"
    );

    let out_gray = image::open(tmp.path().join("leveled").join("01_gray.png"))
        .expect("open out gray");
    assert_eq!(out_gray.color(), ColorType::L8);
    let gray_buf = out_gray.to_luma8();
    assert_eq!(gray_buf.get_pixel(0, 0).0[0], 0);
    assert_eq!(gray_buf.get_pixel(1, 0).0[0], 0);
    assert_eq!(gray_buf.get_pixel(2, 0).0[0], 128);
    assert_eq!(gray_buf.get_pixel(3, 0).0[0], 255);
    assert_eq!(gray_buf.get_pixel(4, 0).0[0], 255);

    let out_rgb = image::open(tmp.path().join("leveled").join("02_rgb.png"))
        .expect("open out rgb");
    assert_eq!(out_rgb.color(), ColorType::Rgb8);
    let rgb_buf = out_rgb.to_rgb8();
    assert_eq!(rgb_buf.get_pixel(0, 0).0, [0, 0, 128]);
    assert_eq!(rgb_buf.get_pixel(1, 0).0, [255, 255, 128]);

    // File mode with --lvl
    let out_file_cmd = Command::new(bin_path())
        .arg(&gray_path)
        .args(["--lvl", "50:200", "--png", "-o", "out_file"])
        .output()
        .expect("run imglevels file --lvl");
    assert!(
        out_file_cmd.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_file_cmd.stdout),
        String::from_utf8_lossy(&out_file_cmd.stderr)
    );
    assert!(tmp.path().join("out_file").join("01_gray.png").is_file());
    assert!(tmp.path().join("out_file").join("02_rgb.png").is_file());

    // Invalid ranges / conflicting flags must fail cleanly
    let bad_range = Command::new(bin_path())
        .arg(tmp.path())
        .args(["--lvl", "200:50"])
        .output()
        .expect("run imglevels bad range");
    assert!(!bad_range.status.success());

    let conflict_clip = Command::new(bin_path())
        .arg(tmp.path())
        .args(["--lvl", "50:200", "--clip", "1.0"])
        .output()
        .expect("run imglevels conflict");
    assert!(!conflict_clip.status.success());

    // Omitting PATH with --lvl processes the current working directory
    let out_cwd_cmd = Command::new(bin_path())
        .current_dir(tmp.path())
        .args(["--lvl", "50:200", "--png", "-o", "out_cwd"])
        .stdin(Stdio::null())
        .output()
        .expect("run imglevels cwd --lvl");
    assert!(
        out_cwd_cmd.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_cwd_cmd.stdout),
        String::from_utf8_lossy(&out_cwd_cmd.stderr)
    );
    let cwd_gray = image::open(tmp.path().join("out_cwd").join("01_gray.png"))
        .expect("open cwd gray")
        .to_luma8();
    assert_eq!(cwd_gray.get_pixel(0, 0).0[0], 0);
    assert_eq!(cwd_gray.get_pixel(2, 0).0[0], 128);
    assert_eq!(cwd_gray.get_pixel(4, 0).0[0], 255);
    assert!(tmp.path().join("out_cwd").join("02_rgb.png").is_file());

    // Omitting PATH without --lvl must fail
    let missing_path = Command::new(bin_path())
        .output()
        .expect("run imglevels missing path");
    assert!(!missing_path.status.success());
}
