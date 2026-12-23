# 0005 — Speech-to-text on a whisper.cpp server on the user's network

- **Status:** Accepted (2026-11-08)
- **Context:** In-process whisper (`whisper-rs`) is slow or inaccurate on a modest laptop with
  `base.en`. Many users already run Ollama on a stronger desktop on the same network and point
  Tandem at it. They want speech-to-text to run there too. SPEC §6.3 already defines a `Lan`
  locality with a `confirmed` flag, and `router::privacy` already treats a confirmed LAN host as
  trusted for audio. No cloud speech consent exists yet.
- **Decision:**
  - Add `VoiceSettings.stt_engine` (`local` default, or `server`) and `stt_server_url`. The
    `server` engine is `audio::stt_server::WhisperServerStt`. It encodes each clip as 16 kHz mono
    WAV in memory, makes one multipart `POST` to whisper.cpp's `whisper-server` (`/inference`,
    `response_format=json`), and drops the clip. Nothing is written to disk or logged.
  - Locality comes from `router::locality::classify` with the **same** `ollama.confirmed_hosts`
    list. A host the user confirmed for Ollama is the same computer, so there is one list of
    "computers I control". Settings → Voice shows the same confirm checkbox and edits that list.
  - Audio is gated twice by `router::privacy::check(Modality::Audio, …)`:
    1. up front, from the configured address, so the user is told before recording and the mic
       never opens for an unconfirmed or cloud host;
    2. on every utterance, from the client's own `locality()`.
    `privacy.rs` itself is unchanged: an unconfirmed LAN host or any cloud host is refused, since
    `cloud_audio` consent does not exist yet.
  - Hands-free still needs the Silero VAD model locally. A `download_vad_model` command fetches it
    alone (about 2.3 MB), so server mode doesn't force a whisper download. It only runs on an
    explicit click (rule 10).
- **Not chosen:** the OpenAI `/v1/audio/transcriptions` shape as the only protocol. whisper-server
  can serve any path (`--inference-path`) and the client posts to whatever URL is configured, so
  OpenAI-compatible local servers that accept the same multipart fields also work. A dedicated
  OpenAI/cloud STT adapter waits for a cloud-speech consent flow.
- **Consequences:** No auth on the request. The server is trusted because it is on a network and
  computer the user controls, and the server host should firewall the port to the local subnet.
  Transcription errors from the server show as `voice.error.stt_server`.
