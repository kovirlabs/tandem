//! Speech-to-text on a whisper.cpp `whisper-server` the user runs on a computer they control,
//! e.g. a desktop with more CPU/GPU on the same network as a laptop.
//!
//! Each clip is encoded as WAV in memory, posted once, and dropped. Nothing is written to disk,
//! and neither the audio nor the transcript is logged. Whether audio may go to the server at
//! all is decided by `router::privacy::check(Modality::Audio, …)` in the controller, using the
//! honest `locality()` reported here (rule 2): an unconfirmed LAN host or any cloud host is
//! refused before a single byte is sent.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use url::Url;

use super::{AudioClip, AudioError, SttProvider, STT_SAMPLE_RATE};
use crate::providers::Locality;
use crate::router::locality;

/// whisper-server's default transcription route.
pub const DEFAULT_PATH: &str = "/inference";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Tidy what the user typed: trim, add `http://` if no scheme, and add `/inference` if there is
/// no path. Returns `""` for blank input. Anything unparseable is returned trimmed (the core
/// then treats it as unusable and as the least trusted locality).
pub fn normalise_url(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    };
    match Url::parse(&with_scheme) {
        Ok(mut url) => {
            if url.path().is_empty() || url.path() == "/" {
                url.set_path(DEFAULT_PATH);
            }
            url.to_string()
        }
        Err(_) => raw.to_string(),
    }
}

/// Mono 16-bit PCM WAV, in memory.
fn encode_wav(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_len = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX - 36);
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

#[derive(Deserialize)]
struct Reply {
    text: Option<String>,
    error: Option<String>,
}

/// A whisper.cpp server reachable over HTTP.
pub struct WhisperServerStt {
    client: reqwest::Client,
    url: Url,
    locality: Locality,
}

impl WhisperServerStt {
    /// `confirmed_hosts` are hosts the user said they control (shared with the Ollama setting).
    pub fn new(url: &str, confirmed_hosts: &[String]) -> Result<Self, AudioError> {
        let parsed = Url::parse(url)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
            .ok_or_else(|| AudioError::SttServer("the speech server address isn't valid".into()))?;
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| AudioError::SttServer(e.to_string()))?;
        Ok(Self {
            client,
            locality: locality::classify(parsed.as_str(), confirmed_hosts),
            url: parsed,
        })
    }
}

#[async_trait]
impl SttProvider for WhisperServerStt {
    fn locality(&self) -> Locality {
        self.locality
    }

    async fn transcribe(&self, clip: AudioClip) -> Result<String, AudioError> {
        if clip.sample_rate != STT_SAMPLE_RATE {
            return Err(AudioError::Stt(format!(
                "expected {STT_SAMPLE_RATE} Hz audio, got {} Hz",
                clip.sample_rate
            )));
        }
        // Same padding as the in-process engine: whisper needs at least ~1 s.
        let mut samples = clip.samples;
        let min = STT_SAMPLE_RATE as usize + STT_SAMPLE_RATE as usize / 10;
        if samples.len() < min {
            samples.resize(min, 0.0);
        }
        let wav = encode_wav(&samples, STT_SAMPLE_RATE);
        drop(samples);
        let part = Part::bytes(wav)
            .file_name("clip.wav")
            .mime_str("audio/wav")
            .map_err(|e| AudioError::SttServer(e.to_string()))?;
        let form = Form::new()
            .part("file", part)
            .text("response_format", "json")
            .text("temperature", "0.0");
        // Error strings carry the URL and status only, never the audio or the reply body.
        let resp = self
            .client
            .post(self.url.clone())
            .multipart(form)
            .send()
            .await
            .map_err(|e| AudioError::SttServer(e.without_url().to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(AudioError::SttServer(format!(
                "the server answered {status}"
            )));
        }
        let reply: Reply = resp
            .json()
            .await
            .map_err(|_| AudioError::SttServer("unexpected reply".into()))?;
        if reply.error.is_some() {
            return Err(AudioError::SttServer(
                "the server couldn't transcribe".into(),
            ));
        }
        Ok(reply.text.unwrap_or_default().trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn normalise_adds_scheme_and_path() {
        assert_eq!(normalise_url("  "), "");
        assert_eq!(
            normalise_url(" 192.168.1.20:8178 "),
            "http://192.168.1.20:8178/inference"
        );
        assert_eq!(
            normalise_url("http://desk.lan:8178/"),
            "http://desk.lan:8178/inference"
        );
        assert_eq!(
            normalise_url("https://desk.lan/v1/audio/transcriptions"),
            "https://desk.lan/v1/audio/transcriptions"
        );
        assert_eq!(normalise_url("http://[bad"), "http://[bad");
    }

    #[test]
    fn rejects_bad_addresses() {
        for u in [
            "",
            "not a url",
            "ftp://desk.lan/inference",
            "file:///etc/passwd",
        ] {
            assert!(WhisperServerStt::new(u, &[]).is_err(), "{u}");
        }
    }

    #[test]
    fn locality_is_honest() {
        let lan = "http://192.168.1.20:8178/inference";
        let p = |u: &str, hosts: &[String]| WhisperServerStt::new(u, hosts).map(|s| s.locality());
        assert_eq!(p(lan, &[]).ok(), Some(Locality::Lan { confirmed: false }));
        assert_eq!(
            p(lan, &["192.168.1.20".into()]).ok(),
            Some(Locality::Lan { confirmed: true })
        );
        assert_eq!(
            p("http://127.0.0.1:8178/inference", &[]).ok(),
            Some(Locality::Local)
        );
        assert_eq!(
            p("https://stt.example.com/inference", &[]).ok(),
            Some(Locality::Cloud)
        );
    }

    #[test]
    fn wav_header_and_samples() {
        let wav = encode_wav(&[0.0, 1.0, -1.0, 2.0], 16_000);
        assert_eq!(wav.len(), 44 + 8);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            16_000
        );
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]), 8);
        let s = |i: usize| i16::from_le_bytes([wav[44 + i * 2], wav[45 + i * 2]]);
        assert_eq!((s(0), s(1), s(2), s(3)), (0, i16::MAX, -i16::MAX, i16::MAX));
    }

    /// One-shot HTTP server on 127.0.0.1 that captures the request and sends `response`.
    async fn serve_once(response: &'static str) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap_or_else(|e| panic!("{e}"));
            let mut req = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req);
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let len = text[..head_end].lines().find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    });
                    let done = match len {
                        Some(len) => req.len() >= head_end + 4 + len,
                        // Chunked body: ends with the zero-length chunk.
                        None => req.ends_with(b"0\r\n\r\n"),
                    };
                    if done {
                        break;
                    }
                }
            }
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.shutdown().await;
            req
        });
        (format!("http://{addr}/inference"), handle)
    }

    fn clip(secs: f32) -> AudioClip {
        AudioClip {
            samples: vec![0.1; (STT_SAMPLE_RATE as f32 * secs) as usize],
            sample_rate: STT_SAMPLE_RATE,
        }
    }

    #[tokio::test]
    async fn posts_wav_and_reads_text() {
        let body = r#"{"text":"  Help me start my essay. \n"}"#;
        let resp: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (url, server) = serve_once(resp).await;
        let stt = WhisperServerStt::new(&url, &[]).unwrap_or_else(|e| panic!("{e}"));
        let text = stt
            .transcribe(clip(0.5))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(text, "Help me start my essay.");
        let req = server.await.unwrap_or_else(|e| panic!("{e}"));
        let req = String::from_utf8_lossy(&req);
        assert!(
            req.starts_with("POST /inference "),
            "{}",
            &req[..40.min(req.len())]
        );
        assert!(req.contains("name=\"file\"; filename=\"clip.wav\""));
        assert!(req.contains("RIFF") && req.contains("WAVE"));
        assert!(req.contains("name=\"response_format\"\r\n\r\njson"));
    }

    #[tokio::test]
    async fn server_errors_are_reported() {
        let (url, _s) = serve_once(
            "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        )
        .await;
        let stt = WhisperServerStt::new(&url, &[]).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            stt.transcribe(clip(1.0)).await,
            Err(AudioError::SttServer(_))
        ));

        let body = r#"{"error":"failed to read audio"}"#;
        let resp: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (url, _s) = serve_once(resp).await;
        let stt = WhisperServerStt::new(&url, &[]).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            stt.transcribe(clip(1.0)).await,
            Err(AudioError::SttServer(_))
        ));
    }

    #[tokio::test]
    async fn unreachable_server_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        drop(listener);
        let stt = WhisperServerStt::new(&format!("http://{addr}/inference"), &[])
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(
            stt.transcribe(clip(1.0)).await,
            Err(AudioError::SttServer(_))
        ));
    }

    #[tokio::test]
    async fn wrong_sample_rate_is_rejected_without_sending() {
        let stt = WhisperServerStt::new("http://192.168.1.20:8178/inference", &[])
            .unwrap_or_else(|e| panic!("{e}"));
        let clip = AudioClip {
            samples: vec![0.0; 100],
            sample_rate: 44_100,
        };
        assert!(matches!(
            stt.transcribe(clip).await,
            Err(AudioError::Stt(_))
        ));
    }
}
