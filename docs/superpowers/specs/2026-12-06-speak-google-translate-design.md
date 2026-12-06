# Speak translated: stage timings and Google Translate option

Approved by the user on 2026-12-06 («نعم، ابدأ») after the comparison of Claude and Google Translate.

## Why

The user wants each sentence to reach Meet faster. Before changing translators we measure where the time goes, then offer Google Cloud Translation as a fast option next to Claude.

## Part 1: stage timings

- `Stages` gains `transcribed` (the voice sentence's text arrived from speech-to-text) and `voice` (the first spoken audio reached the meeting device). `heard` stays the end of the speech segment (or the moment text was typed); `reached` stays the last sample played.
- The card shows the stage line as before, plus a detail line once it reached Meet: `Text {a} s · Translation {b} s · Voice {c} s · Speaking {d} s`.
  - Text: transcribed − heard (voice only; omitted for typed text).
  - Translation: translated − (transcribed or heard).
  - Voice: voice − sent (time to the first audio).
  - Speaking: reached − voice.
- Time waiting for review is never counted. The total on the stage line keeps its current meaning.

## Part 2: Google Translate option

- Speak settings gain **Translation service**: `Claude` (default) or `Google Translate (fast)`, stored as `translationProvider` in `speak_settings` (`claude` | `google`).
- The Google key is saved by the user through its own field (`speak_save_google_key`), stored in `speak_settings.googleTranslateApiKey`, never sent to the frontend (`speak_has_google_key` returns a bool), never logged.
- Choosing Google asks for consent once (`google-translate` consent key): sentences are sent to Google Cloud Translation.
- Google path: Cloud Translation v2 (`POST https://translation.googleapis.com/language/translate/v2`, `format: text`). Arabic input: translate to English (source auto-detected), emit the English at once, then back-translate English→Arabic for the review card. English input: spoken as typed/heard (no correction). The improvement level, glossary and meeting context are not used; the settings say so.
- Suggestions (✨) and enrichment still use Claude when its key and consent exist; otherwise they fail with a clear message. Starting with Google needs only the Google key and consent.
- Errors: bad/forbidden key → fatal "Google Translate rejected the key…" message; network/5xx/429 → retryable.

## Not in scope

Google glossaries (v3), Google LLM translation, changing the speech-end detection.
