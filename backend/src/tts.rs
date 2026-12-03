use crate::{ApiError, ApiResult, State, domain::*};
use serde_json::{Value as V, json};
use sha2::{Digest, Sha256};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

fn cache_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env(
        "GROWSAFE_TTS_CACHE",
        &std::env::temp_dir().join("growsafe_tts").to_string_lossy(),
    ))
}
pub async fn prune_cache() {
    let keep = env("GROWSAFE_TTS_DISK_ITEMS", "5000")
        .parse::<usize>()
        .unwrap_or(5000);
    let Ok(mut dir) = tokio::fs::read_dir(cache_dir()).await else {
        return;
    };
    let mut files = Vec::new();
    while let Ok(Some(entry)) = dir.next_entry().await {
        let file = entry.file_name();
        let Some(hash) = file.to_str().and_then(|name| name.strip_suffix(".mp3")) else {
            continue;
        };
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(modified) = entry.metadata().await.and_then(|m| m.modified()) {
            files.push((modified, entry.path()));
        }
    }
    let remove = files.len().saturating_sub(keep);
    if remove > 0 {
        files.sort_unstable();
        for (_, path) in files.into_iter().take(remove) {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

pub async fn synthesize(app: &State, body: &V, user: i64) -> ApiResult<Vec<u8>> {
    let session = s(&body["session_id"]);
    let text = s(&body["text"]).trim();
    if session.is_empty() || session.len() > 128 || text.is_empty() {
        return Err(ApiError::new(403, "Chỉ đọc chữ của game trong phiên này"));
    }
    let mut allowed = false;
    for kind in ["game", "ask"] {
        if let Some(state) = app.store.get(&format!("{kind}:{session}")).await? {
            allowed |= state["owner"].as_i64() == Some(user)
                && a(&state["spoken"]).iter().any(|v| v == text);
        }
    }
    if !allowed {
        return Err(ApiError::new(403, "Chỉ đọc chữ của game trong phiên này"));
    }
    let cfg = &app.content.voices;
    let role = &cfg["roles"][s(&body["role"])];
    if role.is_null() {
        return Err(ApiError::new(400, "Không có vai giọng này"));
    }
    if app.model.fake() {
        return Err(ApiError::new(
            503,
            "Chưa nối model, dùng giọng của trình duyệt",
        ));
    }
    let text = cut(text, 600);
    let body = json!({"model":cfg["model"],"voice":role["voice"],"instructions":s(&role["instructions"]),
        "input":text.replace("111","một một một"),"response_format":"wav"});
    let hash = format!("{:x}", Sha256::digest(body.to_string()));
    let cache = cache_dir();
    let path = cache.join(format!("{hash}.mp3"));
    if let Ok(audio) = tokio::fs::read(&path).await {
        return Ok(audio);
    }
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        let mut response = app
            .http
            .post("https://openrouter.ai/api/v1/audio/speech")
            .bearer_auth(&app.model.key)
            .json(&body)
            .send()
            .await?
            .error_for_status()?;
        let mut wav = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                wav.len() + chunk.len() <= 8 * 1024 * 1024,
                "TTS response too large"
            );
            wav.extend_from_slice(&chunk);
        }
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "wav",
                "-i",
                "pipe:0",
                "-f",
                "mp3",
                "-codec:a",
                "libmp3lame",
                "-qscale:a",
                "4",
                "pipe:1",
            ])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow::anyhow!("ffmpeg stdin unavailable"))?;
        let (wrote, output) = tokio::join!(
            async move { stdin.write_all(&wav).await },
            child.wait_with_output()
        );
        wrote?;
        let output = output?;
        anyhow::ensure!(
            output.status.success() && !output.stdout.is_empty(),
            "ffmpeg conversion failed"
        );
        Ok::<_, anyhow::Error>(output.stdout)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| {
        ApiError::new(
            503,
            "Không đọc được lời của Tin, dùng giọng trình duyệt nhé",
        )
    })?;
    if tokio::fs::create_dir_all(&cache).await.is_ok() {
        let temp = cache.join(format!("{hash}.{}.tmp", id()));
        if tokio::fs::write(&temp, &result).await.is_ok() {
            let _ = tokio::fs::rename(&temp, &path).await;
        }
        let _ = tokio::fs::remove_file(temp).await;
    }
    Ok(result)
}
