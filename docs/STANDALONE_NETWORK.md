# Standalone (closed) network – remote models

Meetily can use the speech-to-text and LLM models that run on your own closed network
(any OpenAI-compatible server), with no internet access and no local model downloads.

## What uses which model

| Area | Provider | Request |
|---|---|---|
| Transcription (live recording) | `custom-openai` (new) | `POST {endpoint}/audio/transcriptions` – multipart WAV, `model`, `language` |
| Summary | `custom-openai` (existing "Custom Server (OpenAI)") | `POST {endpoint}/chat/completions` |
| Recording | – | Audio capture only (no model) |

Both send `Authorization: Bearer <API key>`. Each model can have its own key.

## First run (onboarding)

On the "Setup Overview" screen click **Standalone network (use my organization's models)**,
fill in the endpoint (base URL ending in `/v1`), the STT model + key and the LLM model + key,
use **Test** on each, then **Finish setup**. Nothing is downloaded.

## Changing it later

* Settings → **Transcription** → `🌐 Custom Server` → Endpoint / API key / Model → *Save & use*.
  The refresh button lists the models the server exposes (`GET {endpoint}/models`).
  If your STT server uses a different path, change **API path**.
* Settings → **Summary** → `Custom Server (OpenAI)`.

## Internal CA

On Windows the app uses the OS TLS stack, so a CA installed in
*Trusted Root Certification Authorities* is trusted automatically.
Fallback: set one of `MEETILY_CA_BUNDLE`, `REQUESTS_CA_BUNDLE` or `SSL_CERT_FILE`
to a `.crt`/`.pem` file (user or system environment variable) and restart the app.

## Optional: default endpoint at build time

Set `NEXT_PUBLIC_STANDALONE_ENDPOINT=https://models.<your-network>/v1` when building
to pre-fill the endpoint fields.

## Building the Windows installer

Build on a machine/CI with internet access (e.g. GitHub Actions →
"Build and Test - Windows", `sign-build = false`), then copy the installer into the
closed network.

## Known limitations

* *Import & Retranscribe* (Beta) still uses local Whisper/Parakeet models only.
