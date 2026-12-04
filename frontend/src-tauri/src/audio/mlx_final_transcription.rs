use std::{path::{Path, PathBuf}, process::Stdio, time::Duration};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use tauri::{path::BaseDirectory, AppHandle, Manager, Runtime};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

use crate::parakeet_engine::TimestampedResult;

pub(crate) const EDGE_SECONDS: usize = 3;
const RATE: usize = 16_000;
const MAX_SAMPLES: usize = 30 * RATE;
const MAX_RESPONSE_BYTES: u32 = 1024 * 1024;

#[derive(Deserialize)]
struct WindowTranscript {
    tokens: Vec<String>,
    timestamps: Vec<f32>,
}

pub(crate) fn helper_path<R: Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    let path = app.path()
        .resolve("binaries/parakeet-mlx/parakeet-mlx", BaseDirectory::Resource)
        .ok()?;
    path.is_file().then_some(path)
}

struct DecoderProcess {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
}

impl DecoderProcess {
    fn spawn(helper: &Path, model: &Path) -> Result<Self> {
        let mut child = Command::new(helper)
            .arg(model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("Could not start Parakeet MLX")?;
        let input = child.stdin.take().context("No Parakeet MLX input")?;
        let output = child.stdout.take().context("No Parakeet MLX output")?;
        Ok(Self { child, input, output })
    }

    async fn request(&mut self, samples: &[f32]) -> Result<TimestampedResult> {
        let bytes: Vec<u8> = samples.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        let reply: WindowTranscript = timeout(Duration::from_secs(15), async {
            self.input.write_u32_le(samples.len() as u32).await?;
            self.input.write_all(&bytes).await?;
            let length = self.output.read_u32_le().await?;
            ensure!((1..=MAX_RESPONSE_BYTES).contains(&length), "Invalid Parakeet MLX reply");
            let mut reply = vec![0; length as usize];
            self.output.read_exact(&mut reply).await?;
            Ok::<_, anyhow::Error>(serde_json::from_slice(&reply)?)
        }).await.context("Parakeet MLX window timed out")??;
        ensure!(reply.tokens.len() == reply.timestamps.len(), "Unmatched Parakeet MLX token times");
        ensure!(reply.timestamps.iter().all(|seconds| seconds.is_finite() && *seconds >= 0.0),
            "Invalid Parakeet MLX token time");
        Ok(TimestampedResult {
            text: reply.tokens.concat().trim().to_owned(),
            tokens: reply.tokens,
            timestamps: reply.timestamps,
        })
    }
}

/// Reuse one model process for live captions and saved-audio refinement.
pub(crate) struct MlxDecoder {
    helper: PathBuf,
    model: PathBuf,
    process: Option<DecoderProcess>,
    restart_available: bool,
}

impl MlxDecoder {
    pub(crate) async fn start(helper: &Path, model: &Path) -> Result<Self> {
        let mut process = DecoderProcess::spawn(helper, model)?;
        // The reply confirms that the local model can actually load and run on Metal.
        process.request(&vec![0.0; RATE / 10]).await?;
        Ok(Self {
            helper: helper.to_owned(),
            model: model.to_owned(),
            process: Some(process),
            restart_available: true,
        })
    }

    pub(crate) fn is_running(&self) -> bool {
        self.process.is_some()
    }

    fn restart(&mut self) -> Result<()> {
        self.restart_available = false;
        self.process = Some(DecoderProcess::spawn(&self.helper, &self.model)?);
        Ok(())
    }

    pub(crate) fn prepare_final_pass(&mut self) -> Result<()> {
        // Give saved audio its own recovery opportunity, even if live captions failed.
        self.restart_available = true;
        if self.process.is_none() {
            self.restart()?;
        }
        Ok(())
    }

    async fn request(&mut self, samples: &[f32]) -> Result<TimestampedResult> {
        let process = self.process.as_mut().context("Parakeet MLX decoder is unavailable")?;
        let result = process.request(samples).await;
        if result.is_err() {
            if let Some(mut failed) = self.process.take() {
                // An interrupted request may have desynchronized the pipe.
                let _ = failed.child.kill().await;
            }
        }
        result
    }

    pub(crate) async fn decode(&mut self, samples: Vec<f32>) -> Result<TimestampedResult> {
        ensure!((1..=MAX_SAMPLES).contains(&samples.len()), "Invalid Parakeet MLX audio window");
        match self.request(&samples).await {
            Err(error) if self.restart_available => {
                log::warn!("Restarting Parakeet MLX after a decoder failure: {error}");
                self.restart()?;
                self.request(&samples).await.context("Parakeet MLX retry failed")
            }
            result => result,
        }
    }

    pub(crate) async fn text(&mut self, samples: Vec<f32>) -> Result<String> {
        if samples.len() <= MAX_SAMPLES {
            return Ok(self.decode(samples).await?.text);
        }
        let core = 24 * RATE;
        let edge = EDGE_SECONDS * RATE;
        let mut text = Vec::new();
        for start in (0..samples.len()).step_by(core) {
            let origin = start.saturating_sub(edge);
            let end = (start + core).min(samples.len());
            let result = self.decode(samples[origin..(end + edge).min(samples.len())].to_vec()).await?;
            if let Some((owned, _)) = super::final_transcription::owned_text(result, origin, start, end)? {
                text.push(owned);
            }
        }
        Ok(text.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[tokio::test]
    async fn retries_live_audio_once_and_recovers_saved_audio_after_a_second_exit() {
        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("fake-decoder");
        fs::write(&helper, r#"#!/usr/bin/perl
binmode STDIN;
binmode STDOUT;
$| = 1;
while (read(STDIN, my $length, 4) == 4) {
  my $bytes = unpack('V', $length) * 4;
  read(STDIN, my $audio, $bytes) == $bytes or exit 1;
  my $reply = '{"tokens":[],"timestamps":[]}';
  print pack('V', length($reply)), $reply;
}
"#).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();

        let mut decoder = MlxDecoder::start(&helper, directory.path()).await.unwrap();
        decoder.process.as_mut().unwrap().child.kill().await.unwrap();
        let audio = vec![0.0; RATE / 10];
        assert!(decoder.decode(audio.clone()).await.is_ok());
        assert!(!decoder.restart_available);

        decoder.process.as_mut().unwrap().child.kill().await.unwrap();
        assert!(decoder.decode(audio.clone()).await.is_err());
        assert!(!decoder.is_running());

        decoder.prepare_final_pass().unwrap();
        assert!(decoder.decode(audio).await.is_ok());
        assert!(decoder.is_running());
        decoder.process.as_mut().unwrap().child.kill().await.unwrap();
    }
}
