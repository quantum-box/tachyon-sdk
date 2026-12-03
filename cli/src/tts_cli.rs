//! `tachyon tts` subcommand — AI text-to-speech.
//!
//! The API returns audio as base64. Gemini 3.8 TTS returns WAV for unary
//! requests. Older models or API versions may return raw PCM
//! (`audio/L16;codec=pcm;rate=24000`); this command wraps such payloads in a
//! WAV header locally so the saved file is always playable.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use base64::Engine as _;
use clap::{builder::PossibleValuesParser, Args, Subcommand};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use tachyon_sdk::apis::configuration::Configuration;
use tokio::io::AsyncReadExt;

use crate::client::ApiClient;

/// Default TTS model.
pub const DEFAULT_MODEL: &str = "gemini-2.5-flash-preview-tts";
/// Sample rate assumed for raw PCM responses that omit `rate=`.
const DEFAULT_PCM_SAMPLE_RATE: u32 = 24_000;
const VOICES_PATH: &str = "/v1/ai/audio/voices";
const VOICE_CLONE_PATH: &str = "/v1/ai/audio/voices/clone";
const MAX_VOICE_UPLOAD_BYTES: u64 = 5 * 1024 * 1024;

struct TtsModel {
    id: &'static str,
    description: &'static str,
}

const GEMINI_MODELS: &[TtsModel] = &[
    TtsModel {
        id: "gemini-3.8-flash-tts",
        description: "Google Gemini 3.8 Flash TTS (flagship)",
    },
    TtsModel {
        id: "gemini-3.8-flash-lite-tts",
        description: "Google Gemini 3.8 Flash-Lite TTS (fast, cost-efficient)",
    },
    TtsModel {
        id: "gemini-3.1-flash-tts-preview",
        description: "Google Gemini 3.1 Flash TTS Preview (legacy; migrate to Gemini 3.8)",
    },
    TtsModel {
        id: "gemini-2.5-flash-preview-tts",
        description: "Google Gemini 2.5 Flash Preview TTS",
    },
    TtsModel {
        id: "gemini-2.5-pro-preview-tts",
        description: "Google Gemini 2.5 Pro Preview TTS",
    },
];

const ELEVENLABS_MODELS: &[TtsModel] = &[
    TtsModel {
        id: "eleven_v4",
        description: "ElevenLabs Eleven v4",
    },
    TtsModel {
        id: "eleven_v4_turbo",
        description: "ElevenLabs Eleven v4 Turbo",
    },
    TtsModel {
        id: "eleven_v3",
        description: "ElevenLabs Eleven v3",
    },
    TtsModel {
        id: "eleven_multilingual_v2",
        description: "ElevenLabs Multilingual v2",
    },
    TtsModel {
        id: "eleven_flash_v2_5",
        description: "ElevenLabs Flash v2.5",
    },
    TtsModel {
        id: "eleven_flash_v2",
        description: "ElevenLabs Flash v2",
    },
];

fn tts_model_value_parser() -> PossibleValuesParser {
    PossibleValuesParser::new(
        GEMINI_MODELS
            .iter()
            .chain(ELEVENLABS_MODELS)
            .map(|model| model.id),
    )
}

#[derive(Debug, Clone, Args)]
pub struct TtsArgs {
    #[command(subcommand)]
    pub command: TtsCommand,
}

#[derive(Debug, Clone, Subcommand)]
pub enum TtsCommand {
    /// Convert text to speech audio and save it to a file
    Synthesize {
        /// Text to convert to speech
        #[arg(long, short = 't')]
        text: String,

        /// Model to use for synthesis. Run `tachyon tts models` for details.
        #[arg(
            long,
            short = 'm',
            default_value = DEFAULT_MODEL,
            value_parser = tts_model_value_parser()
        )]
        model: String,

        /// Gemini voice name or ElevenLabs voice ID (required for ElevenLabs).
        /// Run `tachyon tts voices list` for ElevenLabs voice IDs.
        #[arg(long, short = 'v')]
        voice: Option<String>,

        /// Audio format. Gemini uses wav. ElevenLabs supports mp3 (default), wav, or ogg.
        #[arg(long, short = 'f')]
        format: Option<String>,

        /// Save audio to this local file path. Defaults to
        /// `speech.<ext>` in the current directory, where <ext> follows
        /// the returned MIME type (e.g. speech.wav).
        #[arg(long, short = 'o')]
        output: Option<String>,

        /// Print the result as JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },

    /// List supported TTS models and Gemini voices
    Models,

    /// Manage voices in the tenant's ElevenLabs workspace
    Voices {
        #[command(subcommand)]
        command: VoiceCommand,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum VoiceCommand {
    /// List ElevenLabs voices and their IDs
    List {
        /// Cursor returned by the previous page
        #[arg(long)]
        next_page_token: Option<String>,

        /// Print the result as JSON
        #[arg(long)]
        json: bool,
    },

    /// Create an Instant Voice Clone from audio recordings
    Clone {
        /// Display name for the cloned voice
        #[arg(long)]
        name: String,

        /// Path to a recording you have permission to use. Repeat for multiple files.
        #[arg(long, required = true)]
        sample: Vec<PathBuf>,

        /// Print the result as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Serialize)]
struct SynthesizeSpeechRequest {
    text: String,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    voice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SynthesizeSpeechResponse {
    audio_b64: String,
    mime_type: String,
    model: String,
    cost_nanodollars: i64,
}

#[derive(Debug, Serialize)]
struct SynthesizeSpeechOutput {
    path: String,
    mime_type: String,
    model: String,
    bytes: usize,
    cost_nanodollars: i64,
    /// True when the API returned raw PCM and the CLI wrapped it in WAV.
    wrapped_pcm: bool,
}

#[derive(Debug, Deserialize, Serialize)]
struct VoiceSummary {
    voice_id: String,
    name: String,
    category: Option<String>,
    preview_url: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct VoicePage {
    voices: Vec<VoiceSummary>,
    has_more: bool,
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct ClonedVoice {
    voice_id: String,
    requires_verification: bool,
}

pub async fn run(args: &TtsArgs, config: &Configuration, tenant_id: &str) -> Result<()> {
    match &args.command {
        TtsCommand::Synthesize {
            text,
            model,
            voice,
            format,
            output,
            json,
        } => {
            synthesize(
                config,
                tenant_id,
                text,
                model,
                voice.as_deref(),
                format.as_deref(),
                output.as_deref(),
                *json,
            )
            .await
        }
        TtsCommand::Models => {
            list_models();
            Ok(())
        }
        TtsCommand::Voices { command } => {
            let api = ApiClient::new(config, tenant_id)?;
            match command {
                VoiceCommand::List {
                    next_page_token,
                    json,
                } => list_voices(&api, next_page_token.as_deref(), *json).await,
                VoiceCommand::Clone { name, sample, json } => {
                    clone_voice(&api, name, sample, *json).await
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn synthesize(
    config: &Configuration,
    tenant_id: &str,
    text: &str,
    model: &str,
    voice: Option<&str>,
    format: Option<&str>,
    output: Option<&str>,
    json: bool,
) -> Result<()> {
    let elevenlabs = ELEVENLABS_MODELS.iter().any(|entry| entry.id == model);
    ensure!(
        !elevenlabs || voice.is_some_and(|id| !id.trim().is_empty()),
        "ElevenLabs requires --voice <VOICE_ID>. Run `tachyon tts voices list` to find an ID."
    );
    let format = format.unwrap_or(if elevenlabs { "mp3" } else { "wav" });
    let api = ApiClient::new(config, tenant_id)?;

    if !json {
        println!("Synthesizing speech with model: {model}");
        if let Some(v) = voice {
            println!("Voice: {v}");
        }
        println!("Text: {text}");
    }

    let result: SynthesizeSpeechResponse = api
        .post(
            "/v1/audio/speech",
            &SynthesizeSpeechRequest {
                text: text.to_string(),
                model: model.to_string(),
                voice: voice.map(String::from),
                format: Some(format.to_string()),
            },
        )
        .await?;

    let raw = base64::engine::general_purpose::STANDARD
        .decode(&result.audio_b64)
        .context("Failed to decode base64 audio data")?;

    // Older API versions return the raw PCM Gemini produces. Wrap it in a
    // WAV header locally so the saved file is playable everywhere.
    let (audio_bytes, mime_type, wrapped_pcm) = match pcm_sample_rate_from_mime(&result.mime_type) {
        Some(rate) => (
            wrap_pcm_in_wav(&raw, rate, 1, 16),
            "audio/wav".to_string(),
            true,
        ),
        None => (raw, result.mime_type.clone(), false),
    };

    let ext = extension_for_mime(&mime_type);
    let path = output
        .map(str::to_string)
        .unwrap_or_else(|| format!("speech.{ext}"));

    if let Some(actual) = Path::new(&path).extension().and_then(|e| e.to_str()) {
        if !actual.eq_ignore_ascii_case(ext) && ext != "bin" {
            eprintln!(
                "warning: API returned {mime_type} but output path ends with .{actual}; \
                 the file content is {ext}"
            );
        }
    }

    tokio::fs::write(&path, &audio_bytes)
        .await
        .with_context(|| format!("Failed to write audio to {path}"))?;

    if json {
        let out = SynthesizeSpeechOutput {
            path,
            mime_type,
            model: result.model,
            bytes: audio_bytes.len(),
            cost_nanodollars: result.cost_nanodollars,
            wrapped_pcm,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }

    println!();
    println!("Synthesized audio using {}", result.model);
    println!("MIME type: {mime_type}");
    if wrapped_pcm {
        println!(
            "(API returned raw PCM {}; wrapped in a WAV header)",
            result.mime_type
        );
    }
    let cost_usd = result.cost_nanodollars as f64 / 1_000_000_000.0;
    println!("Cost: ${cost_usd:.6}");
    println!("Audio size: {} bytes", audio_bytes.len());
    println!("Saved to: {path}");

    Ok(())
}

/// Returns the PCM sample rate when `mime_type` denotes raw PCM
/// (`audio/L16` / `audio/pcm`), or `None` for container formats.
pub fn pcm_sample_rate_from_mime(mime_type: &str) -> Option<u32> {
    let mut parts = mime_type.split(';').map(str::trim);
    let media_type = parts.next()?.to_ascii_lowercase();
    if media_type != "audio/l16" && media_type != "audio/pcm" {
        return None;
    }
    let rate = parts
        .filter_map(|param| param.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("rate"))
        .and_then(|(_, value)| value.trim().parse::<u32>().ok())
        .filter(|rate| *rate > 0)
        .unwrap_or(DEFAULT_PCM_SAMPLE_RATE);
    Some(rate)
}

/// Wraps raw little-endian PCM samples in a canonical 44-byte RIFF/WAVE
/// header.
pub fn wrap_pcm_in_wav(
    pcm: &[u8],
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
) -> Vec<u8> {
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);

    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

/// Maps an audio MIME type to a file extension.
pub fn extension_for_mime(mime_type: &str) -> &'static str {
    let media_type = mime_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match media_type.as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" => "ogg",
        "audio/flac" => "flac",
        "audio/aac" => "aac",
        _ => "bin",
    }
}

fn list_models() {
    println!("Gemini TTS models (WAV):");
    println!();
    for model in GEMINI_MODELS {
        let default_marker = if model.id == DEFAULT_MODEL {
            " (default)"
        } else {
            ""
        };
        println!("  {:36} {}{}", model.id, model.description, default_marker);
    }
    println!();
    println!("Gemini voices:");
    let voices = [
        "Zephyr",
        "Puck",
        "Charon",
        "Kore",
        "Fenrir",
        "Leda",
        "Orus",
        "Aoede",
        "Callirrhoe",
        "Autonoe",
        "Enceladus",
        "Iapetus",
        "Umbriel",
        "Algieba",
        "Despina",
        "Erinome",
        "Algenib",
        "Rasalgethi",
        "Laomedeia",
        "Achernar",
        "Alnilam",
        "Schedar",
        "Gacrux",
        "Pulcherrima",
        "Achird",
        "Zubenelgenubi",
        "Vindemiatrix",
        "Sadachbia",
        "Sadaltager",
        "Sulafat",
    ];
    for voice in &voices {
        println!("  {voice}");
    }
    println!();
    println!("ElevenLabs TTS models (MP3, WAV, OGG):");
    for model in ELEVENLABS_MODELS {
        println!("  {:36} {}", model.id, model.description);
    }
    println!("Use `tachyon tts voices list` to find ElevenLabs voice IDs.");
}

async fn list_voices(api: &ApiClient, next_page_token: Option<&str>, json: bool) -> Result<()> {
    let page: VoicePage = match next_page_token {
        Some(token) => {
            api.get_query(VOICES_PATH, &[("next_page_token", token)])
                .await?
        }
        None => api.get(VOICES_PATH).await?,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&page)?);
        return Ok(());
    }

    if page.voices.is_empty() {
        println!("No ElevenLabs voices on this page.");
    } else {
        println!("VOICE ID\tNAME\tCATEGORY");
        for voice in page.voices {
            println!(
                "{}\t{}\t{}",
                voice.voice_id,
                voice.name,
                voice.category.as_deref().unwrap_or("")
            );
        }
    }
    if let Some(token) = page.next_page_token {
        println!("Next page token: {token}");
    }
    Ok(())
}

async fn clone_voice(api: &ApiClient, name: &str, samples: &[PathBuf], json: bool) -> Result<()> {
    let mut form = Form::new().text("name", name.to_owned());
    let mut remaining = MAX_VOICE_UPLOAD_BYTES;
    for path in samples {
        let filename = path
            .file_name()
            .with_context(|| format!("Missing filename for {}", path.display()))?
            .to_string_lossy()
            .into_owned();
        let mut bytes = Vec::new();
        tokio::fs::File::open(path)
            .await
            .with_context(|| format!("Open voice sample {}", path.display()))?
            .take(remaining + 1)
            .read_to_end(&mut bytes)
            .await
            .with_context(|| format!("Read voice sample {}", path.display()))?;
        ensure!(
            !bytes.is_empty(),
            "Voice sample {} is empty",
            path.display()
        );
        ensure!(
            bytes.len() as u64 <= remaining,
            "Voice samples exceed the 5 MiB upload limit"
        );
        remaining -= bytes.len() as u64;
        let mime_type = mime_guess::from_path(path).first_or_octet_stream();
        let part = Part::bytes(bytes)
            .file_name(filename)
            .mime_str(mime_type.as_ref())?;
        form = form.part("samples", part);
    }

    let voice: ClonedVoice = api.post_multipart_once(VOICE_CLONE_PATH, form).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&voice)?);
    } else {
        println!("Voice ID: {}", voice.voice_id);
        if voice.requires_verification {
            println!("Complete voice verification in ElevenLabs before synthesizing speech.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_mime_detection() {
        assert_eq!(
            pcm_sample_rate_from_mime("audio/L16;codec=pcm;rate=24000"),
            Some(24_000)
        );
        assert_eq!(
            pcm_sample_rate_from_mime("audio/L16"),
            Some(DEFAULT_PCM_SAMPLE_RATE)
        );
        assert_eq!(pcm_sample_rate_from_mime("audio/wav"), None);
        assert_eq!(pcm_sample_rate_from_mime("audio/mpeg"), None);
    }

    #[test]
    fn wav_header_layout() {
        let pcm = [0u8, 1, 2, 3];
        let wav = wrap_pcm_in_wav(&pcm, 24_000, 1, 16);
        assert_eq!(wav.len(), 48);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 40);
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24_000);
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 48_000);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 4);
        assert_eq!(&wav[44..], &pcm);
    }

    #[test]
    fn extension_mapping() {
        assert_eq!(extension_for_mime("audio/wav"), "wav");
        assert_eq!(extension_for_mime("audio/x-wav; charset=binary"), "wav");
        assert_eq!(extension_for_mime("audio/mpeg"), "mp3");
        assert_eq!(extension_for_mime("audio/ogg"), "ogg");
        assert_eq!(extension_for_mime("application/octet-stream"), "bin");
    }
}
