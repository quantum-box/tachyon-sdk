//! `tachyon image` subcommand — AI image generation.
//!
//! Usage:
//!   tachyon image generate --prompt "..." [options]

use anyhow::{Context, Result};
use base64::Engine as _;
use clap::{Args, Subcommand};
use reqwest::{header, Client};
use serde::{Deserialize, Serialize};
use tachyon_sdk::apis::configuration::Configuration;

use crate::client::ApiClient;

#[derive(Debug, Clone, Args)]
pub struct ImageArgs {
    #[command(subcommand)]
    pub command: ImageCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum ImageCommand {
    /// Generate an image from a text prompt
    Generate {
        /// Text prompt describing the image to generate
        #[arg(long, short = 'p')]
        prompt: String,

        /// Model to use for generation
        /// (e.g., gpt-image-2, gemini-nano-banana-3 (Nano Banana 3),
        ///  gpt-image-1.5, gpt-image-1, gpt-image-1-mini,
        ///  grok-2-image)
        #[arg(long, short = 'm', default_value = "gpt-image-2")]
        model: String,

        /// Image size: 1024x1024, 1024x1536, 1536x1024, or auto
        #[arg(long)]
        size: Option<String>,

        /// Quality: low, medium, or high
        #[arg(long)]
        quality: Option<String>,

        /// Output resolution: 1k, 2k, 4k, or 8k. Only supported with
        /// model=gemini-nano-banana-3 (default 1k; higher costs more).
        /// Cannot be combined with --size.
        #[arg(long)]
        resolution: Option<String>,

        /// Aspect ratio, e.g. 16:9. gemini-nano-banana-3 accepts 1:1,
        /// 2:3, 3:2, 3:4, 4:3, 4:5, 5:4, 9:16, 16:9, 21:9, 1:4, 4:1,
        /// 1:8, and 8:1
        #[arg(long)]
        aspect_ratio: Option<String>,

        /// Background: auto, opaque, or transparent. Only supported
        /// with model=gemini-nano-banana-3; transparent returns PNG,
        /// otherwise the image is JPEG.
        #[arg(long)]
        background: Option<String>,

        /// Number of images to generate (1-10)
        #[arg(long, default_value_t = 1)]
        n: u8,

        /// Response format: url or b64_json
        #[arg(long, default_value = "url")]
        response_format: String,

        /// Save generated image to this local file path
        #[arg(long, short = 'o')]
        output: Option<String>,

        /// Upload generated image to Tachyon Storage
        #[arg(long)]
        storage: bool,

        /// Reference image file paths for image-to-image generation.
        /// Repeat for multiple images (max 16). Each file must be
        /// PNG, JPEG, or WebP and < 25 MB. Only supported with
        /// model=gpt-image-2.
        ///
        /// Accepts `--reference-image`, `--reference`, or `-r`.
        #[arg(
            long = "reference-image",
            short = 'r',
            alias = "reference",
            value_name = "PATH"
        )]
        reference_images: Vec<String>,
    },
}

#[derive(Debug, Serialize)]
struct GenerateImageRequest {
    prompt: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<String>,
    n: u8,
    response_format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reference_images: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aspect_ratio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    background: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GenerateImageResponse {
    data: Vec<ImageData>,
    model: String,
    cost_nanodollars: i64,
}

#[derive(Debug, Deserialize)]
struct ImageData {
    url: Option<String>,
    b64_json: Option<String>,
    revised_prompt: Option<String>,
}

#[derive(Debug, Serialize)]
struct UploadUrlRequest {
    content_type: Option<String>,
    extension: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UploadUrlResponse {
    url: String,
    storage_key: String,
    expires_in_secs: u64,
}

#[derive(Debug, Serialize)]
struct ConfirmRequest {
    storage_key: String,
}

#[derive(Debug, Deserialize)]
struct ConfirmResponse {
    storage_key: String,
    url: String,
    content_length: u64,
}

/// Maximum decoded size per reference image (25 MB).
const MAX_REFERENCE_IMAGE_BYTES: u64 = 25 * 1024 * 1024;

/// Reads each reference image path, validates magic bytes and size,
/// and returns a list of base64-encoded payloads.
async fn load_reference_images(paths: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let metadata = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("Reference image not found: {path}"))?;
        if metadata.len() > MAX_REFERENCE_IMAGE_BYTES {
            anyhow::bail!(
                "Reference image {path} is {} bytes; max is {} bytes (25 MB)",
                metadata.len(),
                MAX_REFERENCE_IMAGE_BYTES
            );
        }
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("Failed to read reference image: {path}"))?;
        if !is_supported_reference_image(&bytes) {
            anyhow::bail!(
                "Reference image {path} is not a supported format \
                 (PNG, JPEG, or WebP required)"
            );
        }
        out.push(base64::engine::general_purpose::STANDARD.encode(&bytes));
    }
    Ok(out)
}

/// Detects PNG, JPEG, or WebP from magic bytes.
fn is_supported_reference_image(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return true;
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return true;
    }
    if bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return true;
    }
    false
}

/// Detects the image format from magic bytes and returns its file
/// extension. Models do not all return the format their name suggests
/// (Nano Banana 3 returns JPEG unless the background is transparent).
fn sniff_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// Builds the file path for one image of a generation.
///
/// A single image goes exactly where the user asked. Several images get
/// a numbered name with the extension of their actual format.
fn output_path(path: &str, index: usize, total: usize, ext: &str) -> String {
    if total <= 1 {
        return path.to_string();
    }
    let stem = [".png", ".jpg", ".jpeg", ".webp"]
        .iter()
        .find_map(|suffix| path.strip_suffix(suffix))
        .unwrap_or(path);
    format!("{stem}_{}.{ext}", index + 1)
}

/// Returns a warning when the file name promises a different format
/// than the bytes written to it.
fn extension_mismatch(path: &str, ext: &str) -> Option<String> {
    let actual = path.rsplit_once('.')?.1.to_ascii_lowercase();
    let actual = match actual.as_str() {
        "jpeg" => "jpg",
        "png" => "png",
        "jpg" => "jpg",
        "webp" => "webp",
        _ => return None,
    };
    (actual != ext)
        .then(|| format!("Note: the image is {ext}, but the file name ends in .{actual}"))
}

/// Fetch raw image bytes — either decode b64_json or download from URL.
async fn fetch_image_bytes(client: &Client, img: &ImageData) -> Result<(Vec<u8>, &'static str)> {
    if let Some(b64) = &img.b64_json {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .context("Failed to decode base64 image data")?;
        let ext = sniff_extension(&bytes).unwrap_or("png");
        return Ok((bytes, ext));
    }
    if let Some(url) = &img.url {
        let response = client
            .get(url)
            .send()
            .await
            .context("Failed to download image from URL")?;
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/png")
            .to_string();
        let ext = if content_type.contains("webp") {
            "webp"
        } else if content_type.contains("jpeg") || content_type.contains("jpg") {
            "jpg"
        } else {
            "png"
        };
        let bytes = response
            .bytes()
            .await
            .context("Failed to read image bytes from URL")?;
        return Ok((bytes.to_vec(), sniff_extension(&bytes).unwrap_or(ext)));
    }
    anyhow::bail!("Image has neither url nor b64_json data");
}

/// Save image bytes to a local file.
async fn save_to_file(path: &str, bytes: &[u8]) -> Result<()> {
    tokio::fs::write(path, bytes)
        .await
        .with_context(|| format!("Failed to write image to {path}"))?;
    println!("  Saved to: {path}");
    Ok(())
}

/// Upload image bytes to Tachyon Storage via presigned URL.
async fn upload_to_storage(api: &ApiClient, bytes: Vec<u8>, ext: &str) -> Result<()> {
    let content_type = match ext {
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        _ => "image/png",
    };

    // 1. Get presigned upload URL from Tachyon API
    let upload: UploadUrlResponse = api
        .post(
            "/v1/storage/upload-url",
            &UploadUrlRequest {
                content_type: Some(content_type.to_string()),
                extension: Some(ext.to_string()),
            },
        )
        .await?;

    println!(
        "  Upload URL valid for {}s — uploading...",
        upload.expires_in_secs
    );

    // 2. PUT image bytes directly to the presigned S3 URL (no Tachyon auth headers)
    let plain_client = Client::new();
    let put_status = plain_client
        .put(&upload.url)
        .header(header::CONTENT_TYPE, content_type)
        .body(bytes)
        .send()
        .await
        .context("Failed to upload image to storage")?
        .status();

    if !put_status.is_success() {
        anyhow::bail!("Storage upload failed with status: {put_status}");
    }

    // 3. Confirm the upload through Tachyon API
    let confirm: ConfirmResponse = api
        .post(
            "/v1/storage/confirm",
            &ConfirmRequest {
                storage_key: upload.storage_key,
            },
        )
        .await?;

    println!("  Storage key: {}", confirm.storage_key);
    println!(
        "  Stored: {} ({} bytes)",
        confirm.url, confirm.content_length
    );
    Ok(())
}

pub async fn run(args: &ImageArgs, config: &Configuration, tenant_id: &str) -> Result<()> {
    match &args.command {
        ImageCommand::Generate {
            prompt,
            model,
            size,
            quality,
            resolution,
            aspect_ratio,
            background,
            n,
            response_format,
            output,
            storage,
            reference_images,
        } => {
            generate(
                config,
                tenant_id,
                prompt,
                model,
                size.as_deref(),
                quality.as_deref(),
                resolution.as_deref(),
                aspect_ratio.as_deref(),
                background.as_deref(),
                *n,
                response_format,
                output.as_deref(),
                *storage,
                reference_images,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn generate(
    config: &Configuration,
    tenant_id: &str,
    prompt: &str,
    model: &str,
    size: Option<&str>,
    quality: Option<&str>,
    resolution: Option<&str>,
    aspect_ratio: Option<&str>,
    background: Option<&str>,
    n: u8,
    response_format: &str,
    output: Option<&str>,
    storage: bool,
    reference_image_paths: &[String],
) -> Result<()> {
    let api = ApiClient::new(config, tenant_id)?;

    // Pre-flight: reject reference images on unsupported models
    // before reading any files. The API enforces this server-side
    // too, but failing early avoids reading large files needlessly.
    let reference_images = if reference_image_paths.is_empty() {
        None
    } else {
        if model != "gpt-image-2" {
            anyhow::bail!(
                "--reference-image is only supported with --model gpt-image-2 \
                 (got: {model}). Pass `-m gpt-image-2` explicitly."
            );
        }
        if reference_image_paths.len() > 16 {
            anyhow::bail!(
                "Too many reference images: {} (max 16)",
                reference_image_paths.len()
            );
        }
        Some(load_reference_images(reference_image_paths).await?)
    };

    // When saving locally or to storage we need the raw bytes.
    // Prefer b64_json to avoid URL expiry issues.
    let effective_format = if (output.is_some() || storage) && response_format == "url" {
        "b64_json"
    } else {
        response_format
    };

    println!("Generating image with model: {model}");
    println!("Prompt: {prompt}");
    if let Some(refs) = &reference_images {
        println!("Reference images: {} attached", refs.len());
    }

    let result: GenerateImageResponse = api
        .post(
            "/v1/images/generations",
            &GenerateImageRequest {
                prompt: prompt.to_string(),
                model: model.to_string(),
                size: size.map(String::from),
                quality: quality.map(String::from),
                n,
                response_format: effective_format.to_string(),
                reference_images,
                resolution: resolution.map(String::from),
                aspect_ratio: aspect_ratio.map(String::from),
                background: background.map(String::from),
            },
        )
        .await?;

    println!(
        "\nGenerated {} image(s) using {}",
        result.data.len(),
        result.model
    );
    let cost_usd = result.cost_nanodollars as f64 / 1_000_000_000.0;
    println!("Cost: ${cost_usd:.6}");

    // Reuse the auth-aware reqwest client for URL downloads
    let dl_client = api.client.clone();

    for (i, img) in result.data.iter().enumerate() {
        println!("\n--- Image {} ---", i + 1);

        if let Some(rp) = &img.revised_prompt {
            println!("Revised prompt: {rp}");
        }

        if let Some(img_url) = &img.url {
            println!("URL: {img_url}");
        }

        if let Some(b64) = &img.b64_json {
            let preview = if b64.len() > 80 {
                format!("{}... ({} bytes total)", &b64[..80], b64.len())
            } else {
                b64.clone()
            };
            println!("Base64 data: {preview}");
        }

        // Save locally
        if let Some(path) = output {
            let (bytes, ext) = fetch_image_bytes(&dl_client, img).await?;
            let save_path = output_path(path, i, result.data.len(), ext);
            save_to_file(&save_path, &bytes).await?;
            if let Some(warning) = extension_mismatch(&save_path, ext) {
                println!("  {warning}");
            }
        }

        // Upload to Tachyon Storage
        if storage {
            let (bytes, detected_ext) = fetch_image_bytes(&dl_client, img).await?;
            upload_to_storage(&api, bytes, detected_ext).await?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser, Debug)]
    struct TestCli {
        #[command(subcommand)]
        cmd: ImageCommand,
    }

    fn parse_reference_images(args: &[&str]) -> Vec<String> {
        let cli = TestCli::try_parse_from(args).expect("parse should succeed");
        let ImageCommand::Generate {
            reference_images, ..
        } = cli.cmd;
        reference_images
    }

    #[test]
    fn reference_image_accepts_short_and_alias_forms() {
        // -r short, --reference alias, --reference-image canonical all populate the same Vec.
        let refs = parse_reference_images(&[
            "test",
            "generate",
            "--prompt",
            "hi",
            "-r",
            "a.png",
            "--reference",
            "b.png",
            "--reference-image",
            "c.png",
        ]);
        assert_eq!(refs, vec!["a.png", "b.png", "c.png"]);
    }

    #[test]
    fn detects_supported_image_formats() {
        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0];
        assert!(is_supported_reference_image(&png));

        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(is_supported_reference_image(&jpeg));

        let mut webp = vec![0u8; 12];
        webp[..4].copy_from_slice(b"RIFF");
        webp[8..12].copy_from_slice(b"WEBP");
        assert!(is_supported_reference_image(&webp));
    }

    #[test]
    fn rejects_unsupported_formats_and_too_short_buffers() {
        assert!(!is_supported_reference_image(&[0u8; 4]));
        assert!(!is_supported_reference_image(b"GIF89a\0\0\0\0\0\0"));
    }

    #[test]
    fn sniffs_the_extension_from_the_bytes() {
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0];
        assert_eq!(sniff_extension(&jpeg), Some("jpg"));
        let png = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(sniff_extension(&png), Some("png"));
        assert_eq!(sniff_extension(b"RIFF\0\0\0\0WEBP"), Some("webp"));
        assert_eq!(sniff_extension(b"GIF89a"), None);
    }

    #[test]
    fn numbers_several_outputs_with_the_real_extension() {
        assert_eq!(output_path("out.png", 0, 1, "jpg"), "out.png");
        assert_eq!(output_path("out.png", 0, 2, "jpg"), "out_1.jpg");
        assert_eq!(output_path("out", 1, 2, "png"), "out_2.png");
        assert!(extension_mismatch("out.png", "jpg").is_some());
        assert!(extension_mismatch("out.jpeg", "jpg").is_none());
        assert!(extension_mismatch("out", "jpg").is_none());
    }

    #[test]
    fn nano_banana_3_options_are_sent_only_when_given() {
        let cli = TestCli::try_parse_from([
            "test",
            "generate",
            "--prompt",
            "hi",
            "-m",
            "gemini-nano-banana-3",
            "--resolution",
            "2k",
            "--aspect-ratio",
            "16:9",
            "--background",
            "transparent",
        ])
        .expect("parse should succeed");
        let ImageCommand::Generate {
            resolution,
            aspect_ratio,
            background,
            ..
        } = cli.cmd;
        let request = |resolution, aspect_ratio, background| {
            serde_json::to_value(GenerateImageRequest {
                prompt: "hi".into(),
                model: "gemini-nano-banana-3".into(),
                size: None,
                quality: None,
                n: 1,
                response_format: "url".into(),
                reference_images: None,
                resolution,
                aspect_ratio,
                background,
            })
            .unwrap()
        };
        let with = request(resolution, aspect_ratio, background);
        assert_eq!(with["resolution"], "2k");
        assert_eq!(with["aspect_ratio"], "16:9");
        assert_eq!(with["background"], "transparent");
        let without = request(None, None, None);
        assert!(without.get("resolution").is_none());
        assert!(without.get("aspect_ratio").is_none());
        assert!(without.get("background").is_none());
    }

    #[tokio::test]
    async fn load_reference_images_round_trip_png() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ref.png");
        let png_bytes = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0xDE, 0xAD, 0xBE, 0xEF,
        ];
        tokio::fs::write(&path, &png_bytes).await.unwrap();
        let result = load_reference_images(&[path.to_string_lossy().into_owned()])
            .await
            .unwrap();
        assert_eq!(result.len(), 1);
        // Round-trip the base64 to verify content.
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&result[0])
            .unwrap();
        assert_eq!(decoded, png_bytes);
    }

    #[tokio::test]
    async fn load_reference_images_rejects_unknown_format() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ref.bin");
        tokio::fs::write(&path, b"GIF89a-not-supported")
            .await
            .unwrap();
        let err = load_reference_images(&[path.to_string_lossy().into_owned()])
            .await
            .unwrap_err();
        assert!(
            format!("{err}").contains("not a supported format"),
            "unexpected error: {err}"
        );
    }
}
