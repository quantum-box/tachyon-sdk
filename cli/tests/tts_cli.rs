use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::thread;

use base64::Engine as _;
use serde_json::Value;
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tachyon")
}

fn isolated_command(home: &Path) -> Command {
    let mut cmd = Command::new(bin());
    cmd.env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TACHYON_TENANT_ID", "tn_test1234567890")
        .env("TACHYON_API_KEY", "test-token")
        .env_remove("TACHYON_CONFIG")
        .env_remove("TACHYON_PROFILE")
        .current_dir(home);
    cmd
}

fn start_server(body: String) -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    start_server_with_status("200 OK", body)
}

fn start_server_with_status(
    status: &'static str,
    body: String,
) -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&mut stream);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            headers.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let content_length = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, value)| value.trim().parse().unwrap());
        let mut request_body = vec![0; content_length];
        reader.read_exact(&mut request_body).unwrap();
        tx.send(format!(
            "{headers}{}",
            String::from_utf8_lossy(&request_body)
        ))
        .unwrap();

        let response = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).unwrap();
    });
    (url, rx, handle)
}

fn request_json_body(request: &str) -> Value {
    let body = request.split("\r\n\r\n").nth(1).unwrap();
    serde_json::from_str(body).unwrap()
}

fn speech_response(audio: &[u8], mime_type: &str) -> String {
    speech_response_for_model(audio, mime_type, "gemini-2.5-flash-preview-tts")
}

fn speech_response_for_model(audio: &[u8], mime_type: &str, model: &str) -> String {
    let audio_b64 = base64::engine::general_purpose::STANDARD.encode(audio);
    serde_json::json!({
        "audio_b64": audio_b64,
        "mime_type": mime_type,
        "model": model,
        "cost_nanodollars": 0,
    })
    .to_string()
}

#[test]
fn tts_models_and_synthesize_help_list_the_supported_catalog() {
    let tmp = TempDir::new().unwrap();
    let output = isolated_command(tmp.path())
        .args(["tts", "models"])
        .output()
        .expect("run tachyon tts models");

    assert!(output.status.success());
    let models = String::from_utf8_lossy(&output.stdout);
    for model in [
        "gemini-3.8-flash-tts",
        "gemini-3.8-flash-lite-tts",
        "gemini-3.1-flash-tts-preview",
        "gemini-2.5-flash-preview-tts",
        "gemini-2.5-pro-preview-tts",
        "eleven_v4",
        "eleven_v4_turbo",
        "eleven_v3",
        "eleven_multilingual_v2",
        "eleven_flash_v2_5",
        "eleven_flash_v2",
    ] {
        assert!(models.contains(model), "missing {model} in:\n{models}");
    }
    assert!(models.contains("legacy; migrate to Gemini 3.8"), "{models}");
    assert!(models.contains("(default)"), "{models}");

    let help = isolated_command(tmp.path())
        .args(["tts", "synthesize", "--help"])
        .output()
        .expect("run tachyon tts synthesize --help");

    assert!(help.status.success());
    let help = String::from_utf8_lossy(&help.stdout);
    for model in [
        "gemini-3.8-flash-tts",
        "gemini-3.8-flash-lite-tts",
        "gemini-3.1-flash-tts-preview",
        "gemini-2.5-flash-preview-tts",
        "gemini-2.5-pro-preview-tts",
        "eleven_v4",
        "eleven_v4_turbo",
        "eleven_v3",
        "eleven_multilingual_v2",
        "eleven_flash_v2_5",
        "eleven_flash_v2",
    ] {
        assert!(help.contains(model), "missing {model} in:\n{help}");
    }
}

#[test]
fn tts_synthesize_rejects_models_outside_the_catalog() {
    let tmp = TempDir::new().unwrap();
    let output = isolated_command(tmp.path())
        .args([
            "tts",
            "synthesize",
            "--text",
            "hello",
            "--model",
            "gemini-9.9-fake-tts",
        ])
        .output()
        .expect("run tachyon tts synthesize with an unsupported model");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid value"), "{stderr}");
    assert!(stderr.contains("gemini-3.8-flash-tts"), "{stderr}");
    assert!(stderr.contains("gemini-3.8-flash-lite-tts"), "{stderr}");
}

#[test]
fn tts_synthesize_selects_gemini_3_8_models_and_writes_wav() {
    let wav = b"RIFF\x28\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\xc0\x5d\x00\x00\x80\xbb\x00\x00\x02\x00\x10\x00data\x04\x00\x00\x00\x01\x00\x02\x00";

    for model in ["gemini-3.8-flash-tts", "gemini-3.8-flash-lite-tts"] {
        let tmp = TempDir::new().unwrap();
        let (api_url, rx, handle) =
            start_server(speech_response_for_model(wav, "audio/wav", model));

        let output = isolated_command(tmp.path())
            .env("TACHYON_API_URL", api_url)
            .args([
                "tts",
                "synthesize",
                "--text",
                "hello",
                "--model",
                model,
                "--output",
                "out.wav",
            ])
            .output()
            .expect("run tachyon tts synthesize for a Gemini 3.8 model");

        assert!(
            output.status.success(),
            "tts synthesize failed for {model}\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        handle.join().unwrap();
        let request = rx.recv().unwrap();
        let body = request_json_body(&request);
        assert_eq!(body["model"], model);
        assert_eq!(body["format"], "wav");
        assert_eq!(std::fs::read(tmp.path().join("out.wav")).unwrap(), wav);
    }
}

#[test]
fn elevenlabs_synthesis_sends_voice_id_and_saves_the_requested_format() {
    for (options, format, mime) in [
        (&[][..], "mp3", "audio/mpeg"),
        (&["--format", "ogg"][..], "ogg", "audio/ogg"),
    ] {
        let tmp = TempDir::new().unwrap();
        let model = "eleven_v4";
        let audio = b"mock audio";
        let (api_url, rx, handle) = start_server(speech_response_for_model(audio, mime, model));
        let output = isolated_command(tmp.path())
            .env("TACHYON_API_URL", api_url)
            .args([
                "tts",
                "synthesize",
                "--model",
                model,
                "--voice",
                "voice_123",
                "--text",
                "こんにちは",
                "--json",
            ])
            .args(options)
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        handle.join().unwrap();
        let request = rx.recv().unwrap();
        let body = request_json_body(&request);
        assert_eq!(body["voice"], "voice_123");
        assert_eq!(body["model"], model);
        assert_eq!(body["format"], format);
        let filename = format!("speech.{format}");
        assert_eq!(std::fs::read(tmp.path().join(&filename)).unwrap(), audio);
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["path"], filename);
        assert_eq!(result["wrapped_pcm"], false);
    }
}

#[test]
fn elevenlabs_synthesis_requires_a_voice_id() {
    let tmp = TempDir::new().unwrap();
    let output = isolated_command(tmp.path())
        .args([
            "tts",
            "synthesize",
            "--model",
            "eleven_v3",
            "--text",
            "hello",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("requires --voice <VOICE_ID>"));
}

#[test]
fn voices_list_sends_the_cursor_and_returns_tenant_voice_ids() {
    let tmp = TempDir::new().unwrap();
    let expected = serde_json::json!({
        "voices": [
            {"voice_id": "voice_123", "name": "Narrator", "category": "cloned", "preview_url": null}
        ],
        "has_more": true,
        "next_page_token": "page3"
    });
    let (api_url, rx, handle) = start_server(expected.to_string());
    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "tts",
            "voices",
            "list",
            "--next-page-token",
            "page+&",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    handle.join().unwrap();
    let request = rx.recv().unwrap();
    assert!(
        request.starts_with("GET /v1/ai/audio/voices?next_page_token=page%2B%26 "),
        "{request}"
    );
    assert!(request.contains("authorization: Bearer test-token"));
    assert!(request.contains("x-operator-id: tn_test1234567890"));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result, expected);
}

#[test]
fn voices_clone_uploads_repeated_samples_and_returns_verification_status() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("recording.mp3"), b"first sample").unwrap();
    std::fs::write(tmp.path().join("recording.wav"), b"second sample").unwrap();
    let expected = serde_json::json!({"voice_id": "voice_123", "requires_verification": true});
    let (api_url, rx, handle) = start_server_with_status("201 Created", expected.to_string());
    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "tts",
            "voices",
            "clone",
            "--name",
            "ナレーター",
            "--sample",
            "recording.mp3",
            "--sample",
            "recording.wav",
            "--json",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    handle.join().unwrap();
    let request = rx.recv().unwrap();
    assert!(
        request.starts_with("POST /v1/ai/audio/voices/clone "),
        "{request}"
    );
    assert!(request.contains("authorization: Bearer test-token"));
    assert!(request.contains("x-operator-id: tn_test1234567890"));
    assert!(request.contains("content-type: multipart/form-data; boundary="));
    assert!(request.contains("name=\"name\"\r\n\r\nナレーター"));
    assert_eq!(request.matches("name=\"samples\"").count(), 2);
    for value in [
        "recording.mp3",
        "recording.wav",
        "first sample",
        "second sample",
    ] {
        assert!(request.contains(value), "{request}");
    }
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result, expected);
}

#[test]
fn tts_synthesize_requests_wav_and_writes_wav_file() {
    let tmp = TempDir::new().unwrap();
    let wav = b"RIFF\x28\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\xc0\x5d\x00\x00\x80\xbb\x00\x00\x02\x00\x10\x00data\x04\x00\x00\x00\x01\x00\x02\x00";
    let (api_url, rx, handle) = start_server(speech_response(wav, "audio/wav"));

    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "tts",
            "synthesize",
            "--text",
            "こんにちは",
            "--voice",
            "Kore",
            "--output",
            "out.wav",
        ])
        .output()
        .expect("run tachyon tts synthesize");

    assert!(
        output.status.success(),
        "tts synthesize failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    handle.join().unwrap();
    let req = rx.recv().unwrap();
    assert!(req.starts_with("POST /v1/audio/speech "), "{req}");
    assert!(req.contains("authorization: Bearer test-token"));
    assert!(req.contains("x-operator-id: tn_test1234567890"));
    let body = request_json_body(&req);
    assert_eq!(body["text"], "こんにちは");
    assert_eq!(body["model"], "gemini-2.5-flash-preview-tts");
    assert_eq!(body["voice"], "Kore");
    assert_eq!(body["format"], "wav");

    let saved = std::fs::read(tmp.path().join("out.wav")).unwrap();
    assert_eq!(saved, wav);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("MIME type: audio/wav"), "{stdout}");
    assert!(stdout.contains("Saved to: out.wav"), "{stdout}");
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("warning:"),
        "unexpected warning: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tts_synthesize_wraps_raw_pcm_from_older_api_and_defaults_output_path() {
    let tmp = TempDir::new().unwrap();
    let pcm: Vec<u8> = vec![1, 0, 2, 0, 3, 0, 4, 0];
    let (api_url, _rx, handle) =
        start_server(speech_response(&pcm, "audio/L16;codec=pcm;rate=24000"));

    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args(["tts", "synthesize", "--text", "hello", "--json"])
        .output()
        .expect("run tachyon tts synthesize");

    assert!(
        output.status.success(),
        "tts synthesize failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    handle.join().unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: Value = serde_json::from_str(&stdout).expect("json output");
    assert_eq!(json["path"], "speech.wav");
    assert_eq!(json["mime_type"], "audio/wav");
    assert_eq!(json["wrapped_pcm"], true);
    assert_eq!(json["bytes"], 44 + pcm.len());

    let saved = std::fs::read(tmp.path().join("speech.wav")).unwrap();
    assert_eq!(saved.len(), 44 + pcm.len());
    assert_eq!(&saved[0..4], b"RIFF");
    assert_eq!(&saved[8..12], b"WAVE");
    assert_eq!(
        u32::from_le_bytes(saved[24..28].try_into().unwrap()),
        24_000
    );
    assert_eq!(&saved[44..], &pcm[..]);
}

#[test]
fn tts_synthesize_warns_when_extension_mismatches_mime() {
    let tmp = TempDir::new().unwrap();
    let (api_url, _rx, handle) = start_server(speech_response(
        &[1, 0, 2, 0],
        "audio/L16;codec=pcm;rate=24000",
    ));

    let output = isolated_command(tmp.path())
        .env("TACHYON_API_URL", api_url)
        .args([
            "tts",
            "synthesize",
            "--text",
            "hello",
            "--output",
            "out.mp3",
        ])
        .output()
        .expect("run tachyon tts synthesize");

    assert!(output.status.success());
    handle.join().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("warning: API returned audio/wav but output path ends with .mp3"),
        "{stderr}"
    );
    assert!(tmp.path().join("out.mp3").exists());
}
