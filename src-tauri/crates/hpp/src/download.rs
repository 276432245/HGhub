//! Offline downloads built on the loopback media transport.
use crate::{
    media::{PlaybackSelection, PreparedMedia},
    store::{atomic_write, now},
    PluginError, PluginManager, Result,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::{BufWriter, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

const MAX_PLAYLIST: u64 = 8 * 1024 * 1024;
const MAX_KEY: u64 = 1024 * 1024;
const MAX_SEGMENT: u64 = 256 * 1024 * 1024;
const FLUSH_INTERVAL: Duration = Duration::from_millis(400);
const SEGMENT_CONCURRENCY: usize = 4;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadMeta {
    pub id: String,
    pub title: String,
    pub plugin_id: String,
    pub media_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub kind: String,
    pub status: String,
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    pub segments_done: u32,
    pub segments_total: u32,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f64>,
}

pub struct Downloads {
    root: PathBuf,
    entries: Mutex<HashMap<String, DownloadMeta>>,
    jobs: Mutex<HashMap<String, CancellationToken>>,
}

impl Downloads {
    pub fn new(root: PathBuf) -> Self {
        let mut entries = HashMap::new();
        let mut interrupted = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&root) {
            for item in rd.flatten() {
                let id = item.file_name().to_string_lossy().to_string();
                if !Self::valid_id(&id) {
                    continue;
                }
                let path = item.path().join("meta.json");
                let Ok(bytes) = std::fs::read(&path) else { continue };
                let Ok(mut meta) = serde_json::from_slice::<DownloadMeta>(&bytes) else { continue };
                meta.id = id.clone();
                if meta.status == "downloading" {
                    meta.status = "failed".into();
                    meta.error = Some("应用已退出，下载已中断".into());
                    meta.updated_at = now();
                    interrupted.push(meta.clone());
                }
                entries.insert(id, meta);
            }
        }
        let downloads = Self {
            root,
            entries: Mutex::new(entries),
            jobs: Mutex::new(HashMap::new()),
        };
        for meta in interrupted {
            let _ = downloads.save_meta(&meta);
        }
        downloads
    }

    fn valid_id(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 64
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }

    fn dir_for(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn save_meta(&self, meta: &DownloadMeta) -> Result<()> {
        let dir = self.dir_for(&meta.id);
        std::fs::create_dir_all(&dir)?;
        let bytes = serde_json::to_vec_pretty(meta)
            .map_err(|e| PluginError::internal(format!("序列化下载信息失败：{e}")))?;
        atomic_write(&dir.join("meta.json"), &bytes)
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut DownloadMeta)) {
        let snapshot = {
            let mut entries = self.entries.lock().unwrap();
            let Some(meta) = entries.get_mut(id) else { return };
            change(meta);
            meta.updated_at = now();
            meta.clone()
        };
        let _ = self.save_meta(&snapshot);
    }

    pub fn list(&self, base: &str) -> Vec<Value> {
        let active: HashSet<String> = self.jobs.lock().unwrap().keys().cloned().collect();
        let mut stale = Vec::new();
        let mut items = Vec::new();
        {
            let mut entries = self.entries.lock().unwrap();
            for meta in entries.values_mut() {
                if meta.status == "downloading" && !active.contains(&meta.id) {
                    meta.status = "failed".into();
                    meta.error = Some("下载已中断".into());
                    meta.updated_at = now();
                    stale.push(meta.clone());
                }
            }
            for meta in entries.values() {
                let mut value = serde_json::to_value(meta).unwrap_or(Value::Null);
                if meta.status == "done" {
                    if let (Some(obj), Some(file)) = (value.as_object_mut(), meta.file.as_deref()) {
                        obj.insert(
                            "url".into(),
                            json!(format!("{base}/downloads/{}/{}", meta.id, file)),
                        );
                    }
                }
                items.push(value);
            }
        }
        for meta in stale {
            let _ = self.save_meta(&meta);
        }
        items.sort_by(|a, b| {
            b["createdAt"]
                .as_u64()
                .unwrap_or(0)
                .cmp(&a["createdAt"].as_u64().unwrap_or(0))
        });
        items
    }

    pub fn cancel(&self, id: &str) {
        if let Some(token) = self.jobs.lock().unwrap().get(id) {
            token.cancel();
        }
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        if !Self::valid_id(id) {
            return Err(PluginError::invalid("下载 ID 无效"));
        }
        if self.jobs.lock().unwrap().contains_key(id) {
            return Err(PluginError::invalid("下载正在进行，请先取消"));
        }
        self.entries.lock().unwrap().remove(id);
        let dir = self.dir_for(id);
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    pub fn file_path(&self, id: &str, file: &str) -> Option<PathBuf> {
        if !Self::valid_id(id)
            || file.is_empty()
            || file.len() > 128
            || file == "meta.json"
            || file.contains("..")
            || !file
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            return None;
        }
        let path = self.dir_for(id).join(file);
        path.is_file().then_some(path)
    }
}

fn check_cancel(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        Err(PluginError::cancelled())
    } else {
        Ok(())
    }
}

pub async fn start(manager: &Arc<PluginManager>, p: &Value) -> Result<Value> {
    let plugin_id = p["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::invalid("缺少 id"))?
        .to_string();
    let args = p["args"].clone();
    if !args.is_object() {
        return Err(PluginError::invalid("缺少 args"));
    }
    let bound = |v: Option<&Value>| -> Result<usize> {
        match v {
            None => Ok(0),
            Some(v) => v
                .as_u64()
                .filter(|n| *n < 16)
                .map(|n| n as usize)
                .ok_or_else(|| PluginError::invalid("播放流序号必须为 0 至 15 的整数")),
        }
    };
    let selection = PlaybackSelection {
        stream_index: bound(p.get("streamIndex"))?,
        resolver_id: p["resolverId"].as_str().map(String::from),
        resolver_host: p["resolverHost"].as_str().map(String::from),
        resolver_servers: if p.get("resolverServers").is_some() {
            serde_json::from_value(p["resolverServers"].clone())
                .map_err(|_| PluginError::invalid("resolverServers 必须为插件 ID 到线路 ID 的对象"))?
        } else {
            Default::default()
        },
        resolver_stream_index: bound(p.get("resolverStreamIndex"))?,
    };
    let title = p["title"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("未命名")
        .to_string();
    let media_id = args["mediaId"]
        .as_str()
        .or_else(|| args["articleId"].as_str())
        .or_else(|| args["channelId"].as_str())
        .unwrap_or("")
        .to_string();
    let playlist_id = args["playlistId"]
        .as_str()
        .map(String::from)
        .filter(|s| !s.is_empty());
    let episode_id = args["episodeId"]
        .as_str()
        .map(String::from)
        .filter(|s| !s.is_empty());
    let episode_label = p["episodeLabel"].as_str().map(String::from);
    let quality = p["quality"].as_str().map(String::from);

    {
        let entries = manager.downloads.entries.lock().unwrap();
        if let Some(existing) = entries.values().find(|m| {
            m.status == "downloading"
                && m.plugin_id == plugin_id
                && m.media_id == media_id
                && m.playlist_id == playlist_id
                && m.episode_id == episode_id
        }) {
            return Ok(json!({"id": existing.id, "existing": true}));
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    let meta = DownloadMeta {
        id: id.clone(),
        title,
        plugin_id: plugin_id.clone(),
        media_id,
        playlist_id,
        episode_id,
        episode_label,
        quality,
        format: String::new(),
        kind: String::new(),
        status: "downloading".into(),
        bytes_done: 0,
        bytes_total: None,
        segments_done: 0,
        segments_total: 0,
        created_at: now(),
        updated_at: now(),
        error: None,
        file: None,
        duration_sec: None,
    };
    manager.downloads.save_meta(&meta)?;
    manager
        .downloads
        .entries
        .lock()
        .unwrap()
        .insert(id.clone(), meta);
    let cancel = CancellationToken::new();
    manager
        .downloads
        .jobs
        .lock()
        .unwrap()
        .insert(id.clone(), cancel.clone());
    let task_manager = manager.clone();
    let task_id = id.clone();
    tokio::spawn(async move {
        let result = run_job(&task_manager, &task_id, plugin_id, args, selection, cancel.clone()).await;
        if let Err(error) = result {
            let canceled = cancel.is_cancelled() || error.code == "CANCELLED";
            task_manager.downloads.update(&task_id, |meta| {
                meta.status = if canceled { "canceled" } else { "failed" }.into();
                meta.error = Some(if canceled {
                    "已取消".into()
                } else {
                    error.message.clone()
                });
            });
        }
        task_manager.downloads.jobs.lock().unwrap().remove(&task_id);
    });
    Ok(json!({"id": id}))
}

async fn run_job(
    manager: &Arc<PluginManager>,
    id: &str,
    plugin_id: String,
    mut args: Value,
    selection: PlaybackSelection,
    cancel: CancellationToken,
) -> Result<()> {
    check_cancel(&cancel)?;
    // Avoid triggering the eager HLS warmup and playback-activity flag while downloading.
    if let Some(obj) = args.as_object_mut() {
        obj.insert("reason".into(), json!("preload"));
    }
    let request_id = uuid::Uuid::new_v4().to_string();
    let prepared = manager
        .prepare_media_selected(&plugin_id, args, selection, request_id)
        .await?;
    let session_id = prepared.session_id.clone();
    let result = download_prepared(manager, id, &prepared, &cancel).await;
    manager.sessions.release(&session_id);
    result
}

async fn download_prepared(
    manager: &Arc<PluginManager>,
    id: &str,
    prepared: &PreparedMedia,
    cancel: &CancellationToken,
) -> Result<()> {
    let dir = manager.downloads.dir_for(id);
    tokio::fs::create_dir_all(&dir).await?;
    let kind = if prepared.format == "hls" { "hls" } else { "file" };
    let duration = prepared.playback["durationSec"].as_f64();
    manager.downloads.update(id, |meta| {
        meta.format = prepared.format.clone();
        meta.kind = kind.into();
        meta.duration_sec = duration;
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| PluginError::internal(format!("无法创建下载客户端：{e}")))?;
    match prepared.format.as_str() {
        "hls" => download_hls(manager, id, &dir, &prepared.url, &client, cancel).await?,
        "progressive" => download_progressive(manager, id, &dir, &prepared.url, &client, cancel).await?,
        other => {
            return Err(PluginError::new(
                "UNSUPPORTED",
                format!("暂不支持下载该媒体格式：{other}"),
            ))
        }
    }
    manager.downloads.update(id, |meta| {
        meta.status = "done".into();
        meta.error = None;
    });
    Ok(())
}

async fn fetch_bytes_once(
    client: &reqwest::Client,
    url: &str,
    range: Option<(u64, u64)>,
    cancel: &CancellationToken,
    limit: u64,
) -> Result<Vec<u8>> {
    check_cancel(cancel)?;
    let mut request = client.get(url);
    if let Some((start, end)) = range {
        request = request.header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
    }
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(PluginError::cancelled()),
        result = request.send() => result.map_err(|e| PluginError::new("NETWORK", format!("媒体请求失败：{e}")))?,
    };
    let status = response.status();
    if !status.is_success() {
        return Err(PluginError::new("NETWORK", format!("媒体服务器返回 {status}")));
    }
    let mut data = Vec::new();
    let mut stream = response.bytes_stream();
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            next = tokio::time::timeout(Duration::from_secs(30), stream.next()) => next.map_err(|_| PluginError::timeout())?,
        };
        match next {
            Some(Ok(chunk)) => {
                if data.len() as u64 + chunk.len() as u64 > limit {
                    return Err(PluginError::new("UNSUPPORTED", "媒体资源超过单段下载上限"));
                }
                data.extend_from_slice(&chunk);
            }
            Some(Err(e)) => return Err(PluginError::new("NETWORK", format!("读取媒体失败：{e}"))),
            None => break,
        }
    }
    Ok(data)
}

async fn fetch_bytes(
    client: &reqwest::Client,
    url: &str,
    range: Option<(u64, u64)>,
    cancel: &CancellationToken,
    limit: u64,
) -> Result<Vec<u8>> {
    let mut last = None;
    for attempt in 0..2 {
        check_cancel(cancel)?;
        match fetch_bytes_once(client, url, range, cancel, limit).await {
            Ok(data) => return Ok(data),
            Err(error) if error.code == "CANCELLED" => return Err(error),
            Err(error) => {
                last = Some(error);
                if attempt == 0 {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| PluginError::new("NETWORK", "媒体下载失败")))
}

async fn fetch_playlist(
    client: &reqwest::Client,
    url: &str,
    cancel: &CancellationToken,
) -> Result<String> {
    let data = fetch_bytes(client, url, None, cancel, MAX_PLAYLIST).await?;
    let text = String::from_utf8(data)
        .map_err(|_| PluginError::new("UPSTREAM_CHANGED", "HLS 清单不是 UTF-8"))?;
    let text = text.trim_start_matches('\u{feff}').to_string();
    if !text.starts_with("#EXTM3U") {
        return Err(PluginError::new("UPSTREAM_CHANGED", "响应不是 HLS 清单"));
    }
    Ok(text)
}

fn is_master(text: &str) -> bool {
    text.lines().any(|line| line.trim().starts_with("#EXT-X-STREAM-INF:"))
}

fn parse_attributes(input: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = input.trim();
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let key = rest[..eq].trim().to_string();
        rest = &rest[eq + 1..];
        let value;
        if let Some(stripped) = rest.strip_prefix('"') {
            if let Some(end) = stripped.find('"') {
                value = stripped[..end].to_string();
                rest = stripped[end + 1..].trim_start_matches(',');
            } else {
                value = stripped.to_string();
                rest = "";
            }
        } else {
            let end = rest.find(',').unwrap_or(rest.len());
            value = rest[..end].trim().to_string();
            rest = if end < rest.len() { &rest[end + 1..] } else { "" };
        }
        out.push((key, value));
    }
    out
}

fn attr(line: &str, key: &str) -> Option<String> {
    let (_, attrs) = line.split_once(':')?;
    parse_attributes(attrs)
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
}

fn replace_uri(line: &str, new_uri: &str) -> String {
    if let Some(start) = line.find("URI=\"") {
        let after = &line[start + 5..];
        if let Some(end) = after.find('"') {
            let mut out = String::with_capacity(line.len() + new_uri.len());
            out.push_str(&line[..start + 5]);
            out.push_str(new_uri);
            out.push_str(&after[end..]);
            return out;
        }
    }
    line.to_string()
}

fn remove_attr(line: &str, key: &str) -> String {
    let Some((head, attrs)) = line.split_once(':') else {
        return line.to_string();
    };
    let pattern = format!(r#"(?:^|,){key}=("[^"]*"|[^,]*)"#);
    let Ok(re) = regex::Regex::new(&pattern) else {
        return line.to_string();
    };
    let cleaned = re.replace(attrs, "").to_string();
    let cleaned = cleaned.trim_matches(',').to_string();
    if cleaned.is_empty() {
        head.to_string()
    } else {
        format!("{head}:{cleaned}")
    }
}

struct Counters {
    file_index: u32,
    bytes_done: u64,
    segments_done: u32,
    segments_total: u32,
    last_flush: Instant,
}

fn flush_progress(manager: &Arc<PluginManager>, id: &str, counters: &mut Counters, force: bool) {
    if !force && counters.last_flush.elapsed() < FLUSH_INTERVAL {
        return;
    }
    counters.last_flush = Instant::now();
    let bytes_done = counters.bytes_done;
    let segments_done = counters.segments_done;
    let segments_total = counters.segments_total;
    manager.downloads.update(id, |meta| {
        meta.bytes_done = bytes_done;
        meta.segments_done = segments_done;
        meta.segments_total = segments_total;
    });
}

fn parse_byterange_single(value: &str) -> Result<(u64, u64)> {
    let (len, offset) = match value.trim().split_once('@') {
        Some((len, offset)) => (len, offset.parse::<u64>().map_err(|_| PluginError::new("UPSTREAM_CHANGED", "HLS BYTERANGE 无效"))?),
        None => (value.trim(), 0),
    };
    let len: u64 = len.parse().map_err(|_| PluginError::new("UPSTREAM_CHANGED", "HLS BYTERANGE 无效"))?;
    if len == 0 {
        return Err(PluginError::new("UPSTREAM_CHANGED", "HLS BYTERANGE 无效"));
    }
    Ok((offset, offset + len - 1))
}

fn parse_byterange_next(value: &str, previous_end: &mut Option<u64>) -> Result<(u64, u64)> {
    let (len, offset) = match value.trim().split_once('@') {
        Some((len, offset)) => (
            len,
            offset.parse::<u64>().map_err(|_| PluginError::new("UPSTREAM_CHANGED", "HLS BYTERANGE 无效"))?,
        ),
        None => (
            value.trim(),
            previous_end.ok_or_else(|| PluginError::new("UPSTREAM_CHANGED", "HLS BYTERANGE 缺少起始偏移"))?,
        ),
    };
    let len: u64 = len.parse().map_err(|_| PluginError::new("UPSTREAM_CHANGED", "HLS BYTERANGE 无效"))?;
    if len == 0 {
        return Err(PluginError::new("UPSTREAM_CHANGED", "HLS BYTERANGE 无效"));
    }
    *previous_end = Some(offset + len);
    Ok((offset, offset + len - 1))
}

struct MasterVariant {
    uri: String,
    bandwidth: u64,
    resolution: Option<String>,
    codecs: Option<String>,
    audio_group: Option<String>,
}

fn parse_master_variants(text: &str) -> Result<Vec<MasterVariant>> {
    let mut out = Vec::new();
    let mut pending: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-STREAM-INF:") {
            pending = Some(line.to_string());
        } else if line.starts_with('#') {
            continue;
        } else if let Some(info) = pending.take() {
            out.push(MasterVariant {
                uri: line.to_string(),
                bandwidth: attr(&info, "BANDWIDTH")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                resolution: attr(&info, "RESOLUTION"),
                codecs: attr(&info, "CODECS"),
                audio_group: attr(&info, "AUDIO"),
            });
        }
    }
    if out.is_empty() {
        return Err(PluginError::new("UPSTREAM_CHANGED", "HLS 主清单没有可用播放流"));
    }
    Ok(out)
}

fn select_audio(text: &str, group: Option<&str>) -> Option<String> {
    let group = group?;
    let mut fallback = None;
    for raw in text.lines() {
        let line = raw.trim();
        if !line.starts_with("#EXT-X-MEDIA:") {
            continue;
        }
        if attr(line, "TYPE").as_deref() != Some("AUDIO") {
            continue;
        }
        if attr(line, "GROUP-ID").as_deref() != Some(group) {
            continue;
        }
        let Some(uri) = attr(line, "URI") else { continue };
        if attr(line, "DEFAULT").as_deref() == Some("YES") {
            return Some(uri);
        }
        if fallback.is_none() {
            fallback = Some(uri);
        }
    }
    fallback
}

async fn download_hls(
    manager: &Arc<PluginManager>,
    id: &str,
    dir: &PathBuf,
    root_url: &str,
    client: &reqwest::Client,
    cancel: &CancellationToken,
) -> Result<()> {
    let text = fetch_playlist(client, root_url, cancel).await?;
    let mut counters = Counters {
        file_index: 0,
        bytes_done: 0,
        segments_done: 0,
        segments_total: 0,
        last_flush: Instant::now() - FLUSH_INTERVAL,
    };
    if is_master(&text) {
        let variants = parse_master_variants(&text)?;
        let chosen = variants
            .into_iter()
            .max_by_key(|variant| variant.bandwidth)
            .ok_or_else(|| PluginError::new("UPSTREAM_CHANGED", "HLS 主清单没有可用播放流"))?;
        let audio_uri = select_audio(&text, chosen.audio_group.as_deref());
        let audio = audio_uri.is_some();
        if let Some(uri) = audio_uri {
            download_media_playlist(
                manager, id, dir, client, cancel, &uri, "audio.m3u8", "audio_", &mut counters,
            )
            .await?;
        }
        download_media_playlist(
            manager, id, dir, client, cancel, &chosen.uri, "video.m3u8", "video_", &mut counters,
        )
        .await?;
        let mut index = String::from("#EXTM3U\n#EXT-X-VERSION:6\n");
        if audio {
            index.push_str("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"hghub-audio\",NAME=\"Audio\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\"\n");
        }
        let mut stream_inf = format!("#EXT-X-STREAM-INF:BANDWIDTH={}", chosen.bandwidth.max(1));
        if let Some(resolution) = &chosen.resolution {
            stream_inf.push_str(&format!(",RESOLUTION={resolution}"));
        }
        if let Some(codecs) = &chosen.codecs {
            stream_inf.push_str(&format!(",CODECS=\"{codecs}\""));
        }
        if audio {
            stream_inf.push_str(",AUDIO=\"hghub-audio\"");
        }
        index.push_str(&stream_inf);
        index.push_str("\nvideo.m3u8\n");
        tokio::fs::write(dir.join("index.m3u8"), index).await?;
        manager.downloads.update(id, |meta| {
            meta.file = Some("index.m3u8".into());
        });
    } else {
        download_media_playlist(
            manager, id, dir, client, cancel, root_url, "index.m3u8", "seg_", &mut counters,
        )
        .await?;
        manager.downloads.update(id, |meta| {
            meta.file = Some("index.m3u8".into());
        });
    }
    flush_progress(manager, id, &mut counters, true);
    Ok(())
}

struct PendingFetch {
    url: String,
    name: String,
    range: Option<(u64, u64)>,
    limit: u64,
    segment: bool,
}

#[allow(clippy::too_many_arguments)]
async fn download_media_playlist(
    manager: &Arc<PluginManager>,
    id: &str,
    dir: &PathBuf,
    client: &reqwest::Client,
    cancel: &CancellationToken,
    playlist_url: &str,
    out_name: &str,
    prefix: &str,
    counters: &mut Counters,
) -> Result<()> {
    let text = fetch_playlist(client, playlist_url, cancel).await?;
    if is_master(&text) {
        return Err(PluginError::new("UPSTREAM_CHANGED", "HLS 子清单结构异常"));
    }
    if !text.contains("#EXT-X-ENDLIST") && !text.contains("#EXT-X-PLAYLIST-TYPE:VOD") {
        return Err(PluginError::new("UNSUPPORTED", "直播或未结束的 HLS 暂不支持离线下载"));
    }
    let segments = text
        .lines()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count() as u32;
    if segments == 0 {
        return Err(PluginError::new("UPSTREAM_CHANGED", "HLS 清单没有分片"));
    }
    counters.segments_total += segments;
    flush_progress(manager, id, counters, true);
    let base_bytes = counters.bytes_done;
    let base_segments = counters.segments_done;
    let total_segments = counters.segments_total;
    let has_map = text.contains("#EXT-X-MAP:");
    let mut output = String::new();
    let mut pending: Vec<PendingFetch> = Vec::new();
    let mut pending_range: Option<(u64, u64)> = None;
    let mut previous_end: Option<u64> = None;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            output.push('\n');
            continue;
        }
        if trimmed.starts_with('#') {
            if trimmed.starts_with("#EXT-X-KEY:") || trimmed.starts_with("#EXT-X-SESSION-KEY:") {
                let method = attr(trimmed, "METHOD").unwrap_or_default();
                if method == "NONE" || method.is_empty() {
                    output.push_str(trimmed);
                    output.push('\n');
                    continue;
                }
                if method != "AES-128" {
                    return Err(PluginError::new(
                        "UNSUPPORTED",
                        format!("暂不支持 {method} 加密的 HLS 下载"),
                    ));
                }
                let uri = attr(trimmed, "URI")
                    .ok_or_else(|| PluginError::new("UPSTREAM_CHANGED", "HLS 加密缺少密钥地址"))?;
                let name = format!("{prefix}key_{}.bin", counters.file_index);
                counters.file_index += 1;
                pending.push(PendingFetch {
                    url: uri,
                    name: name.clone(),
                    range: None,
                    limit: MAX_KEY,
                    segment: false,
                });
                output.push_str(&replace_uri(trimmed, &name));
                output.push('\n');
                continue;
            }
            if trimmed.starts_with("#EXT-X-MAP:") {
                let uri = attr(trimmed, "URI")
                    .ok_or_else(|| PluginError::new("UPSTREAM_CHANGED", "HLS 初始化分片缺少地址"))?;
                let range = match attr(trimmed, "BYTERANGE") {
                    Some(value) => Some(parse_byterange_single(&value)?),
                    None => None,
                };
                let name = format!("{prefix}init_{}.mp4", counters.file_index);
                counters.file_index += 1;
                pending.push(PendingFetch {
                    url: uri,
                    name: name.clone(),
                    range,
                    limit: MAX_SEGMENT,
                    segment: false,
                });
                let line = replace_uri(&remove_attr(trimmed, "BYTERANGE"), &name);
                output.push_str(&line);
                output.push('\n');
                continue;
            }
            if let Some(value) = trimmed.strip_prefix("#EXT-X-BYTERANGE:") {
                pending_range = Some(parse_byterange_next(value, &mut previous_end)?);
                continue;
            }
            output.push_str(trimmed);
            output.push('\n');
            continue;
        }
        let range = pending_range.take();
        let ext = if has_map { "m4s" } else { "ts" };
        let name = format!("{prefix}seg_{:05}.{ext}", counters.file_index);
        counters.file_index += 1;
        pending.push(PendingFetch {
            url: trimmed.to_string(),
            name: name.clone(),
            range,
            limit: MAX_SEGMENT,
            segment: true,
        });
        output.push_str(&name);
        output.push('\n');
    }
    let progress = Arc::new(Mutex::new((
        0u64,
        0u32,
        Instant::now() - FLUSH_INTERVAL,
    )));
    let stream = futures_util::stream::iter(pending.into_iter().map(|task| {
        let manager = manager.clone();
        let dir = dir.clone();
        let client = client.clone();
        let cancel = cancel.clone();
        let id = id.to_string();
        let progress = progress.clone();
        async move {
            let data = fetch_bytes(&client, &task.url, task.range, &cancel, task.limit).await?;
            tokio::fs::write(dir.join(&task.name), &data).await?;
            let mut state = progress.lock().unwrap();
            state.0 += data.len() as u64;
            if task.segment {
                state.1 += 1;
            }
            if state.2.elapsed() >= FLUSH_INTERVAL {
                state.2 = Instant::now();
                let bytes_done = base_bytes + state.0;
                let segments_done = base_segments + state.1;
                drop(state);
                manager.downloads.update(&id, |meta| {
                    meta.bytes_done = bytes_done;
                    meta.segments_done = segments_done;
                    meta.segments_total = total_segments;
                });
            }
            Ok::<(), PluginError>(())
        }
    }));
    let results: Vec<Result<()>> = stream
        .buffer_unordered(SEGMENT_CONCURRENCY)
        .collect()
        .await;
    for result in results {
        result?;
    }
    let (extra_bytes, extra_segments, _) = *progress.lock().unwrap();
    counters.bytes_done = base_bytes + extra_bytes;
    counters.segments_done = base_segments + extra_segments;
    tokio::fs::write(dir.join(out_name), output).await?;
    flush_progress(manager, id, counters, true);
    Ok(())
}

async fn download_progressive(
    manager: &Arc<PluginManager>,
    id: &str,
    dir: &PathBuf,
    url: &str,
    client: &reqwest::Client,
    cancel: &CancellationToken,
) -> Result<()> {
    check_cancel(cancel)?;
    let request = client.get(url);
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(PluginError::cancelled()),
        result = request.send() => result.map_err(|e| PluginError::new("NETWORK", format!("媒体请求失败：{e}")))?,
    };
    let status = response.status();
    if !status.is_success() {
        return Err(PluginError::new("NETWORK", format!("媒体服务器返回 {status}")));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = if content_type.contains("mp4") {
        "mp4"
    } else if content_type.contains("webm") {
        "webm"
    } else if content_type.contains("mpeg") || content_type.contains("mp3") {
        "mp3"
    } else if content_type.contains("matroska") {
        "mkv"
    } else if content_type.starts_with("audio/") {
        "m4a"
    } else {
        "bin"
    };
    let file_name = format!("video.{ext}");
    let total = response.content_length();
    manager.downloads.update(id, |meta| {
        meta.bytes_total = total;
    });
    let mut file = tokio::fs::File::create(dir.join(&file_name)).await?;
    let mut stream = response.bytes_stream();
    let mut done: u64 = 0;
    let mut last_flush = Instant::now() - FLUSH_INTERVAL;
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            next = tokio::time::timeout(Duration::from_secs(30), stream.next()) => next.map_err(|_| PluginError::timeout())?,
        };
        match next {
            Some(Ok(chunk)) => {
                file.write_all(&chunk).await?;
                done += chunk.len() as u64;
                if last_flush.elapsed() >= FLUSH_INTERVAL {
                    last_flush = Instant::now();
                    manager.downloads.update(id, |meta| {
                        meta.bytes_done = done;
                        meta.bytes_total = total;
                    });
                }
            }
            Some(Err(e)) => return Err(PluginError::new("NETWORK", format!("读取媒体失败：{e}"))),
            None => break,
        }
    }
    file.flush().await?;
    drop(file);
    manager.downloads.update(id, |meta| {
        meta.bytes_done = done;
        meta.bytes_total = total;
        meta.file = Some(file_name.clone());
    });
    Ok(())
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GalleryExport {
    pub video_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_path: Option<String>,
    pub title: String,
    pub mime: String,
    pub direct: bool,
}

fn gallery_title(meta: &DownloadMeta) -> String {
    let mut parts = Vec::new();
    let title = meta.title.trim();
    if !title.is_empty() {
        parts.push(title.to_string());
    }
    if let Some(label) = meta
        .episode_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
    {
        if !title.contains(label) {
            parts.push(label.to_string());
        }
    }
    let joined = parts.join(" ");
    let cleaned: String = joined
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        "HGhub 视频".into()
    } else {
        normalized.chars().take(80).collect()
    }
}

fn export_mime(extension: &str) -> &'static str {
    match extension {
        "mp4" | "m4s" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "ts" => "video/mp2t",
        "m4a" => "audio/mp4",
        "mp3" => "audio/mpeg",
        "aac" => "audio/aac",
        _ => "video/mp4",
    }
}

fn local_component(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('\\')
        || value.chars().any(|c| c.is_control())
    {
        return Err(PluginError::new("EXPORT_FAILED", "播放清单包含无效文件名"));
    }
    Ok(value)
}

fn parse_key_iv(raw: &str) -> Result<[u8; 16]> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .ok_or_else(|| PluginError::new("EXPORT_FAILED", "HLS 加密 IV 无效"))?;
    if hex.len() != 32 {
        return Err(PluginError::new("EXPORT_FAILED", "HLS 加密 IV 无效"));
    }
    let mut iv = [0u8; 16];
    for (index, byte) in iv.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16)
            .map_err(|_| PluginError::new("EXPORT_FAILED", "HLS 加密 IV 无效"))?;
    }
    Ok(iv)
}

pub fn prepare_gallery_export(downloads_root: &Path, id: &str) -> Result<GalleryExport> {
    if !Downloads::valid_id(id) {
        return Err(PluginError::new("NOT_FOUND", "下载不存在"));
    }
    let dir = downloads_root.join(id);
    let bytes = std::fs::read(dir.join("meta.json"))
        .map_err(|_| PluginError::new("NOT_FOUND", "下载不存在"))?;
    let meta: DownloadMeta = serde_json::from_slice(&bytes)
        .map_err(|_| PluginError::internal("下载信息损坏，无法导出"))?;
    if meta.status != "done" {
        return Err(PluginError::new("DOWNLOAD_NOT_READY", "下载尚未完成，无法保存到相册"));
    }
    let title = gallery_title(&meta);
    if meta.kind == "file" {
        let file_name = match meta.file.as_deref() {
            Some(name) => local_component(name)?.to_string(),
            None => "video.mp4".to_string(),
        };
        let path = dir.join(&file_name);
        if !path.is_file() {
            return Err(PluginError::new("EXPORT_FAILED", "下载的视频文件不存在"));
        }
        let extension = Path::new(&file_name)
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("mp4")
            .to_ascii_lowercase();
        return Ok(GalleryExport {
            video_path: path.to_string_lossy().to_string(),
            audio_path: None,
            title,
            mime: export_mime(&extension).into(),
            direct: true,
        });
    }
    let export_dir = dir.join("export");
    std::fs::create_dir_all(&export_dir)?;
    let index = std::fs::read_to_string(dir.join("index.m3u8"))
        .map_err(|_| PluginError::new("EXPORT_FAILED", "下载缺少 HLS 播放清单"))?;
    let is_master = index
        .lines()
        .any(|line| line.trim().starts_with("#EXT-X-STREAM-INF:"));
    let video_playlist = if is_master { "video.m3u8" } else { "index.m3u8" };
    let audio_playlist = if is_master && dir.join("audio.m3u8").is_file() {
        Some("audio.m3u8")
    } else {
        None
    };
    let video = build_export_track(&dir, &export_dir, video_playlist, "video")?;
    let audio = match audio_playlist {
        Some(name) => Some(build_export_track(&dir, &export_dir, name, "audio")?),
        None => None,
    };
    Ok(GalleryExport {
        video_path: video.to_string_lossy().to_string(),
        audio_path: audio.map(|path| path.to_string_lossy().to_string()),
        title,
        mime: "video/mp4".into(),
        direct: false,
    })
}

fn build_export_track(
    dir: &Path,
    export_dir: &Path,
    playlist_name: &str,
    prefix: &str,
) -> Result<PathBuf> {
    let text = std::fs::read_to_string(dir.join(playlist_name))
        .map_err(|_| PluginError::new("EXPORT_FAILED", format!("缺少下载清单：{playlist_name}")))?;
    if text
        .lines()
        .any(|line| line.trim().starts_with("#EXT-X-STREAM-INF:"))
    {
        return Err(PluginError::new("EXPORT_FAILED", "HLS 子清单结构异常"));
    }
    let has_map = text
        .lines()
        .any(|line| line.trim().starts_with("#EXT-X-MAP:"));
    let extension = if has_map { "mp4" } else { "ts" };
    let target = export_dir.join(format!("{prefix}.{extension}"));
    let temporary = export_dir.join(format!("{prefix}.{extension}.tmp"));
    let mut output = BufWriter::new(std::fs::File::create(&temporary)?);
    let mut key: Option<Vec<u8>> = None;
    let mut key_iv: Option<[u8; 16]> = None;
    let mut map: Option<PathBuf> = None;
    let mut written_map: Option<PathBuf> = None;
    let mut sequence: u64 = 0;
    let mut segments = 0u32;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            sequence = value.trim().parse().unwrap_or(0);
            continue;
        }
        if line.starts_with("#EXT-X-KEY:") {
            let method = attr(line, "METHOD").unwrap_or_default();
            if method == "NONE" || method.is_empty() {
                key = None;
                key_iv = None;
                continue;
            }
            if method != "AES-128" {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    format!("暂不支持将 {method} 加密的 HLS 保存到相册"),
                ));
            }
            let uri = attr(line, "URI")
                .ok_or_else(|| PluginError::new("EXPORT_FAILED", "HLS 加密缺少密钥文件"))?;
            let name = local_component(&uri)?;
            let key_data = std::fs::read(dir.join(name))
                .map_err(|_| PluginError::new("EXPORT_FAILED", "HLS 密钥文件缺失"))?;
            if key_data.len() != 16 {
                return Err(PluginError::new("EXPORT_FAILED", "HLS 密钥长度无效"));
            }
            key_iv = match attr(line, "IV") {
                Some(value) => Some(parse_key_iv(&value)?),
                None => None,
            };
            key = Some(key_data);
            continue;
        }
        if line.starts_with("#EXT-X-MAP:") {
            let uri = attr(line, "URI")
                .ok_or_else(|| PluginError::new("EXPORT_FAILED", "HLS 初始化分片缺少地址"))?;
            let name = local_component(&uri)?.to_string();
            let path = dir.join(&name);
            if !path.is_file() {
                return Err(PluginError::new("EXPORT_FAILED", "HLS 初始化分片缺失"));
            }
            map = Some(path);
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let name = local_component(line)?;
        if let Some(map_path) = &map {
            if written_map.as_ref() != Some(map_path) {
                let data = std::fs::read(map_path)?;
                output.write_all(&data)?;
                written_map = Some(map_path.clone());
            }
        }
        let mut data = std::fs::read(dir.join(name))
            .map_err(|_| PluginError::new("EXPORT_FAILED", format!("HLS 分片缺失：{name}")))?;
        if let Some(key_data) = &key {
            let iv = key_iv.unwrap_or_else(|| {
                let mut value = [0u8; 16];
                value[8..].copy_from_slice(&sequence.to_be_bytes());
                value
            });
            data = crate::native::aes_transform(
                &json!({"mode": "cbc", "padding": "pkcs7"}),
                key_data.clone(),
                iv.to_vec(),
                data,
                Vec::new(),
                false,
            )?;
        }
        output.write_all(&data)?;
        sequence += 1;
        segments += 1;
    }
    if segments == 0 {
        return Err(PluginError::new("EXPORT_FAILED", "HLS 下载目录没有可导出的分片"));
    }
    output.flush()?;
    drop(output);
    std::fs::rename(&temporary, &target)?;
    Ok(target)
}

